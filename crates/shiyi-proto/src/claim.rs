use serde::{Deserialize, Serialize};

use crate::DEFAULT_NAMESPACE;

fn default_namespace() -> String {
    DEFAULT_NAMESPACE.to_string()
}

fn default_priority() -> i32 {
    50
}

fn default_actor() -> String {
    "agent".to_string()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Scope {
    #[serde(default = "default_namespace")]
    pub namespace: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
}

impl Default for Scope {
    fn default() -> Self {
        Self {
            namespace: default_namespace(),
            project: None,
            workspace: None,
            agent: None,
        }
    }
}

macro_rules! impl_as_str {
    ($ty:ident, $( $var:ident => $s:literal ),+ $(,)?) => {
        impl $ty {
            pub fn as_str(self) -> &'static str {
                match self { $( Self::$var => $s ),+ }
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
impl_as_str!(SourceKind,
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
impl_as_str!(DirectiveLevel, Normal => "normal", MandatoryBlock => "mandatory_block");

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
impl_as_str!(ClaimKind,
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
impl_as_str!(ClaimStatus,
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
}
impl_as_str!(ActorRole, User => "user", Agent => "agent", Organizer => "organizer");

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventKind {
    Boot,
    #[default]
    UserMessage,
    ToolCall,
    ToolResult,
}
impl_as_str!(EventKind,
    Boot => "boot", UserMessage => "user_message", ToolCall => "tool_call", ToolResult => "tool_result",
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
pub struct Claim {
    pub id: String,
    pub key: String,
    pub scope: Scope,
    pub kind: ClaimKind,
    pub status: ClaimStatus,
    pub source_kind: SourceKind,
    pub directive_level: DirectiveLevel,
    pub title: String,
    pub cue: String,
    pub body: String,
    pub conditions: Conditions,
    pub priority: i32,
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
    pub key: Option<String>,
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
    #[serde(default = "default_priority")]
    pub priority: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub valid_until_ms: Option<i64>,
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
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProposalInput {
    pub op: ProposalOp,
    #[serde(default)]
    pub reason: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProposalVerdict {
    Accepted,
    Rejected,
    Deferred,
}
impl_as_str!(ProposalVerdict, Accepted => "accepted", Rejected => "rejected", Deferred => "deferred");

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
    pub proposals: Vec<ProposalInput>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchProposalResult {
    pub batch_id: String,
    pub change_seq: u64,
    pub outcomes: Vec<ProposalOutcome>,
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
pub struct MaintainReport {
    pub archived_episodes: usize,
    pub pruned_audit_snapshots: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClaimDetail {
    pub claim: Claim,
    pub relations: Vec<(String, String)>,
}
