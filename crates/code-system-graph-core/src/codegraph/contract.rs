use serde::Deserialize;
use serde_json::Value;

use crate::{
    LocalNeighbor, ProviderOperation, ProviderOperationCapability, ProviderStatus, ProviderTransport, ResolvedSymbol
};

pub(super) const CODEGRAPH_VERSION: &str = "1.6.7";

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DiscoveredTool {
    pub(crate) name: String,
    pub(crate) input_schema: Value,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StatusContract {
    pub(crate) initialized: bool,
    pub(crate) version: String,
    #[serde(default)]
    pub(crate) pending_changes: Option<PendingChangesContract>,
    #[serde(default)]
    pub(crate) worktree_mismatch: Option<Value>,
    #[serde(default)]
    pub(crate) index: Option<IndexContract>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct PendingChangesContract {
    #[serde(default)]
    added: usize,
    #[serde(default)]
    modified: usize,
    #[serde(default)]
    removed: usize,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct IndexContract {
    built_with_version: Option<String>,
    #[serde(default)]
    reindex_recommended: bool,
    #[serde(default)]
    state: Option<String>,
}

impl StatusContract {
    pub(crate) fn status(&self) -> ProviderStatus {
        if !supports_cli_contract(&self.version) {
            return ProviderStatus::Incompatible;
        }
        if !self.initialized {
            return ProviderStatus::IndexMissing;
        }
        let Some(index) = &self.index else {
            return ProviderStatus::Incompatible;
        };
        if index.built_with_version.as_deref() != Some(CODEGRAPH_VERSION) {
            return ProviderStatus::Incompatible;
        }
        let has_pending_changes = self.pending_changes.as_ref().is_some_and(|changes| {
            changes.added > 0 || changes.modified > 0 || changes.removed > 0
        });
        let stale_index = index.reindex_recommended || index.state.as_deref() != Some("complete");
        if has_pending_changes || self.worktree_mismatch.is_some() || stale_index {
            ProviderStatus::Stale
        } else {
            ProviderStatus::Available
        }
    }
}

#[derive(Debug, Deserialize)]
pub(crate) struct SymbolQueryContract {
    pub(crate) node: SymbolNodeContract,
    #[serde(default)]
    pub(crate) score: Option<f64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SymbolNodeContract {
    #[serde(default)]
    pub(crate) id: Option<String>,
    pub(crate) name: String,
    #[serde(default)]
    pub(crate) qualified_name: Option<String>,
    pub(crate) kind: String,
    pub(crate) file_path: String,
    pub(crate) start_line: usize,
}

impl SymbolQueryContract {
    pub(crate) fn into_symbol(self) -> ResolvedSymbol {
        ResolvedSymbol {
            local_id: self.node.id,
            name: self.node.name,
            qualified_name: self.node.qualified_name,
            kind: self.node.kind,
            file_path: self.node.file_path,
            start_line: self.node.start_line,
            score: self.score,
        }
    }
}

#[derive(Debug, Deserialize)]
pub(crate) struct NeighborContract {
    pub(crate) name: String,
    pub(crate) kind: String,
    #[serde(rename = "filePath")]
    pub(crate) file_path: String,
    #[serde(rename = "startLine")]
    pub(crate) start_line: usize,
}

impl NeighborContract {
    pub(crate) fn into_neighbor(self) -> LocalNeighbor {
        LocalNeighbor {
            name: self.name,
            kind: self.kind,
            file_path: self.file_path,
            start_line: self.start_line,
        }
    }
}

#[derive(Debug, Deserialize)]
pub(crate) struct NeighborsContract {
    pub(crate) symbol: String,
    #[serde(default)]
    pub(crate) callers: Vec<NeighborContract>,
    #[serde(default)]
    pub(crate) callees: Vec<NeighborContract>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ImpactContract {
    pub(crate) symbol: String,
    pub(crate) depth: usize,
    pub(crate) node_count: usize,
    #[serde(default)]
    pub(crate) affected: Vec<NeighborContract>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AffectedTestsContract {
    #[serde(default)]
    pub(crate) changed_files: Vec<String>,
    #[serde(default)]
    pub(crate) affected_tests: Vec<String>,
    #[serde(default)]
    pub(crate) total_dependents_traversed: usize,
}

pub(super) fn explore_tool(tools: &[DiscoveredTool]) -> Option<&DiscoveredTool> {
    tools.iter().find(|tool| {
        let schema = &tool.input_schema;
        let properties = &schema["properties"];
        tool.name == "codegraph_explore"
            && schema["type"] == "object"
            && properties["query"]["type"] == "string"
            && properties["maxFiles"]["type"] == "number"
            && properties["projectPath"]["type"] == "string"
            && schema["required"]
                .as_array()
                .is_some_and(|required| required.len() == 1 && required[0] == "query")
    })
}

pub(super) fn operations(tools: &[DiscoveredTool]) -> Vec<ProviderOperationCapability> {
    [
        (
            ProviderOperation::ResolveSymbols,
            "query",
            &["path", "limit", "json", "search"][..],
        ),
        (
            ProviderOperation::LocalNeighbors,
            "callers/callees",
            &["path", "limit", "json", "symbol"],
        ),
        (
            ProviderOperation::LocalImpact,
            "impact",
            &["path", "depth", "json", "symbol"],
        ),
        (
            ProviderOperation::LocalContext,
            "explore",
            &["path", "max-files", "query"],
        ),
        (
            ProviderOperation::AffectedTests,
            "affected",
            &["path", "depth", "json", "files"],
        ),
    ]
    .into_iter()
    .map(|(operation, public_name, parameters)| {
        if operation == ProviderOperation::LocalContext
            && let Some(tool) = explore_tool(tools)
        {
            return ProviderOperationCapability {
                operation,
                transport: ProviderTransport::Mcp,
                public_name: tool.name.clone(),
                parameters: ["maxFiles", "projectPath", "query"]
                    .map(str::to_owned)
                    .into(),
            };
        }
        ProviderOperationCapability {
            operation,
            transport: ProviderTransport::Cli,
            public_name: public_name.to_owned(),
            parameters: parameters.iter().map(|value| (*value).to_owned()).collect(),
        }
    })
    .collect()
}

pub(super) fn supports_cli_contract(version: &str) -> bool {
    version == CODEGRAPH_VERSION
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::{
        AffectedTestsContract, CODEGRAPH_VERSION, DiscoveredTool, ImpactContract, NeighborsContract, StatusContract, SymbolQueryContract, explore_tool, operations, supports_cli_contract
    };
    use crate::{ProviderOperation, ProviderStatus};

    #[test]
    fn codegraph_1_6_7_cli_json_should_match_the_structured_contracts() {
        let symbols: Vec<SymbolQueryContract> = serde_json::from_str(include_str!(
            "../../../../fixtures/codegraph/1.6.7/query.json"
        ))
        .expect("query fixture should parse");
        let neighbors: NeighborsContract = serde_json::from_str(include_str!(
            "../../../../fixtures/codegraph/1.6.7/neighbors.json"
        ))
        .expect("neighbors fixture should parse");
        let impact: ImpactContract = serde_json::from_str(include_str!(
            "../../../../fixtures/codegraph/1.6.7/impact.json"
        ))
        .expect("impact fixture should parse");
        let affected: AffectedTestsContract = serde_json::from_str(include_str!(
            "../../../../fixtures/codegraph/1.6.7/affected.json"
        ))
        .expect("affected fixture should parse");

        let symbol = symbols
            .into_iter()
            .next()
            .expect("query fixture should resolve one symbol")
            .into_symbol();
        assert_eq!(
            (
                symbol.name.as_str(),
                symbol.file_path.as_str(),
                symbol.start_line
            ),
            (
                "CodeGraphProvider",
                "crates/code-system-graph-core/src/codegraph/mod.rs",
                50
            )
        );
        assert_eq!(neighbors.symbol, "supports_cli_contract");
        assert_eq!(neighbors.callers.len(), 1);
        assert_eq!(neighbors.callers[0].name, "status");
        assert!(neighbors.callees.is_empty());
        assert_eq!(
            (impact.symbol.as_str(), impact.depth),
            ("supports_cli_contract", 1)
        );
        assert_eq!(impact.node_count, impact.affected.len());
        assert_eq!(
            affected.changed_files,
            ["crates/code-system-graph-core/src/codegraph/contract.rs"]
        );
        assert_eq!(
            affected.affected_tests,
            ["crates/code-system-graph-core/tests/codegraph_provider_e2e.rs"]
        );
        assert!(affected.total_dependents_traversed > 0);
    }

    #[test]
    fn missing_optional_tool_should_not_create_false_capability() {
        let tools: Vec<DiscoveredTool> = serde_json::from_str(include_str!(
            "../../../../fixtures/codegraph/degraded/missing-optional-tool.json"
        ))
        .expect("fixture should be valid");

        assert!(explore_tool(&tools).is_none());
    }

    #[test]
    fn status_contract_should_distinguish_missing_and_stale_indexes() {
        let missing: StatusContract = serde_json::from_str(include_str!(
            "../../../../fixtures/codegraph/degraded/missing-index-status.json"
        ))
        .expect("fixture should be valid");
        let stale: StatusContract = serde_json::from_str(include_str!(
            "../../../../fixtures/codegraph/degraded/stale-index-status.json"
        ))
        .expect("fixture should be valid");

        assert_eq!(missing.status(), ProviderStatus::IndexMissing);
        assert_eq!(stale.status(), ProviderStatus::Stale);
    }

    #[test]
    fn status_contract_should_treat_a_null_index_state_as_stale() {
        let status: StatusContract = serde_json::from_str(
            r#"{
                "initialized": true,
                "version": "1.6.7",
                "worktreeMismatch": null,
                "pendingChanges": {"added": 0, "modified": 0, "removed": 0},
                "index": {"builtWithVersion": "1.6.7", "reindexRecommended": true, "state": null}
            }"#,
        )
        .expect("live-compatible status should parse");

        assert_eq!(status.status(), ProviderStatus::Stale);
    }

    #[test]
    fn codegraph_1_6_7_should_agree_on_cli_and_mcp_capabilities() {
        let status: StatusContract = serde_json::from_str(include_str!(
            "../../../../fixtures/codegraph/1.6.7/status.json"
        ))
        .expect("status fixture should parse");
        let initialize: Value = serde_json::from_str(include_str!(
            "../../../../fixtures/codegraph/1.6.7/initialize.json"
        ))
        .expect("initialize fixture should parse");
        let tools: Vec<DiscoveredTool> = serde_json::from_str(include_str!(
            "../../../../fixtures/codegraph/1.6.7/tools-list.json"
        ))
        .expect("tools fixture should parse");

        assert_eq!(status.version, CODEGRAPH_VERSION);
        assert_eq!(status.status(), ProviderStatus::Available);
        assert_eq!(
            initialize["serverInfo"]["version"].as_str(),
            Some(status.version.as_str())
        );
        assert_eq!(initialize["protocolVersion"], "2024-11-05");
        assert!(initialize["capabilities"]["tools"].is_object());
        let operations = operations(&tools);
        let context = operations
            .iter()
            .find(|operation| operation.operation == ProviderOperation::LocalContext)
            .expect("context should be available");
        assert_eq!(context.public_name, "codegraph_explore");
        assert_eq!(context.parameters, ["maxFiles", "projectPath", "query"]);
    }

    #[test]
    fn similar_tools_and_incomplete_schemas_are_not_explore() {
        let mut tools: Vec<DiscoveredTool> = serde_json::from_str(include_str!(
            "../../../../fixtures/codegraph/1.6.7/tools-list.json"
        ))
        .expect("tools fixture should parse");
        tools[0].name = "explore_source".to_owned();
        assert!(explore_tool(&tools).is_none());
        tools[0].name = "codegraph_explore".to_owned();
        tools[0].input_schema["properties"]["projectPath"] = Value::Null;
        assert!(explore_tool(&tools).is_none());
    }

    #[test]
    fn cli_contract_should_accept_only_validated_versions() {
        assert!(supports_cli_contract("1.6.7"));
        for version in [
            "1.6.6",
            "1.6.8",
            "1.6.7-rc.1",
            "v1.6.7",
            "1.6.7.0",
            "1.7.0",
            "",
        ] {
            assert!(
                !supports_cli_contract(version),
                "{version} should be rejected"
            );
        }
    }
}
