use std::{
    env,
    io::{self, BufRead, Write},
    time::Duration,
};

use reqwest::Client;
use serde_json::{Value, json};
use shiyi_client::should_bypass_proxy;
use shiyi_core::MemoryEngine;

use crate::{
    config::{ClientConfigOverrides, ResolvedClientConfig, resolve_client_config_with},
    handle_mcp_request,
};

enum StdioBackend {
    Remote {
        http: Client,
        url: String,
        token: Option<String>,
    },
    Local(MemoryEngine),
}

fn build_http_client(base_url: &str) -> Result<Client, String> {
    let mut b = Client::builder()
        .user_agent(format!("shiyi-mcp/{}", shiyi_core::VERSION))
        .timeout(Duration::from_secs(30));
    if should_bypass_proxy(base_url) {
        b = b.no_proxy();
    }
    b.build().map_err(|e| format!("init http client: {e}"))
}

fn init_backend(cfg: &ResolvedClientConfig) -> Result<StdioBackend, String> {
    if let Some(url) = &cfg.url {
        Ok(StdioBackend::Remote {
            http: build_http_client(url)?,
            url: url.clone(),
            token: cfg.token.clone(),
        })
    } else {
        let engine = MemoryEngine::open(&cfg.db_path)
            .map_err(|e| format!("open local db {}: {e}", cfg.db_path.display()))?;
        Ok(StdioBackend::Local(engine))
    }
}

fn rpc_error(id: Option<Value>, code: i64, msg: impl Into<String>) -> Value {
    json!({ "jsonrpc": "2.0", "id": id.unwrap_or(Value::Null), "error": { "code": code, "message": msg.into() } })
}

async fn post_remote(
    http: &Client,
    base_url: &str,
    token: Option<&str>,
    body: &Value,
) -> Result<(u16, String), String> {
    let mut req = http
        .post(format!("{base_url}/mcp"))
        .header("Accept", "application/json, text/event-stream")
        .json(body);
    if let Some(tok) = token {
        req = req.bearer_auth(tok);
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
    let snippet: String = trimmed.chars().take(200).collect();
    Err(format!("invalid remote mcp response: {snippet}"))
}

async fn dispatch_remote<F: Fn(&str) -> Option<String>>(
    backend: &mut StdioBackend,
    overrides: &ClientConfigOverrides,
    env_get: &F,
    body: &Value,
) -> Option<Value> {
    let id = body.get("id").cloned();
    let StdioBackend::Remote { http, url, token } = backend else {
        unreachable!()
    };
    let mut res = post_remote(http, url, token.as_deref(), body).await;
    if matches!(res, Ok((401, _))) {
        let fresh = resolve_client_config_with(overrides, env_get);
        if let Some(new_url) = fresh.url
            && (new_url != *url || fresh.token != *token)
            && let Ok(new_http) = build_http_client(&new_url)
        {
            (*http, *url, *token) = (new_http, new_url, fresh.token);
            res = post_remote(http, url, token.as_deref(), body).await;
        }
    }
    let err_msg = match res {
        Ok((202 | 204, _)) => return None,
        Ok((200..=299, text)) => match parse_remote_response(&text) {
            Ok(v) => return v,
            Err(e) => e,
        },
        Ok((status, text)) => format!("remote server returned HTTP {status}: {}", text.trim()),
        Err(e) => e,
    };
    eprintln!("shiyi mcp: {err_msg}");
    id.map(|i| rpc_error(Some(i), -32000, err_msg))
}

pub async fn serve_stdio(overrides: ClientConfigOverrides) -> Result<(), String> {
    let stdin = io::stdin();
    let stdout = io::stdout();
    serve_stdio_io(overrides, |k| env::var(k).ok(), stdin.lock(), stdout.lock()).await
}

pub async fn serve_stdio_io<F, R, W>(
    overrides: ClientConfigOverrides,
    env_get: F,
    mut reader: R,
    mut writer: W,
) -> Result<(), String>
where
    F: Fn(&str) -> Option<String>,
    R: BufRead,
    W: Write,
{
    let cfg = resolve_client_config_with(&overrides, &env_get);
    let mut backend = init_backend(&cfg)?;
    let mut line = String::new();

    loop {
        line.clear();
        let n = reader
            .read_line(&mut line)
            .map_err(|e| format!("read stdin: {e}"))?;
        if n == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let response = match serde_json::from_str::<Value>(trimmed) {
            Err(e) => Some(rpc_error(None, -32700, format!("parse error: {e}"))),
            Ok(body) => match &mut backend {
                StdioBackend::Local(engine) => {
                    handle_mcp_request(engine, None, "local-stdio", None, body)
                }
                StdioBackend::Remote { .. } => {
                    dispatch_remote(&mut backend, &overrides, &env_get, &body).await
                }
            },
        };
        if let Some(resp) = response {
            let out =
                serde_json::to_string(&resp).map_err(|e| format!("serialize response: {e}"))?;
            writeln!(writer, "{out}").map_err(|e| format!("write stdout: {e}"))?;
            writer.flush().map_err(|e| format!("flush stdout: {e}"))?;
        }
    }
    Ok(())
}
