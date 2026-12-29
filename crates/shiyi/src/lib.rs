//! Shiyi agent client: lifecycle hooks, stdio MCP bridge, delivery ledger, and compile-time remote/local backends.

#[cfg(not(any(feature = "remote", feature = "local")))]
compile_error!("shiyi requires either the `remote` (default) or `local` feature");

#[cfg(all(feature = "remote", feature = "local"))]
compile_error!(
    "shiyi features `remote` and `local` are mutually exclusive; use --no-default-features --features local"
);

pub mod backend;
pub mod config;
pub mod hook;
pub mod ledger;
pub mod mcp_stdio;

fn read_json<T: serde::de::DeserializeOwned>(path: &std::path::Path) -> std::io::Result<T> {
    Ok(serde_json::from_slice(&std::fs::read(path)?)?)
}
