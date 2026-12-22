//! End-to-end public-process contract tests for the production `CodeGraph` adapter.

#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::time::Duration;

use code_system_graph_core::{
    AffectedTestsRequest, CodeGraphConfig, CodeGraphProvider, LocalCodeIntelligenceProvider, LocalContextRequest, LocalImpactRequest, LocalNeighborDirection, LocalNeighborsRequest, ProviderBudget, ProviderError, ProviderOperation, ProviderRequest, ProviderStatus, ProviderTransport, ResolveSymbolsRequest, SymbolAnchor, SymbolCorroboration, corroborate_repository
};
use code_system_graph_model::RepoId;
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

struct TestProvider {
    _temp: TempDir,
    provider: CodeGraphProvider,
    project_path: PathBuf,
}

impl TestProvider {
    fn new(mode: &str) -> Self {
        let temp = tempfile::tempdir().expect("temporary directory should be created");
        let project_path = temp.path().join("repository");
        fs::create_dir(&project_path).expect("project directory should be created");
        let binary = temp.path().join(format!("codegraph-{mode}"));
        fs::copy(
            concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../fixtures/codegraph/fake/codegraph.py"
            ),
            &binary,
        )
        .expect("fake executable should be copied");
        let mut permissions = fs::metadata(&binary)
            .expect("fake executable metadata should exist")
            .permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(&binary, permissions)
            .expect("fake executable should become executable");
        let provider = CodeGraphProvider::new(CodeGraphConfig {
            binary: binary.into_os_string(),
            max_concurrent_processes: 1,
            circuit_breaker_cooldown: Duration::from_secs(10),
        })
        .expect("provider config should be valid");
        Self {
            _temp: temp,
            provider,
            project_path,
        }
    }

    fn request(&self, timeout: Duration, max_output_bytes: usize) -> ProviderRequest {
        ProviderRequest {
            repo_id: RepoId::new("repo:fixture"),
            project_path: self.project_path.clone(),
            budget: ProviderBudget {
                timeout,
                max_output_bytes,
                max_items: 8,
            },
            cancellation: CancellationToken::new(),
        }
    }
}

#[tokio::test]
async fn provider_should_probe_mcp_and_execute_all_supported_operations() {
    let test = TestProvider::new("ok");
    let capability = test
        .provider
        .probe(test.request(Duration::from_secs(2), 64 * 1024))
        .await
        .expect("probe should succeed");

    assert_eq!(capability.status, ProviderStatus::Available);
    assert_eq!(capability.version.as_deref(), Some("1.6.7"));
    assert!(capability.operations.iter().any(|operation| {
        operation.operation == ProviderOperation::LocalContext
            && operation.transport == ProviderTransport::Mcp
    }));

    let context = test
        .provider
        .build_local_context(LocalContextRequest {
            request: test.request(Duration::from_secs(2), 64 * 1024),
            query: "anchor".to_owned(),
            max_files: 4,
        })
        .await
        .expect("MCP context should succeed");
    assert_eq!(context.execution.transport, ProviderTransport::Mcp);
    assert_eq!(context.content, "ephemeral local context");

    let symbols = test
        .provider
        .resolve_symbols(ResolveSymbolsRequest {
            request: test.request(Duration::from_secs(2), 64 * 1024),
            query: "anchor".to_owned(),
        })
        .await
        .expect("symbol query should succeed");
    assert_eq!(
        symbols.symbols[0].qualified_name.as_deref(),
        Some("fixture::anchor")
    );

    let neighbors = test
        .provider
        .get_local_neighbors(LocalNeighborsRequest {
            request: test.request(Duration::from_secs(2), 64 * 1024),
            symbol: "anchor".to_owned(),
            direction: LocalNeighborDirection::Callers,
        })
        .await
        .expect("neighbor query should succeed");
    assert_eq!(neighbors.neighbors[0].name, "neighbor");

    let impact = test
        .provider
        .get_local_impact(LocalImpactRequest {
            request: test.request(Duration::from_secs(2), 64 * 1024),
            symbol: "anchor".to_owned(),
            max_depth: 2,
        })
        .await
        .expect("impact query should succeed");
    assert_eq!(impact.provider_node_count, 1);

    let tests = test
        .provider
        .get_affected_tests(AffectedTestsRequest {
            request: test.request(Duration::from_secs(2), 64 * 1024),
            changed_files: vec!["src/lib.rs".to_owned()],
            max_depth: 3,
        })
        .await
        .expect("affected-tests query should succeed")
        .expect("CodeGraph 1.6.7 supports affected tests");
    assert_eq!(tests.affected_tests, vec!["tests/anchor.rs"]);
}

