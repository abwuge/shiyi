//! Unified remote/local backend for `shiyi hook` and `shiyi mcp`.

use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard};
#[cfg(any(feature = "local", unix))]
use std::{sync::Arc, time::Instant};

use serde_json::{Value, json};
use shiyi_proto::{EventKind, ResolveContext, ResolveEvent, redact_secrets};

#[cfg(not(feature = "local"))]
use reqwest::Client;
#[cfg(feature = "local")]
use shiyi_engine::{
    MemoryEngine,
    mcp::log_resolve_invocation,
    runtime::{dispatch_mcp, open_runtime},
    telemetry::InvocationLogger,
};
#[cfg(all(unix, not(feature = "local")))]
use shiyi_proto::Claim;
#[cfg(not(feature = "local"))]
use shiyi_proto::{ContextPlan, TRANSPORT_HEADER, VERSION, VERSION_HEADER};
#[cfg(not(feature = "local"))]
use std::time::Duration;
#[cfg(all(unix, not(feature = "local")))]
use std::{
    env, fs,
    os::unix::{fs::PermissionsExt, process::CommandExt},
    process::{Command, Stdio},
};
#[cfg(all(unix, not(feature = "local")))]
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::{UnixListener, UnixStream},
    sync::Notify,
    time::{interval, timeout},
};
#[cfg(not(feature = "local"))]
use url::{Host, Url};

use crate::config::ResolvedClientConfig;
use crate::ledger::{ClientLedgerState, PackedDelivery};

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(all(unix, not(feature = "local")))]
fn is_unauth<T>(r: &Result<T, String>) -> bool {
    r.as_ref()
        .is_err_and(|e| e.starts_with("remote server returned HTTP 401"))
}

pub fn rpc_error(id: Option<Value>, code: i64, msg: impl Into<String>) -> Value {
    json!({ "jsonrpc": "2.0", "id": id.unwrap_or(Value::Null), "error": { "code": code, "message": msg.into() } })
}

