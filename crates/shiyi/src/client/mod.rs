//! Shiyi (拾遗) client SDK: pure remote HTTP client (default) or full local engine (`local` feature).

pub mod ledger;

#[cfg(not(feature = "local"))]
use std::{
    net::IpAddr,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};
use std::{
    path::PathBuf,
    sync::{Mutex, MutexGuard},
};
#[cfg(feature = "local")]
use std::{sync::Arc, time::Instant};

#[cfg(not(feature = "local"))]
use reqwest::Client;
#[cfg(not(feature = "local"))]
use serde::de::DeserializeOwned;
#[cfg(not(feature = "local"))]
use serde_json::{Value, json};
use shiyi_core::{
    ContextPlan, CoreError, DEFAULT_TOTAL_TOKEN_BUDGET, ResolveContext, ResolveEvent,
    redact_secrets,
};
#[cfg(feature = "local")]
use shiyi_core::{
    MemoryEngine,
    embed::OpenAiEmbedder,
    telemetry::{InvocationLogger, InvocationRecord, summarize_resolve_plan},
};
use thiserror::Error;
#[cfg(not(feature = "local"))]
use url::Url;
use uuid::Uuid;

#[cfg(feature = "local")]
use crate::config::ResolvedClientConfig;
pub use ledger::{ClientLedgerState, PackedDelivery};