#[tokio::test]
async fn incompatible_versions_must_not_expose_or_execute_operations() {
    for mode in ["old-cli", "old-status", "old-index"] {
        let test = TestProvider::new(mode);
        let request = || test.request(Duration::from_secs(2), 64 * 1024);
        let capability = test.provider.probe(request()).await.expect("probe");
        assert_eq!(capability.status, ProviderStatus::Incompatible, "{mode}");
        assert_eq!(capability.operations, []);
        assert_eq!(capability.tools, Vec::<String>::new());
        assert_eq!(
            test.provider.index_status(request()).await,
            Ok(ProviderStatus::Incompatible)
        );
        let context = test
            .provider
            .build_local_context(LocalContextRequest {
                request: request(),
                query: "anchor".to_owned(),
                max_files: 4,
            })
            .await;
        assert!(
            matches!(context, Err(ProviderError::InvalidResponse { .. })),
            "{mode}"
        );
    }
}

#[tokio::test]
async fn mismatched_mcp_must_only_use_the_validated_cli() {
    let test = TestProvider::new("other-mcp");
    let request = || test.request(Duration::from_secs(2), 64 * 1024);
    let capability = test.provider.probe(request()).await.expect("probe");
    assert_eq!(capability.tools, Vec::<String>::new());
    assert!(
        capability
            .operations
            .iter()
            .all(|op| op.transport == ProviderTransport::Cli)
    );
    assert_eq!(capability.degradations.len(), 1);
    assert_eq!(capability.degradations[0].kind, "invalid_response");
    let context = test
        .provider
        .build_local_context(LocalContextRequest {
            request: request(),
            query: "anchor".to_owned(),
            max_files: 4,
        })
        .await
        .expect("validated CLI fallback");
    assert_eq!(context.execution.transport, ProviderTransport::Cli);
}

#[tokio::test]
async fn invalid_mcp_response_should_degrade_to_cli_context() {
    let test = TestProvider::new("invalid-mcp");
    let context = test
        .provider
        .build_local_context(LocalContextRequest {
            request: test.request(Duration::from_secs(2), 64 * 1024),
            query: "anchor".to_owned(),
            max_files: 4,
        })
        .await
        .expect("CLI fallback should succeed");

    assert_eq!(context.execution.transport, ProviderTransport::Cli);
    assert_eq!(context.content.trim(), "CLI local context");
    assert!(context.execution.degradations.iter().any(|degradation| {
        degradation.kind == "invalid_response" && degradation.diagnostics_id.is_some()
    }));
}

#[tokio::test]
async fn mcp_timeout_should_open_circuit_and_allow_next_cli_fallback() {
    let test = TestProvider::new("slow-mcp");
    let first = test
        .provider
        .build_local_context(LocalContextRequest {
            request: test.request(Duration::from_millis(500), 64 * 1024),
            query: "anchor".to_owned(),
            max_files: 4,
        })
        .await;
    assert!(
        matches!(first, Err(ProviderError::Timeout { .. })),
        "expected timeout, got {first:?}"
    );

    let second = test
        .provider
        .build_local_context(LocalContextRequest {
            request: test.request(Duration::from_secs(2), 64 * 1024),
            query: "anchor".to_owned(),
            max_files: 4,
        })
        .await
        .expect("open MCP circuit should use CLI");
    assert_eq!(second.execution.transport, ProviderTransport::Cli);
}

#[tokio::test]
async fn cli_should_enforce_cancellation_and_output_caps() {
    let slow = TestProvider::new("slow-cli");
    let cancellation = CancellationToken::new();
    let signal = cancellation.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        signal.cancel();
    });
    let mut request = slow.request(Duration::from_secs(2), 64 * 1024);
    request.cancellation = cancellation;
    let cancelled = slow
        .provider
        .resolve_symbols(ResolveSymbolsRequest {
            request,
            query: "anchor".to_owned(),
        })
        .await;
    assert_eq!(cancelled, Err(ProviderError::Cancelled));

    let large = TestProvider::new("large");
    let limited = large
        .provider
        .resolve_symbols(ResolveSymbolsRequest {
            request: large.request(Duration::from_secs(2), 1024),
            query: "anchor".to_owned(),
        })
        .await;
    assert!(matches!(limited, Err(ProviderError::OutputLimit { .. })));
}

