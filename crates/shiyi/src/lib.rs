//! Shiyi client library: unified remote/local backend, config, ledger, lifecycle hooks, and stdio MCP.

#[cfg(not(any(feature = "remote", feature = "local")))]
compile_error!("shiyi requires either the `remote` (default) or `local` feature");

pub mod backend;
pub mod config;
pub mod hook;
pub mod ledger;
pub mod mcp_stdio;
