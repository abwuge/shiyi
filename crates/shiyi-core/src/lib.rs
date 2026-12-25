//! Shiyi (拾遗) synchronous core memory engine.

pub mod audit;
pub mod mcp;
pub mod retrieve;
pub mod schema;
pub mod store;
pub mod telemetry;
pub mod text;
pub mod types;

pub use store::MemoryEngine;
pub use text::{cosine_i8, estimate_tokens, glob_match, quantize_i8, redact_secrets};
pub use types::*;
