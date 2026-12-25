//! Unified remote/local backend for `shiyi hook` and `shiyi mcp`.

#[cfg(not(feature = "local"))]
use std::{
    net::IpAddr,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};
use std::{
    path::PathBuf,
    sync::{Mutex, MutexGuard},
};
#[cfg(feature = "local")]
use std::{sync::Arc, time::Instant};

#[cfg(not(feature = "local"))]
use reqwest::Client;
use serde_json::{Value, json};
#[cfg(feature = "local")]
use shiyi_engine::{
    MemoryEngine,
    mcp::log_resolve_invocation,
    runtime::{dispatch_mcp, open_runtime},
    telemetry::InvocationLogger,
};
use shiyi_proto::{
    ContextPlan, DEFAULT_TOTAL_TOKEN_BUDGET, EventKind, ResolveContext, ResolveEvent,
    redact_secrets,
};
#[cfg(not(feature = "local"))]
use shiyi_proto::{TRANSPORT_HEADER, VERSION, VERSION_HEADER};
#[cfg(not(feature = "local"))]
use url::Url;
use uuid::Uuid;

use crate::{
    config::ResolvedClientConfig,
    ledger::{ClientLedgerState, PackedDelivery},
};

#[cfg(not(feature = "local"))]
const DEFAULT_RESOLVE_TIMEOUT_MS: u64 = 800;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn rpc_error(id: Option<Value>, code: i64, msg: impl Into<String>) -> Value {
    json!({ "jsonrpc": "2.0", "id": id.unwrap_or(Value::Null), "error": { "code": code, "message": msg.into() } })
}

#[cfg(not(feature = "local"))]
pub fn check_server_version(server_version: Option<&str>, warned: &AtomicBool) -> Option<String> {
    let srv = server_version?.trim().trim_start_matches('v');
    let cli = VERSION.trim().trim_start_matches('v');
    if srv.is_empty() || srv == cli || warned.swap(true, Ordering::Relaxed) {
        return None;
    }
    Some(format!(
        "shiyi warning: client version ({cli}) does not match server version ({srv}); upgrade client or server to match"
    ))
}

#[cfg(not(feature = "local"))]
pub fn should_bypass_proxy(base_url: &str) -> bool {
    let Ok(u) = Url::parse(base_url) else {
        return false;
    };
    let Some(h) = u.host_str() else {
        return false;
    };
    h == "localhost"
        || match h.parse::<IpAddr>() {
            Ok(IpAddr::V4(v4)) => {
                v4.is_loopback()
                    || v4.is_private()
                    || (v4.octets()[0] == 100 && (64..=127).contains(&v4.octets()[1]))
            }
            Ok(IpAddr::V6(v6)) => v6.is_loopback(),
            Err(_) => false,
        }
}

#[cfg(not(feature = "local"))]
fn build_http(base_url: &str) -> Result<Client, String> {
    let mut b = Client::builder()
        .user_agent(format!("shiyi/{VERSION}"))
        .timeout(Duration::from_secs(30));
    if should_bypass_proxy(base_url) {
        b = b.no_proxy();
    }
    b.build().map_err(|e| format!("init http client: {e}"))
}

