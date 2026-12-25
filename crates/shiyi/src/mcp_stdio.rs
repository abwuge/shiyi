use std::{
    env,
    io::{self, BufRead, Write},
};

use serde_json::Value;

use crate::{
    backend::{Backend, rpc_error},
    config::{ClientConfigOverrides, resolve_client_config_with},
};

pub async fn serve_stdio(overrides: ClientConfigOverrides) -> Result<(), String> {
    serve_stdio_io(
        overrides,
        |k| env::var(k).ok(),
        io::stdin().lock(),
        io::stdout().lock(),
    )
    .await
}

pub async fn serve_stdio_io<F: Fn(&str) -> Option<String>, R: BufRead, W: Write>(
    overrides: ClientConfigOverrides,
    env_get: F,
    mut reader: R,
    mut writer: W,
) -> Result<(), String> {
    let cfg = resolve_client_config_with(&overrides, &env_get);
    let mut backend = Backend::open(&cfg, cfg.state_dir.clone(), true)?;

    let mut line = String::new();
    while reader
        .read_line(&mut line)
        .map_err(|e| format!("read stdin: {e}"))?
        > 0
    {
        let trimmed = line.trim();
        if !trimmed.is_empty() {
            let resp = match serde_json::from_str::<Value>(trimmed) {
                Err(e) => Some(rpc_error(None, -32700, format!("parse error: {e}"))),
                Ok(body) => {
                    backend
                        .handle_rpc(body, || resolve_client_config_with(&overrides, &env_get))
                        .await
                }
            };
            if let Some(r) = resp {
                writeln!(writer, "{r}").map_err(|e| format!("write stdout: {e}"))?;
                writer.flush().map_err(|e| format!("flush stdout: {e}"))?;
            }
        }
        line.clear();
    }
    Ok(())
}
