use std::{
    env,
    io::{self, BufRead, Write},
    time::Duration,
};

use reqwest::Client;
use serde_json::{Value, json};
use shiyi_core::{MemoryEngine, mcp::handle_mcp_request, redact_secrets};

use crate::{
    client::should_bypass_proxy,
    config::{ClientConfigOverrides, ResolvedClientConfig, resolve_client_config_with},
};

enum StdioBackend {
    Remote {
        http: Client,
        url: String,
        token: Option<String>,
    },
    Local(MemoryEngine),
}

fn build_http(base_url: &str) -> Result<Client, String> {
    let mut b = Client::builder()
        .user_agent(format!("shiyi-mcp/{}", shiyi_core::VERSION))
        .timeout(Duration::from_secs(30));
    if should_bypass_proxy(base_url) {
        b = b.no_proxy();
    }
    b.build().map_err(|e| format!("init http client: {e}"))
}

fn init_backend(cfg: &ResolvedClientConfig) -> Result<StdioBackend, String> {
    match &cfg.url {
        Some(url) => Ok(StdioBackend::Remote {
            http: build_http(url)?,
            url: url.clone(),
            token: cfg.token.clone(),
        }),
        None => MemoryEngine::open(&cfg.db_path)
            .map(StdioBackend::Local)
            .map_err(|e| format!("open local db {}: {e}", cfg.db_path.display())),
    }
}

fn rpc_error(id: Option<Value>, code: i64, msg: impl Into<String>) -> Value {
    json!({ "jsonrpc": "2.0", "id": id.unwrap_or(Value::Null), "error": { "code": code, "message": msg.into() } })
}

async fn post_remote(
    http: &Client,
    url: &str,
    tok: Option<&str>,
    body: &Value,
) -> Result<(u16, String), String> {
    let mut req = http
        .post(format!("{url}/mcp"))
        .header("Accept", "application/json, text/event-stream")
        .json(body);
    if let Some(t) = tok {
        req = req.bearer_auth(t);
    }
    let resp = req
        .send()
        .await
        .map_err(|e| format!("remote mcp request failed: {e}"))?;
    Ok((
        resp.status().as_u16(),
        resp.text().await.unwrap_or_default(),
    ))
}

fn parse_remote_response(text: &str) -> Result<Option<Value>, String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if let Ok(v) = serde_json::from_str::<Value>(trimmed) {
        return Ok(Some(v));
    }
    for payload in trimmed
        .lines()
        .filter_map(|l| l.strip_prefix("data:").map(str::trim))
    {
        if let Ok(v) = serde_json::from_str::<Value>(payload) {
            return Ok(Some(v));
        }
    }
    Err(format!(
        "invalid remote mcp response: {}",
        trimmed.chars().take(200).collect::<String>()
    ))
}

fn redact_json(val: &mut Value) {
    match val {
        Value::String(s) => *s = redact_secrets(s),
        Value::Array(arr) => arr.iter_mut().for_each(redact_json),
        Value::Object(map) => map.values_mut().for_each(redact_json),
        _ => {}
    }
}

async fn dispatch_remote<F: Fn(&str) -> Option<String>>(
    backend: &mut StdioBackend,
    overrides: &ClientConfigOverrides,
    env_get: &F,
    body: &mut Value,
) -> Option<Value> {
    if let Some(args) = body.get_mut("params").and_then(|p| p.get_mut("arguments")) {
        redact_json(args);
    }
    let id = body.get("id").cloned();
    let StdioBackend::Remote { http, url, token } = backend else {
        unreachable!()
    };
    let mut res = post_remote(http, url, token.as_deref(), body).await;
    if matches!(res, Ok((401, _))) {
        let fresh = resolve_client_config_with(overrides, env_get);
        if let Some(new_url) = fresh.url
            && (new_url != *url || fresh.token != *token)
            && let Ok(new_http) = build_http(&new_url)
        {
            (*http, *url, *token) = (new_http, new_url, fresh.token);
            res = post_remote(http, url, token.as_deref(), body).await;
        }
    }
    let err = match res {
        Ok((202 | 204, _)) => return None,
        Ok((200..=299, text)) => match parse_remote_response(&text) {
            Ok(v) => return v,
            Err(e) => e,
        },
        Ok((status, text)) => format!("remote server returned HTTP {status}: {}", text.trim()),
        Err(e) => e,
    };
    eprintln!("shiyi mcp: {err}");
    id.map(|i| rpc_error(Some(i), -32000, err))
}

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
    let mut backend = init_backend(&resolve_client_config_with(&overrides, &env_get))?;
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
                Ok(mut body) => match &mut backend {
                    StdioBackend::Local(eng) => {
                        handle_mcp_request(eng, None, "local-stdio", None, body)
                    }
                    StdioBackend::Remote { .. } => {
                        dispatch_remote(&mut backend, &overrides, &env_get, &mut body).await
                    }
                },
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
