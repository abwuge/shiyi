//! Unified remote/local backend for `shiyi hook` and `shiyi mcp`.

#[cfg(feature = "local")]
use std::sync::Arc;
#[cfg(all(unix, not(feature = "local")))]
use std::{
    env, fs,
    os::unix::{fs::PermissionsExt, process::CommandExt},
    process::{Command, Stdio},
    sync::Arc,
};
use std::{
    path::PathBuf,
    sync::{Mutex, MutexGuard},
    time::Instant,
};
#[cfg(not(feature = "local"))]
use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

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
#[cfg(not(feature = "local"))]
use shiyi_proto::{ContextPlan, TRANSPORT_HEADER, VERSION, VERSION_HEADER};
use shiyi_proto::{
    DEFAULT_TOTAL_TOKEN_BUDGET, EventKind, ResolveContext, ResolveEvent, redact_secrets,
};
#[cfg(all(unix, not(feature = "local")))]
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::{UnixListener, UnixStream},
    sync::Notify,
    time::timeout,
};
#[cfg(not(feature = "local"))]
use url::{Host, Url};
use uuid::Uuid;

use crate::{
    config::ResolvedClientConfig,
    ledger::{ClientLedgerState, PackedDelivery},
};

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn rpc_error(id: Option<Value>, code: i64, msg: impl Into<String>) -> Value {
    json!({ "jsonrpc": "2.0", "id": id.unwrap_or(Value::Null), "error": { "code": code, "message": msg.into() } })
}

#[cfg(not(feature = "local"))]
fn is_unauthorized(res: &Result<Option<Value>, String>) -> bool {
    res.as_ref()
        .is_err_and(|e| e.starts_with("remote server returned HTTP 401"))
}

#[cfg(not(feature = "local"))]
pub fn check_server_version(server_version: Option<&str>, warned: &AtomicBool) -> Option<String> {
    let srv = server_version?.trim().trim_start_matches('v');
    let cli = VERSION.trim().trim_start_matches('v');
    (!srv.is_empty() && srv != cli && !warned.swap(true, Ordering::Relaxed)).then(|| {
        format!("shiyi warning: client version ({cli}) does not match server version ({srv}); upgrade client or server to match")
    })
}

#[cfg(not(feature = "local"))]
pub fn should_bypass_proxy(base_url: &str) -> bool {
    let Ok(u) = Url::parse(base_url) else {
        return false;
    };
    match u.host() {
        Some(Host::Domain("localhost")) => true,
        Some(Host::Ipv4(v4)) => {
            v4.is_loopback()
                || v4.is_private()
                || (v4.octets()[0] == 100 && (64..=127).contains(&v4.octets()[1]))
        }
        Some(Host::Ipv6(v6)) => v6.is_loopback(),
        _ => false,
    }
}