#[derive(Debug, Error)]
pub enum ClientError {
    #[error("core error: {0}")]
    Core(#[from] CoreError),
    #[cfg(not(feature = "local"))]
    #[error("http transport error: {0}")]
    Http(#[from] reqwest::Error),
    #[cfg(not(feature = "local"))]
    #[error("server returned {status}: {body}")]
    Server { status: u16, body: String },
    #[cfg(not(feature = "local"))]
    #[error("offline: operation requires online authoritative server")]
    OfflineRequired,
}

pub type ClientResult<T> = std::result::Result<T, ClientError>;

#[cfg(not(feature = "local"))]
#[derive(Debug, Clone)]
pub struct RemoteConfig {
    pub base_url: String,
    pub token: Option<String>,
    pub resolve_timeout_ms: u64,
    pub state_dir: PathBuf,
}

#[cfg(not(feature = "local"))]
impl RemoteConfig {
    pub fn new(base_url: impl Into<String>, token: Option<String>, state_dir: PathBuf) -> Self {
        Self {
            base_url: base_url.into().trim_end_matches('/').to_string(),
            token,
            resolve_timeout_ms: 120,
            state_dir,
        }
    }
}

#[cfg(not(feature = "local"))]
#[derive(Default)]
struct CircuitBreaker {
    failures: u32,
    open_until: Option<Instant>,
}

#[cfg(not(feature = "local"))]
impl CircuitBreaker {
    fn is_open(&self) -> bool {
        self.open_until.is_some_and(|u| Instant::now() < u)
    }
    fn ok(&mut self) {
        self.failures = 0;
        self.open_until = None;
    }
    fn fail(&mut self) {
        self.failures = self.failures.saturating_add(1);
        if self.failures >= 3 {
            self.open_until = Some(Instant::now() + Duration::from_secs(5));
        }
    }
}

#[cfg(feature = "local")]
pub fn open_local_runtime(
    cfg: &ResolvedClientConfig,
    run_backfill: bool,
) -> Result<(Arc<MemoryEngine>, Option<Arc<InvocationLogger>>), String> {
    let mut engine = MemoryEngine::open(&cfg.db_path)
        .map_err(|e| format!("open local db {}: {e}", cfg.db_path.display()))?;
    let mut embed_model = None;
    if let Some(ecfg) = cfg.embedding.clone() {
        let key = ecfg.model_key();
        let emb = OpenAiEmbedder::new(ecfg, tokio::runtime::Handle::current())
            .map_err(|e| format!("init embedder: {e}"))?;
        engine = engine.with_embedder(Arc::new(emb));
        embed_model = Some(key);
    }
    let engine = Arc::new(engine);
    if run_backfill && let Some(m) = embed_model {
        let eng = engine.clone();
        tokio::spawn(async move {
            match tokio::task::spawn_blocking(move || eng.backfill_embeddings(25)).await {
                Ok(Ok(n)) if n > 0 => {
                    eprintln!("shiyi local: embedding backfill indexed {n} claims (model={m})")
                }
                Ok(Err(e)) => eprintln!("shiyi local: embedding backfill failed (model={m}): {e}"),
                _ => {}
            }
        });
    }
    let invocations = (cfg.invocation_log_retention_days > 0)
        .then(|| {
            InvocationLogger::open(
                cfg.data_dir.join("invocations.db"),
                cfg.invocation_log_retention_days,
            )
            .ok()
            .map(Arc::new)
        })
        .flatten();
    Ok((engine, invocations))
}

#[cfg(not(feature = "local"))]
pub const VERSION_HEADER: &str = "x-shiyi-version";

#[cfg(not(feature = "local"))]
pub fn check_server_version(server_version: Option<&str>, warned: &AtomicBool) -> Option<String> {
    let srv = server_version?.trim().trim_start_matches('v');
    let cli = shiyi_core::VERSION.trim().trim_start_matches('v');
    if srv.is_empty() || srv == cli || warned.swap(true, Ordering::Relaxed) {
        return None;
    }
    Some(format!(
        "shiyi warning: client version ({cli}) does not match server version ({srv}); upgrade client or server to match"
    ))
}

pub struct ShiyiClient {
    #[cfg(not(feature = "local"))]
    http: Client,
    #[cfg(not(feature = "local"))]
    cfg: RemoteConfig,
    #[cfg(not(feature = "local"))]
    breaker: Mutex<CircuitBreaker>,
    #[cfg(not(feature = "local"))]
    version_warned: AtomicBool,
    #[cfg(feature = "local")]
    engine: Arc<MemoryEngine>,
    #[cfg(feature = "local")]
    invocations: Option<Arc<InvocationLogger>>,
    ledger_path: PathBuf,
    ledger: Mutex<ClientLedgerState>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl ShiyiClient {
    #[cfg(feature = "local")]
    pub fn local(
        engine: Arc<MemoryEngine>,
        invocations: Option<Arc<InvocationLogger>>,
        state_dir: PathBuf,
    ) -> Self {
        let ledger_path = state_dir.join("ledger.json");
        let ledger = Mutex::new(ClientLedgerState::load(&ledger_path));
        Self {
            engine,
            invocations,
            ledger_path,
            ledger,
        }
    }

    #[cfg(not(feature = "local"))]
    pub fn remote(cfg: RemoteConfig) -> ClientResult<Self> {
        let mut b = Client::builder().user_agent(format!("shiyi-client/{}", shiyi_core::VERSION));
        if should_bypass_proxy(&cfg.base_url) {
            b = b.no_proxy();
        }
        let ledger_path = cfg.state_dir.join("ledger.json");
        let ledger = Mutex::new(ClientLedgerState::load(&ledger_path));
        Ok(Self {
            http: b.build()?,
            cfg,
            breaker: Mutex::new(CircuitBreaker::default()),
            version_warned: AtomicBool::new(false),
            ledger_path,
            ledger,
        })
    }

    #[cfg(not(feature = "local"))]
    async fn mcp_call<T: DeserializeOwned>(
        &self,
        tool: &str,
        args: &Value,
        timeout: Duration,
    ) -> ClientResult<T> {
        if lock(&self.breaker).is_open() {
            return Err(ClientError::OfflineRequired);
        }
        let rpc = json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": { "name": tool, "arguments": args }
        });
        let mut req = self
            .http
            .post(format!("{}/mcp", self.cfg.base_url))
            .timeout(timeout)
            .json(&rpc);
        if let Some(tok) = &self.cfg.token {
            req = req.bearer_auth(tok);
        }
        match req.send().await {
            Ok(resp) if resp.status().is_success() => {
                if let Some(w) = check_server_version(
                    resp.headers()
                        .get(VERSION_HEADER)
                        .and_then(|v| v.to_str().ok()),
                    &self.version_warned,
                ) {
                    eprintln!("{w}");
                }
                lock(&self.breaker).ok();
                let val: Value = resp.json().await?;
                if let Some(err) = val.get("error") {
                    return Err(ClientError::Server {
                        status: 400,
                        body: err.to_string(),
                    });
                }
                let res = val.get("result").cloned().unwrap_or(Value::Null);
                if res.get("isError").and_then(Value::as_bool) == Some(true) {
                    let body = res["content"][0]["text"]
                        .as_str()
                        .unwrap_or("mcp tool error")
                        .to_string();
                    return Err(ClientError::Server { status: 400, body });
                }
                let content = res.get("structuredContent").cloned().unwrap_or(Value::Null);
                serde_json::from_value(content).map_err(|e| ClientError::Server {
                    status: 500,
                    body: format!("decode {tool}: {e}"),
                })
            }
            Ok(resp) => Err(ClientError::Server {
                status: resp.status().as_u16(),
                body: resp.text().await.unwrap_or_default(),
            }),
            Err(e) => {
                lock(&self.breaker).fail();
                Err(ClientError::Http(e))
            }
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
        let res = self.resolve_raw(ctx, &event).await;
        let mut ledger = lock(&self.ledger);
        let (plan, stale) = match res {
            Ok(plan) => (plan, false),
            Err(_) => {
                let eid = event
                    .event_id
                    .clone()
                    .unwrap_or_else(|| Uuid::now_v7().to_string());
                (ledger.cached_boot_plan(eid), true)
            }
        };
        let mut packed = ledger.pack_plan(session_id, event.kind, &plan, budget, stale);
        packed.timed_out = stale;
        ledger.save(&self.ledger_path);
        packed
    }

    pub async fn resolve_raw(
        &self,
        ctx: &ResolveContext,
        event: &ResolveEvent,
    ) -> ClientResult<ContextPlan> {
        #[cfg(not(feature = "local"))]
        {
            self.mcp_call(
                "memory_resolve",
                &json!({ "context": ctx, "event": event }),
                Duration::from_millis(self.cfg.resolve_timeout_ms),
            )
            .await
        }
        #[cfg(feature = "local")]
        {
            let start = Instant::now();
            let res = self.engine.resolve(ctx, event);
            if let Some(logger) = &self.invocations {
                let mut rec = InvocationRecord {
                    transport: "hook".into(),
                    operation: "memory_resolve".into(),
                    caller_id: "local-hook".into(),
                    namespace: ctx.scope.namespace.clone(),
                    project: ctx.scope.project.clone(),
                    agent: ctx.scope.agent.clone(),
                    event_kind: Some(event.kind.as_str().into()),
                    tool_name: event.tool_name.clone(),
                    query_text: event.text.clone(),
                    latency_ms: start.elapsed().as_millis() as u64,
                    ..InvocationRecord::default()
                };
                match &res {
                    Ok(plan) => {
                        let (cnt, keys, meta) = summarize_resolve_plan(plan);
                        rec.status_code = 200;
                        rec.ok = true;
                        rec.result_count = cnt;
                        rec.returned_keys = keys;
                        rec.meta = meta;
                    }
                    Err(e) => {
                        rec.status_code = 500;
                        rec.ok = false;
                        rec.error_message = Some(e.to_string());
                    }
                }
                logger.record(rec);
            }
            Ok(res?)
        }
    }

    pub fn queue_diagnostic(&self, session_id: &str, hint: String) {
        let mut ledger = lock(&self.ledger);
        let list = ledger
            .pending_diagnostics
            .entry(session_id.into())
            .or_default();
        if list.len() < 4 && !list.contains(&hint) {
            list.push(hint);
        }
        ledger.save(&self.ledger_path);
    }

    pub fn take_diagnostics(&self, session_id: &str) -> Vec<String> {
        let mut ledger = lock(&self.ledger);
        let hints = ledger
            .pending_diagnostics
            .remove(session_id)
            .unwrap_or_default();
        if !hints.is_empty() {
            ledger.save(&self.ledger_path);
        }
        hints
    }
}

#[cfg(not(feature = "local"))]
pub fn should_bypass_proxy(base_url: &str) -> bool {
    let Some(h) = Url::parse(base_url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_string))
    else {
        return false;
    };
    if h == "localhost" {
        return true;
    }
    match h.parse::<IpAddr>() {
        Ok(IpAddr::V4(v4)) => {
            v4.is_loopback()
                || v4.is_private()
                || (v4.octets()[0] == 100 && (64..=127).contains(&v4.octets()[1]))
        }
        Ok(IpAddr::V6(v6)) => v6.is_loopback(),
        Err(_) => false,
    }
}
