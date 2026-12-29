use serde::{Deserialize, Serialize};

use crate::{Claim, ClaimKind, DirectiveLevel, EventKind, Scope, SourceKind};

#[serde_with_macros::skip_serializing_none]
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ResolveContext {
    #[serde(default)]
    pub scope: Scope,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub active_paths: Vec<String>,
    pub environment: Option<String>,
    pub l0_token_budget: Option<usize>,
    pub total_token_budget: Option<usize>,
    pub max_items: Option<usize>,
}

#[serde_with_macros::skip_serializing_none]
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ResolveEvent {
    pub event_id: Option<String>,
    pub kind: EventKind,
    pub text: Option<String>,
    pub tool_name: Option<String>,
    pub command_family: Option<String>,
    pub error_code: Option<String>,
    pub last_change_seq: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlannedItem {
    pub claim_id: String,
    pub key: String,
    pub rev: u64,
    pub kind: ClaimKind,
    pub source_kind: SourceKind,
    pub directive_level: DirectiveLevel,
    pub title: String,
    pub cue: String,
    pub is_boot: bool,
    pub is_diagnostic: bool,
    pub score: f32,
    pub estimated_tokens: usize,
    pub reasons: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InvalidationEntry {
    pub change_seq: u64,
    pub claim_id: String,
    pub key: String,
    pub rev: u64,
    pub kind: String,
    pub directive_level: DirectiveLevel,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum ContextAction {
    BlockTool { claim_id: String, reason: String },
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ContextPlan {
    pub event_id: String,
    pub change_seq: u64,
    pub required: Vec<PlannedItem>,
    pub suggestions: Vec<PlannedItem>,
    pub invalidations: Vec<InvalidationEntry>,
    pub actions: Vec<ContextAction>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_rules: Option<Vec<Claim>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CoreExplainEntry {
    pub claim: Claim,
    pub would_select: bool,
    pub matched_reasons: Vec<String>,
    pub missed_reasons: Vec<String>,
    pub relations: Vec<(String, String)>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CoreExplainReport {
    pub query: String,
    pub change_seq: u64,
    pub entries: Vec<CoreExplainEntry>,
}
