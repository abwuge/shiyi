//! Unified remote/local backend for `shiyi hook` and `shiyi mcp`.

#[cfg(any(feature = "local", unix))]
use std::time::Instant;
use std::{
    path::PathBuf,
    sync::{Mutex, MutexGuard},
};

use serde_json::{Value, json};
use shiyi_proto::{EventKind, ResolveContext, ResolveEvent, redact_secrets};

#[cfg(not(feature = "local"))]
use reqwest::Client;
#[cfg(feature = "local")]
use shiyi_engine::{
    mcp::log_resolve_invocation,
    runtime::{LocalRuntime, dispatch_mcp, open_runtime},
};
#[cfg(not(feature = "local"))]
use shiyi_proto::{ContextPlan, TRANSPORT_HEADER, VERSION, VERSION_HEADER};
#[cfg(not(feature = "local"))]
use std::time::Duration;
#[cfg(all(unix, not(feature = "local")))]
use std::{
    env, fs,
    os::unix::{fs::PermissionsExt, process::CommandExt},
    process::{Command, Stdio},
    sync::Arc,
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
    if base_url.is_empty() {
        return Err("remote server URL is not configured (set SHIYI_URL or --url; install shiyi-local for standalone SQLite mode)".into());
    }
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
    config: ResolvedClientConfig,
    #[cfg(all(unix, not(feature = "local")))]
    pub(crate) spawn_relay: bool,
    #[cfg(feature = "local")]
    runtime: LocalRuntime,
    ledger_path: PathBuf,
    ledger: Mutex<ClientLedgerState>,
}

impl Backend {
    pub fn open(
        cfg: &ResolvedClientConfig,
        #[cfg_attr(not(feature = "local"), allow(unused_variables))] long_lived: bool,
    ) -> Result<Self, String> {
        let ledger_path = cfg.state_dir.join("ledger.json");
        Ok(Self {
            ledger: Mutex::new(ClientLedgerState::load(&ledger_path)),
            ledger_path,
            #[cfg(feature = "local")]
            runtime: open_runtime(
                &cfg.db_path,
                &cfg.data_dir,
                cfg.embedding.clone(),
                cfg.invocation_log_retention_days,
                long_lived,
            )?,
            #[cfg(not(feature = "local"))]
            http: build_http(&cfg.url)?,
            #[cfg(not(feature = "local"))]
            config: cfg.clone(),
            #[cfg(all(unix, not(feature = "local")))]
            spawn_relay: false,
        })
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
                self.config.tool_sync_secs.saturating_mul(1000),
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
        let res = self.resolve_remote(ctx, &event).await;
        #[cfg(feature = "local")]
        let res = {
            let start = Instant::now();
            let r = self.runtime.engine.resolve(ctx, &event);
            if let Some(logger) = &self.runtime.invocations {
                log_resolve_invocation(logger, "hook", "local-hook", ctx, &event, start, &r);
            }
            r.ok().map(|p| (p, None))
        };
        let mut ledger = lock(&self.ledger);
        let (plan, server_version, stale) = match res {
            Some((plan, ver)) => (plan, ver, false),
            None if event.kind == EventKind::Boot => (ledger.cached_boot_plan(), None, true),
            None => return PackedDelivery::default(),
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
            self.runtime.engine.clone(),
            self.runtime.invocations.clone(),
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
            .post(format!("{}/mcp", self.config.url))
            .header("Accept", "application/json, text/event-stream")
            .header(TRANSPORT_HEADER, transport)
            .json(body);
        if let Some(t) = req_timeout {
            req = req.timeout(t);
        }
        if let Some(tok) = &self.config.token {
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
        let body = text.trim();
        if !(200..300).contains(&status) {
            return Err(format!("remote server returned HTTP {status}: {body}"));
        }
        let val = (!body.is_empty())
            .then(|| serde_json::from_str(body))
            .transpose()
            .map_err(|e| format!("invalid remote mcp response: {e}"))?;
        Ok((val, ver))
    }

    async fn resolve_remote(
        &self,
        ctx: &ResolveContext,
        event: &ResolveEvent,
    ) -> Option<(ContextPlan, Option<String>)> {
        let mut ms = self.config.resolve_timeout_ms;
        if event.kind == EventKind::Boot {
            ms = ms.max(4000);
        }
        let timeout = Duration::from_millis(ms);
        let rpc = json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": { "name": "memory_resolve", "arguments": { "context": ctx, "event": event } }
        });
        #[cfg(unix)]
        let relay = self.try_relay(&rpc, timeout).await;
        #[cfg(not(unix))]
        let relay = None;
        let (val, version) = match relay {
            Some(reply) => reply,
            None => self.send_mcp_direct(&rpc, "hook", Some(timeout)).await,
        }
        .ok()?;
        let mut val = val?;
        if val.get("error").is_some() || val["result"]["isError"] == true {
            return None;
        }
        let content = val.pointer_mut("/result/structuredContent")?.take();
        let plan = serde_json::from_value(content).ok()?;
        Some((plan, version))
    }
}

#[cfg(all(unix, not(feature = "local")))]
impl Backend {
    async fn sync_tool_rules_bg(&self, ns: &str) -> Result<(), String> {
        let mut l = ClientLedgerState::load(&self.ledger_path);
        let since = l.tool_rules_seq.filter(|_| l.tool_rules_ns == ns);
        let rpc = json!({ "jsonrpc": "2.0", "id": 1, "method": "shiyi/tool_rules", "params": { "namespace": ns, "last_change_seq": since } });
        let (val, _) = self
            .send_mcp_direct(&rpc, "hook", Some(Duration::from_secs(5)))
            .await?;
        if let Some(res) = val.as_ref().and_then(|v| v.get("result"))
            && let Some(seq) = res["change_seq"].as_u64()
        {
            let rules = serde_json::from_value(res["rules"].clone()).ok();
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
        let mut line = serde_json::to_string(&(
            &self.config.url,
            VERSION,
            body,
            req_timeout.as_millis() as u64,
        ))
        .ok()?;
        line.push('\n');
        let res: RelayResp = timeout(req_timeout + Duration::from_millis(200), async {
            stream.write_all(line.as_bytes()).await.ok()?;
            let mut lines = BufReader::new(stream).lines();
            serde_json::from_str(&lines.next_line().await.ok()??).ok()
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
    let backend = Arc::new(Backend::open(cfg, true)?);
    let listener = UnixListener::bind(&sock).map_err(|e| e.to_string())?;
    let _ = fs::set_permissions(&sock, fs::Permissions::from_mode(0o600));
    let (stop, mut last_active) = (Arc::new(Notify::new()), Instant::now());
    let mut tick = interval(Duration::from_secs(backend.config.tool_sync_secs));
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
                        if v != VERSION || u != b.config.url { s.notify_one(); return; }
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
