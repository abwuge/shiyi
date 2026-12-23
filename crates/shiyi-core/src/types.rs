use serde::{Deserialize, Serialize};
use thiserror::Error;

pub const VERSION: &str = match option_env!("SHIYI_VERSION") {
    Some(v) if !v.is_empty() => v,
    _ => env!("CARGO_PKG_VERSION"),
};
pub const DEFAULT_NAMESPACE: &str = "default";
pub const DEFAULT_L0_TOKEN_BUDGET: usize = 600;
pub const MAX_L0_TOKEN_BUDGET: usize = 1200;
pub const DEFAULT_TOTAL_TOKEN_BUDGET: usize = 1200;
pub const DEFAULT_UNDO_RETENTION_DAYS: u64 = 30;

#[derive(Debug, Error)]
pub enum CoreError {
    #[error("database error: {0}")]
    Db(#[from] rusqlite::Error),
    #[error("serialization error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("not found: {0}")]
    NotFound(String),
    #[error("revision conflict: expected rev {expected}, current rev {current}")]
    RevConflict { expected: u64, current: u64 },
    #[error("permission denied: {0}")]
    PermissionDenied(String),
    #[error("validation error: {0}")]
    Validation(String),
    #[error("supersession cycle detected")]
    CycleDetected,
}

pub type Result<T> = std::result::Result<T, CoreError>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Scope {
    #[serde(default = "default_namespace")]
    pub namespace: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
}

fn default_namespace() -> String {
    DEFAULT_NAMESPACE.to_string()
}

impl Default for Scope {
    fn default() -> Self {
        Self {
            namespace: default_namespace(),
            user: None,
            project: None,
            workspace: None,
            agent: None,
            task: None,
        }
    }
}

impl Scope {
    /// Specificity count used for ranking and scope-widening checks.
    pub fn specificity(&self) -> u8 {
        u8::from(self.user.is_some())
            + u8::from(self.project.is_some())
            + u8::from(self.workspace.is_some())
            + u8::from(self.agent.is_some())
            + u8::from(self.task.is_some())
    }

    /// True if `self` is strictly wider than or outside `other`.
    pub fn is_wider_than(&self, other: &Scope) -> bool {
        if self.namespace != other.namespace {
            return true;
        }
        let field_widens = |next: &Option<String>, prev: &Option<String>| match (next, prev) {
            (None, Some(_)) => true,
            (Some(a), Some(b)) => a != b,
            _ => false,
        };
        field_widens(&self.user, &other.user)
            || field_widens(&self.project, &other.project)
            || field_widens(&self.workspace, &other.workspace)
            || field_widens(&self.agent, &other.agent)
            || field_widens(&self.task, &other.task)
    }

