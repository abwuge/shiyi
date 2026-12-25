//! Dual-mode Shiyi (拾遗) client SDK with delivery ledger, caching, circuit breaker, and redaction.

pub mod ledger;
pub mod outbox;

use std::{
    net::IpAddr,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
    time::{Duration, Instant},
};

use reqwest::Client;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use shiyi_core::{
    ActorRole, BatchProposalRequest, BatchProposalResult, Claim, ClaimDetail, ClaimStatus,
    ContextPlan, CoreError, CoreExplainEntry, CoreExplainReport, DEFAULT_TOTAL_TOKEN_BUDGET,
    MaintainReport, MemoryEngine, ProposalOp, ResolveContext, ResolveEvent, UndoBatchResult,
    redact_secrets,
};
use thiserror::Error;
use url::Url;
use uuid::Uuid;

pub use ledger::{ClientLedgerState, DeliveryRecord, DeliveryStatus, PackedDelivery};
pub use outbox::OfflineOutbox;

#[derive(Debug, Error)]
pub enum ClientError {
    #[error("core error: {0}")]
    Core(#[from] CoreError),
    #[error("http transport error: {0}")]
    Http(#[from] reqwest::Error),
    #[error("server returned {status}: {body}")]
    Server { status: u16, body: String },
    #[error("offline: operation requires online authoritative server")]
    OfflineRequired,
}

pub type ClientResult<T> = std::result::Result<T, ClientError>;

#[derive(Debug, Clone)]
pub struct RemoteConfig {
    pub base_url: String,
    pub token: Option<String>,
    pub resolve_timeout_ms: u64,
    pub state_dir: PathBuf,
}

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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UnifiedExplainEntry {
    pub core: CoreExplainEntry,
    pub client_deliveries: Vec<DeliveryRecord>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UnifiedExplainReport {
    pub query: String,
    pub change_seq: u64,
    pub entries: Vec<UnifiedExplainEntry>,
}

#[derive(Default)]
struct CircuitBreaker {
    failures: u32,
    open_until: Option<Instant>,
}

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

enum Backend {
    Local(Arc<MemoryEngine>),
    Remote {
        http: Client,
        cfg: RemoteConfig,
        breaker: Mutex<CircuitBreaker>,
    },
}

pub struct ShiyiClient {
    backend: Backend,
    ledger_path: PathBuf,
    outbox_path: PathBuf,
    ledger: Mutex<ClientLedgerState>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl ShiyiClient {
    fn init(backend: Backend, state_dir: &Path) -> Self {
        let ledger_path = state_dir.join("ledger.json");
        let ledger = Mutex::new(ClientLedgerState::load(&ledger_path));
        Self {
            backend,
            ledger_path,
            outbox_path: state_dir.join("outbox.json"),
            ledger,
        }
    }

    pub fn local(engine: Arc<MemoryEngine>, state_dir: PathBuf) -> Self {
        Self::init(Backend::Local(engine), &state_dir)
    }

    pub fn remote(cfg: RemoteConfig) -> ClientResult<Self> {
        let mut b = Client::builder().user_agent(format!("shiyi-client/{}", shiyi_core::VERSION));
        if should_bypass_proxy(&cfg.base_url) {
            b = b.no_proxy();
        }
        let dir = cfg.state_dir.clone();
        Ok(Self::init(
            Backend::Remote {
                http: b.build()?,
                cfg,
                breaker: Mutex::new(CircuitBreaker::default()),
            },
            &dir,
        ))
    }

    async fn post<T: DeserializeOwned>(
        &self,
        path: &str,
        body: &Value,
        timeout: Duration,
        gated: bool,
    ) -> ClientResult<T> {
        let Backend::Remote { http, cfg, breaker } = &self.backend else {
            unreachable!()
        };
        if gated && lock(breaker).is_open() {
            return Err(ClientError::OfflineRequired);
        }
        let mut req = http
            .post(format!("{}{path}", cfg.base_url))
            .timeout(timeout)
            .json(body);
        if let Some(tok) = &cfg.token {
            req = req.bearer_auth(tok);
        }
        match req.send().await {
            Ok(resp) if resp.status().is_success() => {
                lock(breaker).ok();
                Ok(resp.json().await?)
            }
            Ok(resp) => Err(ClientError::Server {
                status: resp.status().as_u16(),
                body: resp.text().await.unwrap_or_default(),
            }),
            Err(e) => {
                lock(breaker).fail();
                Err(ClientError::Http(e))
            }
        }
    }

    async fn rpc<T: DeserializeOwned>(&self, path: &str, body: &Value) -> ClientResult<T> {
        self.post(path, body, Duration::from_secs(10), false).await
    }

    async fn dispatch<T: DeserializeOwned>(
        &self,
        path: &str,
        body: Value,
        local: impl FnOnce(&MemoryEngine) -> shiyi_core::Result<T>,
    ) -> ClientResult<T> {
        match &self.backend {
            Backend::Local(e) => Ok(local(e)?),
            Backend::Remote { .. } => self.rpc(path, &body).await,
        }
    }

    pub async fn resolve_and_pack(
        &self,
        session_id: &str,
        compaction_epoch: u32,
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
        let mut packed = ledger.pack_plan(
            session_id,
            compaction_epoch,
            event.kind,
            &plan,
            budget,
            stale,
        );
        packed.timed_out = stale;
        ledger.save(&self.ledger_path);
        packed
    }

    pub async fn resolve_raw(
        &self,
        ctx: &ResolveContext,
        event: &ResolveEvent,
    ) -> ClientResult<ContextPlan> {
        match &self.backend {
            Backend::Local(e) => Ok(e.resolve(ctx, event)?),
            Backend::Remote { cfg, .. } => {
                let timeout = Duration::from_millis(cfg.resolve_timeout_ms);
                self.post(
                    "/v1/resolve",
                    &json!({ "context": ctx, "event": event }),
                    timeout,
                    true,
                )
                .await
            }
        }
    }

    pub async fn propose_batch(
        &self,
        mut req: BatchProposalRequest,
    ) -> ClientResult<BatchProposalResult> {
        redact_batch_request(&mut req);
        req.idempotency_key
            .get_or_insert_with(|| Uuid::new_v4().to_string());
        match &self.backend {
            Backend::Local(e) => Ok(e.submit_batch(&req)?),
            Backend::Remote { .. } => {
                let res = self
                    .rpc("/v1/propose-batch", &serde_json::to_value(&req).unwrap())
                    .await;
                if matches!(res, Err(ClientError::Http(_))) {
                    let mut outbox = OfflineOutbox::load(&self.outbox_path);
                    if outbox.enqueue(req) {
                        outbox.save(&self.outbox_path);
                    }
                }
                res
            }
        }
    }

    pub async fn explain(
        &self,
        query: &str,
        ctx: &ResolveContext,
        event_id: Option<&str>,
    ) -> ClientResult<UnifiedExplainReport> {
        let clean = redact_secrets(query);
        let core_report: CoreExplainReport = self
            .dispatch(
                "/v1/explain",
                json!({ "query": clean, "context": ctx }),
                |e| e.explain(&clean, ctx, None),
            )
            .await?;
        let entries = core_report
            .entries
            .into_iter()
            .map(|core| UnifiedExplainEntry {
                client_deliveries: lock(&self.ledger).recent_deliveries(&core.claim.id, event_id),
                core,
            })
            .collect();
        Ok(UnifiedExplainReport {
            query: core_report.query,
            change_seq: core_report.change_seq,
            entries,
        })
    }

    pub async fn undo_batch(
        &self,
        batch_id: &str,
        actor_id: &str,
        reason: &str,
    ) -> ClientResult<UndoBatchResult> {
        let body = json!({ "batch_id": batch_id, "actor_id": actor_id, "reason": reason });
        self.dispatch("/v1/undo-batch", body, |e| {
            e.undo_batch(batch_id, actor_id, reason)
        })
        .await
    }

    pub async fn search(
        &self,
        namespace: &str,
        project: Option<&str>,
        key_prefix: Option<&str>,
        query: &str,
        limit: usize,
    ) -> ClientResult<Vec<Claim>> {
        let body = json!({ "namespace": namespace, "project": project, "key_prefix": key_prefix, "query": redact_secrets(query), "limit": limit });
        self.dispatch("/v1/search", body, |e| {
            e.search(namespace, project, key_prefix, query, limit)
        })
        .await
    }

    pub async fn get_claim(&self, id_or_key: &str, namespace: &str) -> ClientResult<ClaimDetail> {
        let body = json!({ "id_or_key": id_or_key, "namespace": namespace });
        self.dispatch("/v1/claims/lookup", body, |e| {
            e.get_claim(id_or_key, namespace)
        })
        .await
    }

    pub async fn transition_status(
        &self,
        claim_id: &str,
        status: ClaimStatus,
        actor_role: ActorRole,
        actor_id: &str,
        reason: &str,
    ) -> ClientResult<Claim> {
        let action = match status {
            ClaimStatus::Archived => "archive",
            ClaimStatus::Revoked => "revoke",
            ClaimStatus::Purged => "purge",
            _ => return Err(ClientError::OfflineRequired),
        };
        let body = json!({ "actor_role": actor_role, "actor_id": actor_id, "reason": reason });
        self.dispatch(&format!("/v1/claims/{claim_id}/{action}"), body, |e| {
            Ok(
                e.transition_status(claim_id, status, actor_role, actor_id, reason)?
                    .0,
            )
        })
        .await
    }

    pub async fn maintain(&self, undo_retention_days: Option<u64>) -> ClientResult<MaintainReport> {
        let body = json!({ "undo_retention_days": undo_retention_days });
        self.dispatch("/v1/maintain", body, |e| e.maintain(undo_retention_days))
            .await
    }

    pub async fn flush_outbox(&self) -> usize {
        let mut outbox = OfflineOutbox::load(&self.outbox_path);
        let mut flushed = 0usize;
        while let Some(item) = outbox.pop_front() {
            if self.propose_batch(item.clone()).await.is_ok() {
                flushed += 1;
            } else {
                outbox.push_front(item);
                break;
            }
        }
        outbox.save(&self.outbox_path);
        flushed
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

fn redact_batch_request(req: &mut BatchProposalRequest) {
    for prop in &mut req.proposals {
        prop.reason = redact_secrets(&prop.reason);
        prop.evidences
            .iter_mut()
            .for_each(|ev| ev.summary = redact_secrets(&ev.summary));
        match &mut prop.op {
            ProposalOp::Create { draft } | ProposalOp::Supersede { draft, .. } => {
                (draft.title, draft.cue, draft.body) = (
                    redact_secrets(&draft.title),
                    redact_secrets(&draft.cue),
                    redact_secrets(&draft.body),
                );
            }
            ProposalOp::Update {
                title, cue, body, ..
            } => {
                for field in [title, cue, body] {
                    *field = field.as_deref().map(redact_secrets);
                }
            }
            _ => {}
        }
    }
}
