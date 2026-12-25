use std::{
    env,
    io::{self, BufRead, Write},
};
#[cfg(not(feature = "local"))]
use std::{sync::atomic::AtomicBool, time::Duration};

#[cfg(not(feature = "local"))]
use reqwest::Client;
use serde_json::{Value, json};
#[cfg(feature = "local")]
use shiyi_core::mcp::handle_mcp_request;
#[cfg(not(feature = "local"))]
use shiyi_core::redact_secrets;

#[cfg(feature = "local")]
use crate::client::open_local_runtime;
#[cfg(not(feature = "local"))]
use crate::client::{VERSION_HEADER, check_server_version, should_bypass_proxy};
use crate::config::{ClientConfigOverrides, resolve_client_config_with};

fn rpc_error(id: Option<Value>, code: i64, msg: impl Into<String>) -> Value {
    json!({ "jsonrpc": "2.0", "id": id.unwrap_or(Value::Null), "error": { "code": code, "message": msg.into() } })
}

#[cfg(not(feature = "local"))]
fn build_http(base_url: &str) -> Result<Client, String> {
    let mut b = Client::builder()
        .user_agent(format!("shiyi-mcp/{}", shiyi_core::VERSION))
        .timeout(Duration::from_secs(30));
    if should_bypass_proxy(base_url) {
        b = b.no_proxy();
    }
    b.build().map_err(|e| format!("init http client: {e}"))
}

#[cfg(not(feature = "local"))]
async fn post_remote(
    http: &Client,
    url: &str,
    tok: Option<&str>,
    body: &Value,
) -> Result<(u16, Option<String>, String), String> {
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
    let srv_ver = resp
        .headers()
        .get(VERSION_HEADER)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    Ok((
        resp.status().as_u16(),
        srv_ver,
        resp.text().await.unwrap_or_default(),
    ))
}

#[cfg(not(feature = "local"))]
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

#[cfg(not(feature = "local"))]
fn redact_json(val: &mut Value) {
    match val {
        Value::String(s) => *s = redact_secrets(s),
        Value::Array(arr) => arr.iter_mut().for_each(redact_json),
        Value::Object(map) => map.values_mut().for_each(redact_json),
        _ => {}
    }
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
    let cfg = resolve_client_config_with(&overrides, &env_get);

    #[cfg(not(feature = "local"))]
    let (mut http, mut url, mut token, version_warned) = {
        let u = cfg.url.ok_or_else(|| {
            "remote server URL is not configured (set url in ~/.config/shiyi/client.json, ~/.config/shiyi/.env, SHIYI_URL, or --url)"
                .to_string()
        })?;
        (build_http(&u)?, u, cfg.token, AtomicBool::new(false))
    };

    #[cfg(feature = "local")]
    let (engine, invocations, has_embed) = {
        let has_embed = cfg.embedding.is_some();
        let (eng, inv) = open_local_runtime(&cfg, true)?;
        (eng, inv, has_embed)
    };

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
                Ok(mut body) => {
                    #[cfg(not(feature = "local"))]
                    {
                        if let Some(args) =
                            body.get_mut("params").and_then(|p| p.get_mut("arguments"))
                        {
                            redact_json(args);
                        }
                        let id = body.get("id").cloned();
                        let mut res = post_remote(&http, &url, token.as_deref(), &body).await;
                        if matches!(res, Ok((401, _, _))) {
                            let fresh = resolve_client_config_with(&overrides, &env_get);
                            if let Some(new_url) = fresh.url
                                && (new_url != url || fresh.token != token)
                                && let Ok(new_http) = build_http(&new_url)
                            {
                                (http, url, token) = (new_http, new_url, fresh.token);
                                res = post_remote(&http, &url, token.as_deref(), &body).await;
                            }
                        }
                        match res {
                            Ok((status, srv_ver, text)) => {
                                if let Some(w) =
                                    check_server_version(srv_ver.as_deref(), &version_warned)
                                {
                                    eprintln!("{w}");
                                }
                                match status {
                                    202 | 204 => None,
                                    200..=299 => match parse_remote_response(&text) {
                                        Ok(v) => {
                                            if let Some(w) = check_server_version(
                                                v.as_ref().and_then(|r| {
                                                    r.pointer("/result/serverInfo/version")
                                                        .and_then(Value::as_str)
                                                }),
                                                &version_warned,
                                            ) {
                                                eprintln!("{w}");
                                            }
                                            v
                                        }
                                        Err(e) => {
                                            eprintln!("shiyi mcp: {e}");
                                            id.map(|i| rpc_error(Some(i), -32000, e))
                                        }
                                    },
                                    _ => {
                                        let err = format!(
                                            "remote server returned HTTP {status}: {}",
                                            text.trim()
                                        );
                                        eprintln!("shiyi mcp: {err}");
                                        id.map(|i| rpc_error(Some(i), -32000, err))
                                    }
                                }
                            }
                            Err(e) => {
                                eprintln!("shiyi mcp: {e}");
                                id.map(|i| rpc_error(Some(i), -32000, e))
                            }
                        }
                    }
                    #[cfg(feature = "local")]
                    {
                        let _ = &mut body;
                        if has_embed
                            && body
                                .get("params")
                                .and_then(|p| p.get("name"))
                                .and_then(Value::as_str)
                                == Some("memory_maintain")
                        {
                            let eng = engine.clone();
                            tokio::spawn(async move {
                                let _ = tokio::task::spawn_blocking(move || {
                                    eng.backfill_embeddings(25)
                                })
                                .await;
                            });
                        }
                        let (eng, inv) = (engine.clone(), invocations.clone());
                        tokio::task::spawn_blocking(move || {
                            handle_mcp_request(&eng, inv.as_deref(), "local-stdio", None, body)
                        })
                        .await
                        .unwrap_or_else(|e| Some(rpc_error(None, -32000, e.to_string())))
                    }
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
