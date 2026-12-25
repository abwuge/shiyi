//! Shiyi (拾遗) synchronous core memory engine and shared protocol types.

#[cfg(feature = "engine")]
pub mod audit;
#[cfg(feature = "embed")]
pub mod embed;
#[cfg(feature = "engine")]
pub mod mcp;
#[cfg(feature = "engine")]
pub mod retrieve;
#[cfg(feature = "engine")]
pub mod schema;
#[cfg(feature = "engine")]
pub mod store;
#[cfg(feature = "engine")]
pub mod telemetry;
pub mod text;
pub mod types;

/// Canonical pure-English memory organization skill embedded directly in Shiyi binaries.
pub const ORGANIZE_SKILL: &str = include_str!("../assets/SKILL.md");

#[cfg(feature = "engine")]
pub use store::MemoryEngine;
pub use text::{
    cosine_i8, cosine_i8_pair, estimate_tokens, glob_match, quantize_i8, redact_secrets,
};
pub use types::*;
