//! Shiyi memory engine: SQLite WAL + FTS5 storage, hybrid retrieval, audit diagnostics, embeddings, MCP dispatch, and invocation telemetry.

pub mod audit;
pub mod embed;
pub mod mcp;
pub mod retrieve;
pub mod runtime;
pub mod schema;
pub mod store;
pub mod telemetry;
pub mod text;

use thiserror::Error;

pub use shiyi_proto::*;
pub use store::MemoryEngine;
pub use text::{cosine_i8, cosine_i8_pair, glob_match, quantize_i8};

pub const DEFAULT_L0_TOKEN_BUDGET: usize = 600;
pub const MAX_L0_TOKEN_BUDGET: usize = 1200;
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

pub trait Embedder: Send + Sync {
    fn model_id(&self) -> &str;
    fn embed(&self, text: &str) -> Result<Vec<f32>>;
    fn embed_batch(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        texts.iter().map(|t| self.embed(t)).collect()
    }
}
