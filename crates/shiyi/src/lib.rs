//! Shiyi agent client: lifecycle hooks, stdio MCP bridge, delivery ledger, and compile-time remote/local backends.

#[cfg(not(any(feature = "remote", feature = "local")))]
compile_error!("shiyi requires either the `remote` (default) or `local` feature");

pub mod backend;
pub mod config;
pub mod hook;
pub mod ledger;
pub mod mcp_stdio;
