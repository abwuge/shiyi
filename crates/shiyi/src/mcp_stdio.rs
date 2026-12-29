use std::io::{BufRead, Write};

use serde_json::Value;

use crate::{
    backend::{Backend, rpc_error},
    config::ResolvedClientConfig,
};

pub async fn serve_stdio_io(
    cfg: &ResolvedClientConfig,
    reader: impl BufRead,
    mut writer: impl Write,
) -> Result<(), String> {
    let backend = Backend::open(cfg, true)?;
    for line in reader.lines() {
        let line = line.map_err(|e| format!("read stdin: {e}"))?;
        if line.trim().is_empty() {
            continue;
        }
        let response = match serde_json::from_str::<Value>(&line) {
            Err(e) => Some(rpc_error(None, -32700, format!("parse error: {e}"))),
            Ok(body) => backend.handle_rpc(body).await,
        };
        if let Some(r) = response {
            writeln!(writer, "{r}")
                .and_then(|_| writer.flush())
                .map_err(|e| format!("write stdout: {e}"))?;
        }
    }
    Ok(())
}