#[cfg(not(feature = "local"))]
fn build_http(base_url: &str) -> Result<Client, String> {
    let mut b = Client::builder()
        .user_agent(format!("shiyi/{VERSION}"))
        .timeout(Duration::from_secs(30))
        .tcp_keepalive(Some(Duration::from_secs(30)))
        .http2_keep_alive_interval(Some(Duration::from_secs(30)))
        .http2_keep_alive_while_idle(true)
        .pool_idle_timeout(Duration::from_secs(300));
    if should_bypass_proxy(base_url) {
        b = b.no_proxy();
    }
    b.build().map_err(|e| format!("init http client: {e}"))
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
    #[cfg(all(unix, not(feature = "local")))]
    long_lived: bool,
    #[cfg(all(unix, not(feature = "local")))]
    pub(crate) spawn_relay: bool,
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
            #[cfg(not(unix))]
            let _ = long_lived;
            let url = cfg.url.clone().ok_or_else(|| {
                String::from(if cfg.local_db_configured {
                    "remote server URL is not configured (local db_path detected; install the shiyi-local build for standalone SQLite mode)"
                } else {
                    "remote server URL is not configured (set url in ~/.config/shiyi/client.json, ~/.config/shiyi/.env, SHIYI_URL, or --url)"
                })
            })?;
            Ok(Self {
                http: build_http(&url)?,
                url,
                token: cfg.token.clone(),
                resolve_timeout_ms: cfg.resolve_timeout_ms.unwrap_or(800),
                version_warned: AtomicBool::new(false),
                #[cfg(unix)]
                long_lived,
                #[cfg(unix)]
                spawn_relay: false,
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
    async fn send_mcp_direct(
        &self,
        body: &Value,
        transport: &str,
        req_timeout: Option<Duration>,
    ) -> Result<Option<Value>, String> {
        let mut req = self
            .http
            .post(format!("{}/mcp", self.url))
            .header("Accept", "application/json, text/event-stream")
            .header(TRANSPORT_HEADER, transport)
            .json(body);
        if let Some(t) = req_timeout {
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
        let trimmed = text.trim();
        let val = match status {
            200..=299 if trimmed.is_empty() => None,
            200..=299 => Some(
                serde_json::from_str::<Value>(trimmed)
                    .map_err(|e| format!("invalid remote mcp response: {e}"))?,
            ),
            _ => return Err(format!("remote server returned HTTP {status}: {trimmed}")),
        };
        let srv = val
            .as_ref()
            .and_then(|v| v.pointer("/result/serverInfo/version")?.as_str());
        if let Some(w) = check_server_version(ver.as_deref().or(srv), &self.version_warned) {
            eprintln!("{w}");
        }
        Ok(val)
    }

    #[cfg(all(unix, not(feature = "local")))]
    async fn try_relay(
        &self,
        body: &Value,
        req_timeout: Duration,
    ) -> Option<Result<Option<Value>, String>> {
        if self.long_lived {
            return None;
        }
        let sock = self.ledger_path.with_file_name("relay.sock");
        let Ok(Ok(mut stream)) =
            timeout(Duration::from_millis(50), UnixStream::connect(&sock)).await
        else {
            if self.spawn_relay
                && let Ok(exe) = env::current_exe()
            {
                let _ = Command::new(exe)
                    .arg("relay")
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .process_group(0)
                    .spawn();
            }
            return None;
        };
        let req = (&self.url, VERSION, body, req_timeout.as_millis() as u64);
        let mut line = serde_json::to_string(&req).ok()?;
        line.push('\n');
        let res: Result<Option<Value>, String> =
            timeout(req_timeout + Duration::from_millis(200), async {
                stream.write_all(line.as_bytes()).await.ok()?;
                let mut resp = String::new();
                (BufReader::new(&mut stream)
                    .read_line(&mut resp)
                    .await
                    .ok()?
                    > 0)
                .then(|| serde_json::from_str(resp.trim()).ok())
                .flatten()
            })
            .await
            .ok()
            .flatten()?;
        (!is_unauthorized(&res)).then_some(res)
    }

    #[cfg(not(feature = "local"))]
    async fn resolve_remote(
        &self,
        ctx: &ResolveContext,
        event: &ResolveEvent,
        req_timeout: Duration,
    ) -> Result<ContextPlan, String> {
        let rpc = json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": { "name": "memory_resolve", "arguments": { "context": ctx, "event": event } }
        });
        let resp = 'send: {
            #[cfg(unix)]
            if let Some(r) = self.try_relay(&rpc, req_timeout).await {
                break 'send r;
            }
            self.send_mcp_direct(&rpc, "hook", Some(req_timeout)).await
        };
        let val = resp?.ok_or("empty remote resolve response")?;
        if let Some(err) = val.get("error") {
            return Err(err.to_string());
        }
        if val["result"]["isError"] == true {
            return Err(val["result"]["content"][0]["text"]
                .as_str()
                .unwrap_or("mcp tool error")
                .into());
        }
        serde_json::from_value(val["result"]["structuredContent"].clone())
            .map_err(|e| format!("decode memory_resolve: {e}"))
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
        #[cfg(not(feature = "local"))]
        let res = if event.kind == EventKind::Boot {
            let total = Duration::from_millis(self.resolve_timeout_ms.max(4_000));
            let deadline = Instant::now() + total;
            let first = self.resolve_remote(ctx, &event, total).await;
            let rem = deadline.saturating_duration_since(Instant::now());
            if first.is_err() && rem >= Duration::from_secs(1) {
                self.resolve_remote(ctx, &event, rem).await
            } else {
                first
            }
        } else {
            self.resolve_remote(ctx, &event, Duration::from_millis(self.resolve_timeout_ms))
                .await
        };
        #[cfg(feature = "local")]
        let res = {
            let start = Instant::now();
            let r = self.engine.resolve(ctx, &event);
            if let Some(logger) = &self.invocations {
                log_resolve_invocation(logger, "hook", "local-hook", ctx, &event, start, &r);
            }
            r.map_err(|e| e.to_string())
        };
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
            let mut res = self.send_mcp_direct(&body, "mcp", None).await;
            if is_unauthorized(&res) {
                let fresh = reload();
                if let Some(new_url) = fresh.url
                    && (new_url != self.url || fresh.token != self.token)
                    && let Ok(new_http) = build_http(&new_url)
                {
                    (self.http, self.url, self.token) = (new_http, new_url, fresh.token);
                    res = self.send_mcp_direct(&body, "mcp", None).await;
                }
            }
            match res {
                Ok(val) => val,
                Err(e) => {
                    eprintln!("shiyi mcp: {e}");
                    id.map(|i| rpc_error(Some(i), -32000, e))
                }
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

    pub fn diagnostics(&self, session_id: &str, push: Option<String>) -> Vec<String> {
        let mut l = lock(&self.ledger);
        if let Some(hint) = push {
            let list = l.pending_diagnostics.entry(session_id.into()).or_default();
            if list.len() < 4 && !list.contains(&hint) {
                list.push(hint);
                l.save(&self.ledger_path);
            }
            return Vec::new();
        }
        let hints = l.pending_diagnostics.remove(session_id).unwrap_or_default();
        if !hints.is_empty() {
            l.save(&self.ledger_path);
        }
        hints
    }
}

#[cfg(all(unix, not(feature = "local")))]
pub async fn serve_relay(cfg: &ResolvedClientConfig, idle_timeout: Duration) -> Result<(), String> {
    let sock = cfg.state_dir.join("relay.sock");
    if timeout(Duration::from_millis(50), UnixStream::connect(&sock))
        .await
        .is_ok_and(|r| r.is_ok())
    {
        return Ok(());
    }
    let _ = fs::create_dir_all(&cfg.state_dir);
    let _ = fs::remove_file(&sock);
    let backend = Arc::new(Backend::open(cfg, cfg.state_dir.clone(), true)?);
    let listener = UnixListener::bind(&sock).map_err(|e| e.to_string())?;
    let _ = fs::set_permissions(&sock, fs::Permissions::from_mode(0o600));
    let warm = backend.clone();
    tokio::spawn(async move {
        let _ = warm
            .http
            .get(format!("{}/healthz", warm.url))
            .timeout(Duration::from_secs(5))
            .send()
            .await;
    });

    let stop = Arc::new(Notify::new());
    loop {
        tokio::select! {
            _ = stop.notified() => break,
            res = timeout(idle_timeout, listener.accept()) => match res {
                Ok(Ok((mut stream, _))) => {
                    let (backend, stop) = (backend.clone(), stop.clone());
                    tokio::spawn(async move {
                        let mut line = String::new();
                        let Ok(Ok(n)) = timeout(Duration::from_secs(2), BufReader::new(&mut stream).read_line(&mut line)).await else { return };
                        let Ok((req_url, req_ver, body, ms)) = serde_json::from_str::<(String, String, Value, u64)>(line.trim()) else { return };
                        if n == 0 || req_ver != VERSION || req_url != backend.url {
                            stop.notify_one();
                            return;
                        }
                        let out = backend.send_mcp_direct(&body, "hook", Some(Duration::from_millis(ms))).await;
                        if is_unauthorized(&out) { stop.notify_one(); }
                        if let Ok(mut enc) = serde_json::to_string(&out) {
                            enc.push('\n');
                            let _ = stream.write_all(enc.as_bytes()).await;
                        }
                    });
                }
                _ => break,
            }
        }
    }
    let _ = fs::remove_file(&sock);
    Ok(())
}