#[tokio::test]
#[ignore = "requires a user-installed and explicitly indexed CodeGraph checkout"]
async fn live_codegraph_1_6_7_should_match_the_declared_public_contract() {
    let project_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("workspace root should be canonicalized");
    let provider =
        CodeGraphProvider::new(CodeGraphConfig::default()).expect("default config should be valid");
    let request = || ProviderRequest {
        repo_id: RepoId::new("repo:live-smoke"),
        project_path: project_path.clone(),
        budget: ProviderBudget {
            timeout: Duration::from_secs(10),
            max_output_bytes: 1024 * 1024,
            max_items: 10,
        },
        cancellation: CancellationToken::new(),
    };
    let capability = provider
        .probe(request())
        .await
        .expect("live CodeGraph probe should succeed");

    assert_live_capability(&capability);

    let context = provider
        .build_local_context(LocalContextRequest {
            request: request(),
            query: "CodeGraphProvider".to_owned(),
            max_files: 2,
        })
        .await
        .expect("live MCP context should succeed");
    assert_eq!(context.execution.transport, ProviderTransport::Mcp);
    assert!(context.content.contains("CodeGraphProvider"));

    assert_live_corroboration(&provider, request()).await;
    for (symbol, direction) in [
        ("supports_cli_contract", LocalNeighborDirection::Callers),
        (
            "compare_community_snapshots",
            LocalNeighborDirection::Callees,
        ),
    ] {
        let result = provider
            .get_local_neighbors(LocalNeighborsRequest {
                request: request(),
                symbol: symbol.to_owned(),
                direction,
            })
            .await
            .expect("live neighbor query should parse");
        assert!(
            !result.neighbors.is_empty(),
            "expected neighbors for {symbol}"
        );
    }
    let impact = provider
        .get_local_impact(LocalImpactRequest {
            request: request(),
            symbol: "supports_cli_contract".to_owned(),
            max_depth: 2,
        })
        .await
        .expect("live impact query should parse");
    assert!(impact.provider_node_count > 0);
    let affected = provider
        .get_affected_tests(AffectedTestsRequest {
            request: request(),
            changed_files: vec![
                "crates/code-system-graph-core/src/codegraph/contract.rs".to_owned(),
            ],
            max_depth: 3,
        })
        .await
        .expect("live affected-tests query should parse")
        .expect("CodeGraph 1.6.7 supports affected tests");
    assert_eq!(
        affected.changed_files,
        ["crates/code-system-graph-core/src/codegraph/contract.rs"]
    );
}

fn assert_live_capability(capability: &code_system_graph_core::ProviderCapability) {
    assert_eq!(capability.version.as_deref(), Some("1.6.7"));
    assert!(
        capability.degradations.is_empty(),
        "{:?}",
        capability.degradations
    );
    assert_eq!(capability.status, ProviderStatus::Available);
    assert!(capability.operations.iter().any(|operation| {
        operation.operation == ProviderOperation::LocalContext
            && operation.transport == ProviderTransport::Mcp
    }));
}

async fn assert_live_corroboration(provider: &CodeGraphProvider, request: ProviderRequest) {
    let source_path = "crates/code-system-graph-core/src/codegraph/mod.rs";
    let declaration = include_str!("../src/codegraph/mod.rs")
        .lines()
        .position(|line| line.starts_with("pub struct CodeGraphProvider {"))
        .expect("provider declaration should exist");
    let anchor = SymbolAnchor {
        symbol: "CodeGraphProvider".to_owned(),
        source_path: source_path.to_owned(),
        start_line: declaration + 1,
    };
    let report = corroborate_repository(
        provider,
        request.repo_id,
        request.project_path,
        &[anchor],
        &[],
        request.budget,
        request.cancellation,
    )
    .await;
    assert!(report.degradations.is_empty(), "{:?}", report.degradations);
    assert!(matches!(
        report.symbols.as_slice(),
        [SymbolCorroboration::Confirmed { .. }]
    ));
}
