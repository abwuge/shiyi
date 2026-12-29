use super::*;
use reqwest::Client;
use shiyi_proto::{ContextPlan, TRANSPORT_HEADER, VERSION, VERSION_HEADER};
use std::time::Duration;
#[cfg(unix)]
use std::{
    env, fs,
    os::unix::{fs::PermissionsExt, process::CommandExt},
    process::{Command, Stdio},
    sync::Arc,
    time::Instant,
};
#[cfg(unix)]
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::{UnixListener, UnixStream},
    sync::Notify,
    time::{interval, timeout},
};
use url::{Host, Url};

#[cfg(unix)]
fn is_unauth<T>(r: &Result<T, String>) -> bool {
    r.as_ref()
        .is_err_and(|e| e.starts_with("remote server returned HTTP 401"))
}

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

pub(super) fn build_http(base_url: &str) -> Result<Client, String> {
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

fn redact_json(val: &mut Value) {
    match val {
        Value::String(s) => *s = redact_secrets(s),
        Value::Array(arr) => arr.iter_mut().for_each(redact_json),
        Value::Object(map) => map.values_mut().for_each(redact_json),
        _ => {}
    }
}

#[cfg(unix)]
type RelayResp = Result<(Option<Value>, Option<String>), String>;

impl Backend {
    pub async fn handle_rpc(&self, mut body: Value) -> Option<Value> {
        if let Some(args) = body.pointer_mut("/params/arguments") {
            redact_json(args);
        }

        match self.send_mcp_direct(&body, "mcp", None).await {
            Ok((val, _)) => {
                let writes = ["memory_propose", "memory_lifecycle", "memory_undo_batch"];
                if writes.iter().any(|name| body["params"]["name"] == *name) {
                    let mut l = ClientLedgerState::load(&self.ledger_path);
                    l.tool_rules_synced_ms = 0;
                    l.save(&self.ledger_path);
                }
                val
            }
            Err(e) => {
                eprintln!("shiyi mcp: {e}");
                let id = body.get("id")?.clone();
                Some(rpc_error(Some(id), -32000, e))
            }
        }
    }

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

    pub(super) async fn resolve_remote(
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

#[cfg(unix)]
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
        let ms = req_timeout.as_millis() as u64;
        let mut line = serde_json::to_string(&(&self.config.url, VERSION, body, ms)).ok()?;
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

#[cfg(unix)]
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
