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

#[serde_with_macros::skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Scope {
    #[serde(default = "default_namespace")]
    pub namespace: String,
    pub project: Option<String>,
    pub workspace: Option<String>,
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

// The wire name is shared by Serde, SQLite and human-readable diagnostics.
macro_rules! wire_enum {
    ($ty:ident $(, $derive:ident)* { $($(#[$attr:meta])* $variant:ident $(= $id:literal)? => $name:literal),+ $(,)? }) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize $(, $derive)*)]
        pub enum $ty {
            $($(#[$attr])* #[serde(rename = $name)] $variant $(= $id)?),+
        }

        impl $ty {
            pub fn as_str(self) -> &'static str {
                match self { $(Self::$variant => $name),+ }
            }
        }
    };
}

wire_enum! { SourceKind, PartialOrd, Ord {
    UntrustedRepo = 1 => "untrusted_repo",
    AutonomousExtract = 2 => "autonomous_extract",
    AuthorizedMaintainer = 3 => "authorized_maintainer",
    UserExplicit = 4 => "user_explicit",
}}

wire_enum! { DirectiveLevel, Default, PartialOrd, Ord {
    #[default]
    Normal = 1 => "normal",
    MandatoryBlock = 2 => "mandatory_block",
}}

wire_enum! { ClaimKind, Default {
    Rule => "rule",
    Preference => "preference",
    #[default]
    Fact => "fact",
    Troubleshooting => "troubleshooting",
    Decision => "decision",
    Episode => "episode",
}}

wire_enum! { ClaimStatus {
    Active => "active",
    Superseded => "superseded",
    Conflicted => "conflicted",
    Archived => "archived",
    Revoked => "revoked",
    Purged => "purged",
}}

wire_enum! { ActorRole, Default {
    User => "user",
    #[default]
    Agent => "agent",
    Organizer => "organizer",
}}

wire_enum! { EventKind, Default {
    Boot => "boot",
    #[default]
    UserMessage => "user_message",
    ToolCall => "tool_call",
    ToolResult => "tool_result",
}}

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

#[serde_with_macros::skip_serializing_none]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClaimDraft {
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
    pub valid_until_ms: Option<i64>,
}

#[serde_with_macros::skip_serializing_none]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ProposalOp {
    Create {
        draft: ClaimDraft,
    },
    Update {
        claim_id: String,
        expected_rev: Option<u64>,
        title: Option<String>,
        cue: Option<String>,
        body: Option<String>,
        scope: Option<Scope>,
        conditions: Option<Conditions>,
        directive_level: Option<DirectiveLevel>,
        priority: Option<i32>,
        valid_until_ms: Option<i64>,
    },
    Supersede {
        old_claim_id: String,
        expected_rev: Option<u64>,
        draft: ClaimDraft,
    },
    Archive {
        claim_id: String,
        expected_rev: Option<u64>,
    },
    Revoke {
        claim_id: String,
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

wire_enum! { ProposalVerdict {
    Accepted => "accepted",
    Rejected => "rejected",
    Deferred => "deferred",
}}

#[serde_with_macros::skip_serializing_none]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProposalOutcome {
    pub proposal_id: String,
    pub verdict: ProposalVerdict,
    pub reason: String,
    pub claim_id: Option<String>,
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

impl Scope {
    pub fn matches(&self, request: &Scope) -> bool {
        self.namespace == request.namespace
            && (self.project.is_none() || self.project == request.project)
            && (self.workspace.is_none() || self.workspace == request.workspace)
            && (self.agent.is_none() || self.agent == request.agent)
    }
}
