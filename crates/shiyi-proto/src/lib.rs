//! Shared zero-database protocol types, text helpers, and skill assets for Shiyi.

pub mod text;
pub mod types;

pub const VERSION: &str = match option_env!("SHIYI_VERSION") {
    Some(v) if !v.is_empty() => v,
    _ => env!("CARGO_PKG_VERSION"),
};
pub const VERSION_HEADER: &str = "x-shiyi-version";
pub const DEFAULT_NAMESPACE: &str = "default";
pub const DEFAULT_L0_TOKEN_BUDGET: usize = 600;
pub const MAX_L0_TOKEN_BUDGET: usize = 1200;
pub const DEFAULT_TOTAL_TOKEN_BUDGET: usize = 1200;
pub const DEFAULT_UNDO_RETENTION_DAYS: u64 = 30;

/// Canonical pure-English memory organization skill embedded directly in Shiyi binaries.
pub const ORGANIZE_SKILL: &str = include_str!("../assets/SKILL.md");

pub use text::{estimate_tokens, redact_secrets};
pub use types::*;