#[cfg(not(feature = "local"))]
pub fn should_bypass_proxy(base_url: &str) -> bool {
    Url::parse(base_url).ok().is_some_and(|u| match u.host() {
        Some(Host::Domain("localhost")) => true,
        Some(Host::Ipv4(v4)) => {
            v4.is_loopback()
                || v4.is_private()
                || (v4.octets()[0] == 100 && (64..=127).contains(&v4.octets()[1]))
        }
        Some(Host::Ipv6(v6)) => v6.is_loopback(),
        _ => false,
    })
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

#[cfg(all(unix, not(feature = "local")))]
type RelayResp = Result<(Option<Value>, Option<String>), String>;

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
    tool_sync_secs: u64,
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
        #[cfg_attr(not(feature = "local"), allow(unused_variables))] long_lived: bool,
    ) -> Result<Self, String> {
        let ledger_path = state_dir.join("ledger.json");
        let ledger = Mutex::new(ClientLedgerState::load(&ledger_path));
        #[cfg(not(feature = "local"))]
        {
            let url = cfg.url.clone().ok_or(
                "remote server URL is not configured (set url in ~/.config/shiyi/client.json, SHIYI_URL, or --url; install shiyi-local for standalone SQLite mode)",
            )?;
            Ok(Self {
                http: build_http(&url)?,
                url,
                token: cfg.token.clone(),
                resolve_timeout_ms: cfg.resolve_timeout_ms.unwrap_or(800),
                tool_sync_secs: cfg.tool_sync_secs.unwrap_or(300).max(5),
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

    pub async fn resolve_and_pack(
        &self,
        session_id: &str,
        ctx: &ResolveContext,
        mut event: ResolveEvent,
    ) -> PackedDelivery {
        event.text = event.text.take().map(|t| redact_secrets(&t));
        #[cfg(not(feature = "local"))]
        {
            let l = lock(&self.ledger);
            let fresh = l.tool_rules_fresh(
                &ctx.scope.namespace,
                self.tool_sync_secs.saturating_mul(1000),
            );
            if event.kind == EventKind::ToolCall && fresh && !l.may_match_tool_call(ctx, &event) {
                return PackedDelivery::default();
            }
            if fresh || (event.kind != EventKind::ToolCall && l.last_change_seq > 0) {
                event.last_change_seq.get_or_insert(l.last_change_seq);
            }
        }
        #[cfg(feature = "local")]
        event
            .last_change_seq
            .get_or_insert(lock(&self.ledger).last_change_seq);
        #[cfg(not(feature = "local"))]
        let res = {
            let ms = if event.kind == EventKind::Boot {
                self.resolve_timeout_ms.max(4_000)
            } else {
                self.resolve_timeout_ms
            };
            self.resolve_remote(ctx, &event, Duration::from_millis(ms))
                .await
        };
        #[cfg(feature = "local")]
        let res = {
            let start = Instant::now();
            let r = self.engine.resolve(ctx, &event);
            if let Some(logger) = &self.invocations {
                log_resolve_invocation(logger, "hook", "local-hook", ctx, &event, start, &r);
            }
            r.map(|p| (p, None)).map_err(|e| e.to_string())
        };
        let mut ledger = lock(&self.ledger);
        let (plan, server_version, stale) = match res {
            Ok((plan, ver)) => (plan, ver, false),
            Err(_) if event.kind == EventKind::Boot => (ledger.cached_boot_plan(), None, true),
            Err(_) => return PackedDelivery::default(),
        };
        let mut packed = ledger.pack_plan(session_id, ctx, event.kind, &plan, stale);
        packed.server_version = server_version;
        ledger.save(&self.ledger_path);
        packed
    }

    pub async fn handle_rpc(
        &self,
        #[cfg_attr(feature = "local", allow(unused_mut))] mut body: Value,
    ) -> Option<Value> {
        #[cfg(not(feature = "local"))]
        {
            if let Some(args) = body.pointer_mut("/params/arguments") {
                redact_json(args);
            }
            let id = body.get("id").cloned();
            match self.send_mcp_direct(&body, "mcp", None).await {
                Ok((val, _)) => {
                    if matches!(
                        body.pointer("/params/name").and_then(Value::as_str),
                        Some("memory_propose" | "memory_lifecycle" | "memory_undo_batch")
                    ) {
                        let mut l = ClientLedgerState::load(&self.ledger_path);
                        l.tool_rules_synced_ms = 0;
                        l.save(&self.ledger_path);
                    }
                    val
                }
                Err(e) => {
                    eprintln!("shiyi mcp: {e}");
                    id.map(|i| rpc_error(Some(i), -32000, e))
                }
            }
        }
        #[cfg(feature = "local")]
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

#[cfg(not(feature = "local"))]
impl Backend {
    async fn send_mcp_direct(
        &self,
        body: &Value,
        transport: &str,
        req_timeout: Option<Duration>,
    ) -> Result<(Option<Value>, Option<String>), String> {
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
        Ok((val, ver))
    }

    async fn resolve_remote(
        &self,
        ctx: &ResolveContext,
        event: &ResolveEvent,
        req_timeout: Duration,
    ) -> Result<(ContextPlan, Option<String>), String> {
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
        let (val, ver) = resp?;
        let val = val.ok_or("empty remote resolve response")?;
        if let Some(err) = val.get("error") {
            return Err(err.to_string());
        }
        if val["result"]["isError"] == true {
            return Err(val["result"]["content"][0]["text"]
                .as_str()
                .unwrap_or("mcp tool error")
                .into());
        }
        let plan = serde_json::from_value(val["result"]["structuredContent"].clone())
            .map_err(|e| format!("decode memory_resolve: {e}"))?;
        Ok((plan, ver))
    }
}

#[cfg(all(unix, not(feature = "local")))]
impl Backend {
    async fn sync_tool_rules_bg(&self, ns: &str) -> Result<(), String> {
        let mut l = ClientLedgerState::load(&self.ledger_path);
        let since = (l.tool_rules_ns == ns)
            .then_some(l.tool_rules_seq)
            .flatten();
        let rpc = json!({ "jsonrpc": "2.0", "id": 1, "method": "shiyi/tool_rules", "params": { "namespace": ns, "last_change_seq": since } });
        let (val, _) = self
            .send_mcp_direct(&rpc, "hook", Some(Duration::from_secs(5)))
            .await?;
        if let Some(res) = val.as_ref().and_then(|v| v.get("result"))
            && let Some(seq) = res["change_seq"].as_u64()
        {
            let rules = res
                .get("rules")
                .and_then(|r| serde_json::from_value::<Vec<Claim>>(r.clone()).ok());
            l.update_tool_rules(ns, seq, rules);
            l.save(&self.ledger_path);
        }
        Ok(())
    }

    async fn try_relay(&self, body: &Value, req_timeout: Duration) -> Option<RelayResp> {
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
        let mut line =
            serde_json::to_string(&(&self.url, VERSION, body, req_timeout.as_millis() as u64))
                .ok()?;
        line.push('\n');
        let res: RelayResp = timeout(req_timeout + Duration::from_millis(200), async {
            stream.write_all(line.as_bytes()).await.ok()?;
            let mut resp = String::new();
            BufReader::new(&mut stream)
                .read_line(&mut resp)
                .await
                .ok()?;
            serde_json::from_str(resp.trim()).ok()
        })
        .await
        .ok()
        .flatten()?;
        (!is_unauth(&res)).then_some(res)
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
    let (stop, mut last_active) = (Arc::new(Notify::new()), Instant::now());
    let mut tick = interval(Duration::from_secs(backend.tool_sync_secs));
    loop {
        let rem = idle_timeout.saturating_sub(last_active.elapsed());
        if rem.is_zero() {
            break;
        }
        tokio::select! {
            _ = stop.notified() => break,
            _ = tick.tick() => {
                let (b, s, ns) = (backend.clone(), stop.clone(), cfg.namespace.clone());
                tokio::spawn(async move {
                    if is_unauth(&b.sync_tool_rules_bg(&ns).await) {
                        s.notify_one();
                    }
                });
            }
            res = timeout(rem, listener.accept()) => match res {
                Ok(Ok((mut stream, _))) => {
                    last_active = Instant::now();
                    let (b, s) = (backend.clone(), stop.clone());
                    tokio::spawn(async move {
                        let mut line = String::new();
                        let Ok(Ok(_)) = timeout(Duration::from_secs(2), BufReader::new(&mut stream).read_line(&mut line)).await else { return };
                        let Ok((u, v, body, ms)) = serde_json::from_str::<(String, String, Value, u64)>(line.trim()) else { return };
                        if v != VERSION || u != b.url { s.notify_one(); return; }
                        let out = b.send_mcp_direct(&body, "hook", Some(Duration::from_millis(ms))).await;
                        if is_unauth(&out) { s.notify_one(); }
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