    /// True if this claim scope applies to the active request scope.
    pub fn matches_request(&self, req: &Scope) -> bool {
        if self.namespace != req.namespace {
            return false;
        }
        let eq_if_set = |claim_val: &Option<String>, req_val: &Option<String>| match claim_val {
            None => true,
            Some(c) => req_val.as_deref() == Some(c.as_str()),
        };
        eq_if_set(&self.user, &req.user)
            && eq_if_set(&self.project, &req.project)
            && eq_if_set(&self.workspace, &req.workspace)
            && eq_if_set(&self.agent, &req.agent)
            && eq_if_set(&self.task, &req.task)
    }
}

macro_rules! impl_str_enum {
    ($ty:ident, $default:ident, $( $var:ident => $s:literal ),+ $(,)?) => {
        impl $ty {
            pub fn as_str(self) -> &'static str {
                match self { $( Self::$var => $s ),+ }
            }
            pub fn parse(s: &str) -> Self {
                match s { $( $s => Self::$var, )+ _ => Self::$default }
            }
        }
    };
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    UntrustedRepo = 1,
    AutonomousExtract = 2,
    AuthorizedMaintainer = 3,
    UserExplicit = 4,
}
impl_str_enum!(SourceKind, AutonomousExtract,
    UntrustedRepo => "untrusted_repo",
    AutonomousExtract => "autonomous_extract",
    AuthorizedMaintainer => "authorized_maintainer",
    UserExplicit => "user_explicit",
);

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DirectiveLevel {
    #[default]
    Normal = 1,
    MandatoryBlock = 2,
}
impl_str_enum!(DirectiveLevel, Normal, Normal => "normal", MandatoryBlock => "mandatory_block");

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClaimKind {
    Rule,
    Preference,
    #[default]
    Fact,
    Troubleshooting,
    Decision,
    Episode,
}
impl_str_enum!(ClaimKind, Fact,
    Rule => "rule", Preference => "preference", Fact => "fact",
    Troubleshooting => "troubleshooting", Decision => "decision", Episode => "episode",
);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClaimStatus {
    Active,
    Superseded,
    Conflicted,
    Archived,
    Revoked,
    Purged,
}
impl_str_enum!(ClaimStatus, Archived,
    Active => "active", Superseded => "superseded", Conflicted => "conflicted",
    Archived => "archived", Revoked => "revoked", Purged => "purged",
);

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActorRole {
    User,
    #[default]
    Agent,
    Organizer,
    Extractor,
}
impl_str_enum!(ActorRole, Agent, User => "user", Agent => "agent", Organizer => "organizer", Extractor => "extractor");

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventKind {
    Boot,
    UserMessage,
    ToolCall,
    ToolResult,
    ModelMessage,
    PreCompact,
}
impl_str_enum!(EventKind, UserMessage,
    Boot => "boot", UserMessage => "user_message", ToolCall => "tool_call",
    ToolResult => "tool_result", ModelMessage => "model_message", PreCompact => "pre_compact",
);

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Conditions {
    #[serde(default)]
    pub always_boot: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub event_kinds: Vec<EventKind>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub path_globs: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub command_families: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub error_codes: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub environments: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub keywords: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EvidenceInput {
    pub source_kind: SourceKind,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub derived_from_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_at_ms: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Evidence {
    pub id: String,
    pub namespace: String,
    pub claim_id: Option<String>,
    pub source_kind: SourceKind,
    pub origin_id: String,
    pub derived_from_id: Option<String>,
    pub summary: String,
    pub observed_at_ms: i64,
    pub created_by: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Claim {
    pub id: String,
    pub uri: String,
    pub scope: Scope,
    pub kind: ClaimKind,
    pub status: ClaimStatus,
    pub source_kind: SourceKind,
    pub directive_level: DirectiveLevel,
    pub title: String,
    pub cue: String,
    pub body: String,
    pub conditions: Conditions,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logical_key: Option<String>,
    pub priority: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub valid_from_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub valid_until_ms: Option<i64>,
    pub rev: u64,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    pub created_by: String,
    pub updated_by: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClaimDraft {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uri: Option<String>,
    #[serde(default)]
    pub scope: Scope,
    #[serde(default)]
    pub kind: ClaimKind,
    pub source_kind: SourceKind,
    #[serde(default)]
    pub directive_level: DirectiveLevel,
    pub title: String,
    pub cue: String,
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub conditions: Conditions,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logical_key: Option<String>,
    #[serde(default = "default_priority")]
    pub priority: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub valid_from_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub valid_until_ms: Option<i64>,
}

fn default_priority() -> i32 {
    50
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ProposalOp {
    Create {
        draft: ClaimDraft,
    },
    Update {
        claim_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expected_rev: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cue: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        body: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scope: Option<Scope>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        conditions: Option<Conditions>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        directive_level: Option<DirectiveLevel>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        priority: Option<i32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        valid_until_ms: Option<i64>,
    },
    Supersede {
        old_claim_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expected_rev: Option<u64>,
        draft: ClaimDraft,
    },
    FoldDuplicate {
        duplicate_claim_id: String,
        canonical_claim_id: String,
    },
    Archive {
        claim_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expected_rev: Option<u64>,
    },
    Revoke {
        claim_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expected_rev: Option<u64>,
    },
    Link {
        src_claim_id: String,
        dst_claim_id: String,
        relation: String,
    },
    AddAlias {
        claim_id: String,
        alias_uri: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProposalInput {
    pub op: ProposalOp,
    #[serde(default)]
    pub reason: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub evidences: Vec<EvidenceInput>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_ms: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProposalVerdict {
    Accepted,
    Rejected,
    Deferred,
    Expired,
}

impl ProposalVerdict {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Accepted => "accepted",
            Self::Rejected => "rejected",
            Self::Deferred => "deferred",
            Self::Expired => "expired",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProposalOutcome {
    pub proposal_id: String,
    pub verdict: ProposalVerdict,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claim_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rev: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchProposalRequest {
    #[serde(default = "default_namespace")]
    pub namespace: String,
    #[serde(default)]
    pub actor_role: ActorRole,
    #[serde(default = "default_actor")]
    pub actor_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
    pub proposals: Vec<ProposalInput>,
}

fn default_actor() -> String {
    "agent".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchProposalResult {
    pub batch_id: String,
    pub change_seq: u64,
    pub outcomes: Vec<ProposalOutcome>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ResolveContext {
    #[serde(default)]
    pub scope: Scope,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub active_paths: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environment: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub l0_token_budget: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_token_budget: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_items: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResolveEvent {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event_id: Option<String>,
    pub kind: EventKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_family: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_change_seq: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query_embedding: Option<Vec<f32>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub embedding_model: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlannedItem {
    pub claim_id: String,
    pub uri: String,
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
    pub uri: String,
    pub rev: u64,
    pub kind: String,
    pub directive_level: DirectiveLevel,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum ContextAction {
    None,
    RebuildPrefix { reason: String },
    StartNewContext { reason: String },
    BlockTool { claim_id: String, reason: String },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContextPlan {
    pub event_id: String,
    pub change_seq: u64,
    pub full_resync: bool,
    pub required: Vec<PlannedItem>,
    pub suggestions: Vec<PlannedItem>,
    pub invalidations: Vec<InvalidationEntry>,
    pub actions: Vec<ContextAction>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CoreExplainEntry {
    pub claim: Claim,
    pub would_select: bool,
    pub matched_reasons: Vec<String>,
    pub missed_reasons: Vec<String>,
    pub evidence_count: usize,
    pub independent_origin_count: usize,
    pub relations: Vec<(String, String)>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CoreExplainReport {
    pub query: String,
    pub change_seq: u64,
    pub entries: Vec<CoreExplainEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UndoConflict {
    pub claim_id: String,
    pub expected_rev: u64,
    pub current_rev: u64,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UndoBatchResult {
    pub batch_id: String,
    pub undo_batch_id: String,
    pub change_seq: u64,
    pub reverted_claim_ids: Vec<String>,
    pub conflicts: Vec<UndoConflict>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChangesResponse {
    pub current_seq: u64,
    pub full_resync: bool,
    pub entries: Vec<InvalidationEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MaintainReport {
    pub expired_proposals: usize,
    pub archived_episodes: usize,
    pub pruned_audit_snapshots: usize,
    pub pruned_idempotency_keys: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClaimSummary {
    pub id: String,
    pub uri: String,
    pub title: String,
    pub cue: String,
    pub priority: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClaimDetail {
    pub claim: Claim,
    pub aliases: Vec<String>,
    pub children: Vec<ClaimSummary>,
    pub evidences: Vec<Evidence>,
    pub relations: Vec<(String, String)>,
}

pub trait Embedder: Send + Sync {
    fn model_id(&self) -> &str;
    fn embed(&self, text: &str) -> Result<Vec<f32>>;
    fn embed_batch(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        texts.iter().map(|t| self.embed(t)).collect()
    }
}