#[cfg(not(feature = "local"))]
fn parse_remote_response(text: &str) -> Result<Option<Value>, String> {
    let t = text.trim();
    if t.is_empty() {
        return Ok(None);
    }
    if let Ok(v) = serde_json::from_str::<Value>(t) {
        return Ok(Some(v));
    }
    if let Some(v) = t
        .lines()
        .filter_map(|l| l.strip_prefix("data:").map(str::trim))
        .find_map(|p| serde_json::from_str::<Value>(p).ok())
    {
        return Ok(Some(v));
    }
    Err(format!(
        "invalid remote mcp response: {}",
        t.chars().take(200).collect::<String>()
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

pub struct Backend {
    #[cfg(not(feature = "local"))]
    http: Client,
    #[cfg(not(feature = "local"))]
    url: String,
    #[cfg(not(feature = "local"))]
    token: Option<String>,
    #[cfg(not(feature = "local"))]
    resolve_timeout_ms: u64,
    #[cfg(not(feature = "local"))]
    version_warned: AtomicBool,
    #[cfg(feature = "local")]
    engine: Arc<MemoryEngine>,
    #[cfg(feature = "local")]
    invocations: Option<Arc<InvocationLogger>>,
    ledger_path: PathBuf,
    ledger: Mutex<ClientLedgerState>,
}

impl Backend {
    pub fn open(
        cfg: &ResolvedClientConfig,
        state_dir: PathBuf,
        long_lived: bool,
    ) -> Result<Self, String> {
        let ledger_path = state_dir.join("ledger.json");
        let ledger = Mutex::new(ClientLedgerState::load(&ledger_path));
        #[cfg(not(feature = "local"))]
        {
            let _ = long_lived;
            let url = cfg.url.clone().ok_or_else(|| {
                if cfg.local_db_configured {
                    "remote server URL is not configured (local db_path detected; install the shiyi-local build for standalone SQLite mode)".to_string()
                } else {
                    "remote server URL is not configured (set url in ~/.config/shiyi/client.json, ~/.config/shiyi/.env, SHIYI_URL, or --url)".to_string()
                }
            })?;
            Ok(Self {
                http: build_http(&url)?,
                url,
                token: cfg.token.clone(),
                resolve_timeout_ms: cfg.resolve_timeout_ms.unwrap_or(DEFAULT_RESOLVE_TIMEOUT_MS),
                version_warned: AtomicBool::new(false),
                ledger_path,
                ledger,
            })
        }
        #[cfg(feature = "local")]
        {
            let rt = open_runtime(
                &cfg.db_path,
                &cfg.data_dir,
                cfg.embedding.clone(),
                cfg.invocation_log_retention_days,
                long_lived,
            )?;
            Ok(Self {
                engine: rt.engine,
                invocations: rt.invocations,
                ledger_path,
                ledger,
            })
        }
    }

    #[cfg(not(feature = "local"))]
    fn warn_version(&self, ver: Option<&str>) {
        if let Some(w) = check_server_version(ver, &self.version_warned) {
            eprintln!("{w}");
        }
    }

    #[cfg(not(feature = "local"))]
    async fn send_mcp(
        &self,
        body: &Value,
        transport: &str,
        timeout: Option<Duration>,
    ) -> Result<(u16, Option<Value>), String> {
        let mut req = self
            .http
            .post(format!("{}/mcp", self.url))
            .header("Accept", "application/json, text/event-stream")
            .header(TRANSPORT_HEADER, transport)
            .json(body);
        if let Some(t) = timeout {
            req = req.timeout(t);
        }
        if let Some(tok) = &self.token {
            req = req.bearer_auth(tok);
        }
        let resp = req
            .send()
            .await
            .map_err(|e| format!("remote mcp request failed: {e}"))?;
        let status = resp.status().as_u16();
        let ver = resp
            .headers()
            .get(VERSION_HEADER)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let text = resp.text().await.unwrap_or_default();
        self.warn_version(ver.as_deref());
        match status {
            202 | 204 => Ok((status, None)),
            200..=299 => {
                let val = parse_remote_response(&text)?;
                let srv = val.as_ref().and_then(|r| {
                    r.pointer("/result/serverInfo/version")
                        .and_then(Value::as_str)
                });
                self.warn_version(srv);
                Ok((status, val))
            }
            401 => Ok((401, Some(Value::String(text)))),
            _ => Err(format!(
                "remote server returned HTTP {status}: {}",
                text.trim()
            )),
        }
    }

    pub async fn resolve_raw(
        &self,
        ctx: &ResolveContext,
        event: &ResolveEvent,
    ) -> Result<ContextPlan, String> {
        #[cfg(not(feature = "local"))]
        {
            let rpc = json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": { "name": "memory_resolve", "arguments": { "context": ctx, "event": event } }
            });
            let (status, val) = self
                .send_mcp(
                    &rpc,
                    "hook",
                    Some(Duration::from_millis(self.resolve_timeout_ms)),
                )
                .await?;
            if status == 401 {
                return Err("remote server returned HTTP 401".into());
            }
            let val = val.ok_or_else(|| "empty remote resolve response".to_string())?;
            if let Some(err) = val.get("error") {
                return Err(err.to_string());
            }
            let res = val.get("result").cloned().unwrap_or(Value::Null);
            if res.get("isError").and_then(Value::as_bool) == Some(true) {
                return Err(res["content"][0]["text"]
                    .as_str()
                    .unwrap_or("mcp tool error")
                    .into());
            }
            serde_json::from_value(res.get("structuredContent").cloned().unwrap_or(Value::Null))
                .map_err(|e| format!("decode memory_resolve: {e}"))
        }
        #[cfg(feature = "local")]
        {
            let start = Instant::now();
            let res = self.engine.resolve(ctx, event);
            if let Some(logger) = &self.invocations {
                log_resolve_invocation(logger, "hook", "local-hook", ctx, event, start, &res);
            }
            res.map_err(|e| e.to_string())
        }
    }

    pub async fn resolve_and_pack(
        &self,
        session_id: &str,
        ctx: &ResolveContext,
        mut event: ResolveEvent,
    ) -> PackedDelivery {
        event
            .last_change_seq
            .get_or_insert(lock(&self.ledger).last_change_seq);
        event.text = event.text.take().map(|t| redact_secrets(&t));
        let budget = ctx.total_token_budget.unwrap_or(DEFAULT_TOTAL_TOKEN_BUDGET);
        let mut res = self.resolve_raw(ctx, &event).await;
        if res.is_err() && event.kind == EventKind::Boot {
            res = self.resolve_raw(ctx, &event).await;
        }
        let mut ledger = lock(&self.ledger);
        let (plan, stale) = match res {
            Ok(plan) => (plan, false),
            Err(_) if event.kind == EventKind::Boot => (
                ledger
                    .cached_boot_plan(event.event_id.unwrap_or_else(|| Uuid::now_v7().to_string())),
                true,
            ),
            Err(_) => return PackedDelivery::default(),
        };
        let packed = ledger.pack_plan(session_id, event.kind, &plan, budget, stale);
        ledger.save(&self.ledger_path);
        packed
    }

    pub async fn handle_rpc(
        &mut self,
        #[cfg_attr(feature = "local", allow(unused_mut))] mut body: Value,
        reload: impl Fn() -> ResolvedClientConfig,
    ) -> Option<Value> {
        #[cfg(not(feature = "local"))]
        {
            if let Some(args) = body.pointer_mut("/params/arguments") {
                redact_json(args);
            }
            let id = body.get("id").cloned();
            let mut res = self.send_mcp(&body, "mcp", None).await;
            if matches!(res, Ok((401, _))) {
                let fresh = reload();
                if let Some(new_url) = fresh.url
                    && (new_url != self.url || fresh.token != self.token)
                    && let Ok(new_http) = build_http(&new_url)
                {
                    (self.http, self.url, self.token) = (new_http, new_url, fresh.token);
                    res = self.send_mcp(&body, "mcp", None).await;
                }
            }
            let fail = |msg: String| {
                eprintln!("shiyi mcp: {msg}");
                id.map(|i| rpc_error(Some(i), -32000, msg))
            };
            match res {
                Ok((401, text)) => fail(format!(
                    "remote server returned HTTP 401: {}",
                    text.as_ref()
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .trim()
                )),
                Ok((_, val)) => val,
                Err(e) => fail(e),
            }
        }
        #[cfg(feature = "local")]
        {
            let _ = reload;
            dispatch_mcp(
                self.engine.clone(),
                self.invocations.clone(),
                "mcp",
                "local-stdio".into(),
                None,
                body,
            )
            .await
            .unwrap_or_else(|e| Some(rpc_error(None, -32000, e)))
        }
    }

    pub fn queue_diagnostic(&self, session_id: &str, hint: String) {
        let mut l = lock(&self.ledger);
        let list = l.pending_diagnostics.entry(session_id.into()).or_default();
        if list.len() < 4 && !list.contains(&hint) {
            list.push(hint);
            l.save(&self.ledger_path);
        }
    }

    pub fn take_diagnostics(&self, session_id: &str) -> Vec<String> {
        let mut l = lock(&self.ledger);
        let hints = l.pending_diagnostics.remove(session_id).unwrap_or_default();
        if !hints.is_empty() {
            l.save(&self.ledger_path);
        }
        hints
    }
}
