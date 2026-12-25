//! Sans-I/O protocol schemas, wire constants, secret redaction, token estimation, and embedded skill assets for Shiyi.

pub mod audit;
pub mod claim;
pub mod resolve;
pub mod text;

pub const VERSION: &str = match option_env!("SHIYI_VERSION") {
    Some(v) if !v.is_empty() => v,
    _ => env!("CARGO_PKG_VERSION"),
};
pub const VERSION_HEADER: &str = "x-shiyi-version";
pub const TRANSPORT_HEADER: &str = "x-shiyi-transport";
pub const DEFAULT_NAMESPACE: &str = "default";
pub const DEFAULT_TOTAL_TOKEN_BUDGET: usize = 1200;

/// Canonical pure-English memory organization skill embedded directly in Shiyi binaries.
pub const ORGANIZE_SKILL: &str = include_str!("../assets/SKILL.md");

pub use audit::*;
pub use claim::*;
pub use resolve::*;
pub use text::{estimate_tokens, redact_secrets};
