use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AuditOptions {
    pub namespace: Option<String>,
    pub project: Option<String>,
    pub key_prefix: Option<String>,
    pub stale_episode_days: Option<u64>,
    pub bloated_tokens: Option<usize>,
    pub similarity_threshold: Option<f32>,
    pub max_findings: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditSummary {
    pub active_claims: usize,
    pub archived_claims: usize,
    pub conflicted_claims: usize,
    pub always_boot_claims: usize,
    pub boot_tokens_used: usize,
    pub boot_token_budget: Option<usize>,
    pub embeddings_indexed: usize,
    pub embeddings_missing: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditFinding {
    pub id: String,
    pub key: String,
    pub title: String,
    pub source_kind: String,
    pub rev: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub estimated_tokens: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SimilarPair {
    pub a_id: String,
    pub a_key: String,
    pub b_id: String,
    pub b_key: String,
    pub similarity: f32,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditReport {
    pub namespace: String,
    pub summary: AuditSummary,
    pub boot_claims: Vec<AuditFinding>,
    pub malformed_keys: Vec<AuditFinding>,
    pub weak_cues: Vec<AuditFinding>,
    pub bloated_claims: Vec<AuditFinding>,
    pub similar_pairs: Vec<SimilarPair>,
    pub stale_episodes: Vec<AuditFinding>,
    pub conflicted_claims: Vec<AuditFinding>,
    pub relative_date_claims: Vec<AuditFinding>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct InvocationQuery {
    pub since_ms: Option<i64>,
    pub operation: Option<String>,
    pub transport: Option<String>,
    pub project: Option<String>,
    pub event_kind: Option<String>,
    #[serde(default)]
    pub only_errors: bool,
    pub limit: Option<usize>,
}
