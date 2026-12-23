mod auth;
mod embed;
mod invocations;
mod mcp;
mod oauth;

use std::{convert::Infallible, net::SocketAddr, path::PathBuf, sync::Arc, time::Instant};

use axum::{
    Extension, Json, Router,
    extract::{DefaultBodyLimit, Path, Query, Request, State},
    http::StatusCode,
    middleware::{self, Next},
    response::{
        IntoResponse, Response,
        sse::{Event as SseEvent, KeepAlive, Sse},
    },
    routing::{get, post},
};
use clap::{Args, Parser, Subcommand};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use shiyi_core::{
    ActorRole, BatchProposalRequest, ClaimStatus, CoreError, DEFAULT_NAMESPACE, MemoryEngine,
    ResolveContext, ResolveEvent,
};
use tokio::sync::broadcast;
use tokio_stream::{StreamExt, wrappers::BroadcastStream};

use crate::{
    auth::{AuthGuard, CallerIdentity, random_token},
    embed::{EmbeddingConfig, OpenAiEmbedder},
    invocations::{InvocationLogger, InvocationQuery, InvocationRecord, summarize_resolve_plan},
    mcp::handle_mcp_request,
    oauth::OAuth,
};

#[derive(Parser)]
#[command(name = "shiyid", version = shiyi_core::VERSION, about = "Centralized Shiyi (拾遗) memory server")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Args)]
struct ServeArgs {
    #[arg(long, env = "SHIYI_LISTEN", default_value = "127.0.0.1:7420")]
    listen: SocketAddr,
    #[arg(long, env = "SHIYI_DATA_DIR", default_value = "./data")]
    data_dir: PathBuf,
    #[arg(long, env = "SHIYI_API_TOKEN")]
    api_token: Option<String>,
    #[arg(long, env = "SHIYI_PUBLIC_BASE_URL")]
    public_base_url: Option<String>,
    #[arg(long, env = "SHIYI_OAUTH_PASSWORD")]
    oauth_password: Option<String>,
    #[arg(long, env = "SHIYI_TRUST_PROXY", default_value_t = false)]
    trust_proxy: bool,
    #[arg(long, env = "SHIYI_EMBEDDING_URL")]
    embedding_url: Option<String>,
    #[arg(long, env = "SHIYI_EMBEDDING_API_KEY")]
    embedding_api_key: Option<String>,
    #[arg(long, env = "SHIYI_EMBEDDING_MODEL")]
    embedding_model: Option<String>,
    #[arg(long, env = "SHIYI_EMBEDDING_DIMENSIONS")]
    embedding_dimensions: Option<usize>,
    #[arg(long, env = "SHIYI_EMBEDDING_TIMEOUT_MS", default_value_t = 800)]
    embedding_timeout_ms: u64,
    #[arg(
        long,
        env = "SHIYI_INVOCATION_LOG_RETENTION_DAYS",
        default_value_t = 30
    )]
    invocation_log_retention_days: u64,
}

#[derive(Subcommand)]
enum Command {
    Serve(Box<ServeArgs>),
    Init,
}

struct AppState {
    engine: Arc<MemoryEngine>,
    invocations: Option<Arc<InvocationLogger>>,
    auth: Arc<AuthGuard>,
    oauth_enabled: bool,
    embedding_model: Option<String>,
    events_tx: broadcast::Sender<String>,
    data_dir: PathBuf,
}

#[derive(Deserialize)]
struct ResolveBody {
    #[serde(default)]
    context: ResolveContext,
    event: ResolveEvent,
}
#[derive(Deserialize)]
struct ExplainBody {
    query: String,
    #[serde(default)]
    context: ResolveContext,
}
#[derive(Deserialize)]
struct UndoBody {
    batch_id: String,
    actor_id: Option<String>,
    #[serde(default)]
    reason: String,
}
#[derive(Deserialize)]
struct SearchBody {
    #[serde(default = "default_ns")]
    namespace: String,
    project: Option<String>,
    uri_prefix: Option<String>,
    #[serde(default)]
    query: String,
    #[serde(default = "default_limit")]
    limit: usize,
}
#[derive(Deserialize)]
struct LookupBody {
    id_or_uri: String,
    #[serde(default = "default_ns")]
    namespace: String,
}
#[derive(Deserialize)]
struct TransitionBody {
    #[serde(default)]
    actor_role: ActorRole,
    actor_id: Option<String>,
    #[serde(default)]
    reason: String,
}
#[derive(Deserialize)]
struct MaintainBody {
    undo_retention_days: Option<u64>,
}
#[derive(Deserialize)]
struct ChangesQuery {
    #[serde(default = "default_ns")]
    namespace: String,
    #[serde(default)]
    since_seq: u64,
    #[serde(default = "default_limit")]
    limit: usize,
}
#[derive(Deserialize)]
struct StatsQuery {
    since_ms: Option<i64>,
    #[serde(default = "default_limit")]
    top_n: usize,
}

fn default_ns() -> String {
    DEFAULT_NAMESPACE.to_string()
}
fn default_limit() -> usize {
    20
}

#[tokio::main]
async fn main() {
    match Cli::parse().command {
        Command::Init => {
            println!("SHIYI_API_TOKEN={}", random_token("shiyi_live_"));
            println!("SHIYI_OAUTH_PASSWORD={}", random_token("shiyi_key_"));
        }
        Command::Serve(args) => {
            let ServeArgs {
                listen,
                data_dir,
                api_token,
                public_base_url,
                oauth_password,
                trust_proxy,
                embedding_url,
                embedding_api_key,
                embedding_model,
                embedding_dimensions,
                embedding_timeout_ms,
                invocation_log_retention_days,
            } = *args;
            if !listen.ip().is_loopback() && !trust_proxy {
                eprintln!("Refusing non-loopback bind {listen} without --trust-proxy.");
                std::process::exit(2);
            }
            std::fs::create_dir_all(&data_dir).expect("create data_dir");
            let mut engine = MemoryEngine::open(data_dir.join("shiyi.db")).expect("open db");
            let invocations = if invocation_log_retention_days > 0 {
                Some(Arc::new(
                    InvocationLogger::open(
                        data_dir.join("invocations.db"),
                        invocation_log_retention_days,
                    )
                    .expect("open invocations db"),
                ))
            } else {
                None
            };
            let active_embed_model = match (embedding_url, embedding_api_key, embedding_model) {
                (Some(url), Some(api_key), Some(model))
                    if !url.trim().is_empty()
                        && !api_key.trim().is_empty()
                        && !model.trim().is_empty() =>
                {
                    let cfg = EmbeddingConfig {
                        url: url.trim().to_string(),
                        api_key: api_key.trim().to_string(),
                        model: model.trim().to_string(),
                        dimensions: embedding_dimensions.filter(|&d| d > 0),
                        timeout_ms: embedding_timeout_ms.max(100),
                    };
                    let key = cfg.model_key();
                    let embedder = OpenAiEmbedder::new(cfg, tokio::runtime::Handle::current())
                        .expect("init embedder");
                    engine = engine.with_embedder(Arc::new(embedder));
                    Some(key)
                }
                _ => None,
            };
            let engine = Arc::new(engine);
            if let Some(ref model_key) = active_embed_model {
                let eng = engine.clone();
                let m = model_key.clone();
                tokio::spawn(async move {
                    match tokio::task::spawn_blocking(move || eng.backfill_embeddings(25)).await {
                        Ok(Ok(n)) => eprintln!("embedding backfill indexed {n} claims (model={m})"),
                        Ok(Err(e)) => eprintln!("embedding backfill failed (model={m}): {e}"),
                        Err(e) => eprintln!("embedding backfill task error: {e}"),
                    }
                });
            }
            let oauth = match (public_base_url, oauth_password) {
                (Some(base), Some(pass)) if !base.trim().is_empty() && !pass.trim().is_empty() => {
                    Some(Arc::new(
                        OAuth::open(&base, Arc::from(pass), data_dir.join("oauth-state.json"))
                            .expect("init OAuth"),
                    ))
                }
                _ => None,
            };
            let oauth_enabled = oauth.is_some();
            let invocation_logging = invocations.is_some();
            let state = Arc::new(AppState {
                engine,
                invocations,
                auth: Arc::new(AuthGuard::new(api_token, oauth.clone())),
                oauth_enabled,
                embedding_model: active_embed_model.clone(),
                events_tx: broadcast::channel(256).0,
                data_dir,
            });
            let protected = Router::new()
                .route("/v1/resolve", post(v1_resolve))
                .route("/v1/propose-batch", post(v1_propose_batch))
                .route("/v1/explain", post(v1_explain))
                .route("/v1/undo-batch", post(v1_undo_batch))
                .route("/v1/search", post(v1_search))
                .route("/v1/claims/lookup", post(v1_lookup))
                .route("/v1/claims/{id}/{action}", post(v1_transition))
                .route("/v1/maintain", post(v1_maintain))
                .route("/v1/changes", get(v1_changes))
                .route("/v1/invocations", get(v1_invocations_list))
                .route("/v1/invocations/stats", get(v1_invocations_stats))
                .route("/v1/events", get(v1_events))
                .route("/v1/snapshot", post(v1_snapshot))
                .route(
                    "/mcp",
                    post(mcp_post).delete(|| async { StatusCode::NO_CONTENT }),
                )
                .layer(middleware::from_fn_with_state(state.clone(), require_auth))
                .layer(DefaultBodyLimit::max(2 * 1024 * 1024))
                .with_state(state.clone());

            let mut app = Router::new()
                .route("/healthz", get(healthz))
                .with_state(state)
                .merge(protected);
            if let Some(o) = oauth {
                app = app.merge(o.router());
            }
            let listener = tokio::net::TcpListener::bind(listen).await.expect("bind");
            eprintln!(
                "shiyid listening on {listen} (oauth={oauth_enabled}, embedding={}, invocation_log={invocation_logging})",
                active_embed_model.as_deref().unwrap_or("disabled")
            );
            axum::serve(listener, app)
                .with_graceful_shutdown(async {
                    let _ = tokio::signal::ctrl_c().await;
                })
                .await
                .expect("serve");
        }
    }
}

async fn require_auth(State(s): State<Arc<AppState>>, mut req: Request, next: Next) -> Response {
    match s.auth.authenticate(&req) {
        Ok(caller) => {
            req.extensions_mut().insert(caller);
            next.run(req).await
        }
        Err(resp) => resp,
    }
}

async fn healthz(State(s): State<Arc<AppState>>) -> Json<Value> {
    Json(json!({
        "status": "ok",
        "service": "shiyid",
        "version": shiyi_core::VERSION,
        "protocol_version": 1,
        "oauth_enabled": s.oauth_enabled,
        "embedding_model": s.embedding_model,
        "invocation_logging": s.invocations.is_some()
    }))
}

fn core_err_status(err: &CoreError) -> StatusCode {
    match err {
        CoreError::NotFound(_) => StatusCode::NOT_FOUND,
        CoreError::RevConflict { .. } => StatusCode::CONFLICT,
        CoreError::PermissionDenied(_) => StatusCode::FORBIDDEN,
        CoreError::Validation(_) | CoreError::CycleDetected => StatusCode::BAD_REQUEST,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

async fn run_core<T, F>(eng: Arc<MemoryEngine>, f: F) -> Response
where
    T: Serialize + Send + 'static,
    F: FnOnce(&MemoryEngine) -> shiyi_core::Result<T> + Send + 'static,
{
    match tokio::task::spawn_blocking(move || f(&eng)).await {
        Ok(Ok(val)) => Json(val).into_response(),
        Ok(Err(err)) => (
            core_err_status(&err),
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

async fn run_logged<T, F, M>(
    state: Arc<AppState>,
    mut rec: InvocationRecord,
    f: F,
    summarize: M,
) -> Response
where
    T: Serialize + Send + 'static,
    F: FnOnce(&MemoryEngine) -> shiyi_core::Result<T> + Send + 'static,
    M: FnOnce(&T, &mut InvocationRecord) + Send + 'static,
{
    let start = Instant::now();
    let eng = state.engine.clone();
    let logger = state.invocations.clone();
    match tokio::task::spawn_blocking(move || {
        let res = f(&eng);
        match &res {
            Ok(val) => {
                rec.status_code = 200;
                rec.ok = true;
                summarize(val, &mut rec);
            }
            Err(err) => {
                rec.status_code = core_err_status(err).as_u16();
                rec.ok = false;
                rec.error_message = Some(err.to_string());
            }
        }
        rec.latency_ms = start.elapsed().as_millis() as u64;
        if let Some(inv) = logger {
            inv.record(rec);
        }
        res
    })
    .await
    {
        Ok(Ok(val)) => Json(val).into_response(),
        Ok(Err(err)) => (
            core_err_status(&err),
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

fn rest_rec(operation: &str, caller: &CallerIdentity, namespace: &str) -> InvocationRecord {
    InvocationRecord {
        transport: "rest".into(),
        operation: operation.into(),
        caller_id: caller.caller_id.clone(),
        namespace: namespace.into(),
        meta: json!({}),
        ..InvocationRecord::default()
    }
}

async fn v1_resolve(
    State(s): State<Arc<AppState>>,
    Extension(c): Extension<CallerIdentity>,
    Json(b): Json<ResolveBody>,
) -> Response {
    let mut rec = rest_rec("resolve", &c, &b.context.scope.namespace);
    rec.project = b.context.scope.project.clone();
    rec.agent = b.context.scope.agent.clone();
    rec.event_kind = Some(b.event.kind.as_str().to_string());
    rec.tool_name = b.event.tool_name.clone();
    rec.query_text = b.event.text.clone();
    run_logged(
        s,
        rec,
        move |e| e.resolve(&b.context, &b.event),
        |plan, r| {
            let (cnt, uris, meta) = summarize_resolve_plan(plan);
            r.result_count = cnt;
            r.returned_uris = uris;
            r.meta = meta;
        },
    )
    .await
}

async fn v1_explain(
    State(s): State<Arc<AppState>>,
    Extension(c): Extension<CallerIdentity>,
    Json(b): Json<ExplainBody>,
) -> Response {
    let mut rec = rest_rec("explain", &c, &b.context.scope.namespace);
    rec.project = b.context.scope.project.clone();
    rec.query_text = Some(b.query.clone());
    run_logged(
        s,
        rec,
        move |e| e.explain(&b.query, &b.context, None),
        |report, r| {
            r.result_count = report.entries.len();
            r.returned_uris = report
                .entries
                .iter()
                .take(20)
                .map(|e| e.claim.uri.clone())
                .collect();
        },
    )
    .await
}

async fn v1_search(
    State(s): State<Arc<AppState>>,
    Extension(c): Extension<CallerIdentity>,
    Json(b): Json<SearchBody>,
) -> Response {
    let mut rec = rest_rec("search", &c, &b.namespace);
    rec.project = b.project.clone();
    rec.query_text = if !b.query.is_empty() {
        Some(b.query.clone())
    } else {
        b.uri_prefix.as_ref().map(|p| format!("prefix:{p}"))
    };
    rec.meta = json!({ "uri_prefix": b.uri_prefix, "limit": b.limit });
    run_logged(
        s,
        rec,
        move |e| {
            e.search(
                &b.namespace,
                b.project.as_deref(),
                b.uri_prefix.as_deref(),
                &b.query,
                b.limit,
            )
        },
        |claims, r| {
            r.result_count = claims.len();
            r.returned_uris = claims.iter().take(20).map(|cl| cl.uri.clone()).collect();
        },
    )
    .await
}

async fn v1_lookup(
    State(s): State<Arc<AppState>>,
    Extension(c): Extension<CallerIdentity>,
    Json(b): Json<LookupBody>,
) -> Response {
    let mut rec = rest_rec("get", &c, &b.namespace);
    rec.query_text = Some(b.id_or_uri.clone());
    run_logged(
        s,
        rec,
        move |e| e.get_claim(&b.id_or_uri, &b.namespace),
        |detail, r| {
            r.result_count = 1;
            r.returned_uris = vec![detail.claim.uri.clone()];
        },
    )
    .await
}

async fn v1_propose_batch(
    State(s): State<Arc<AppState>>,
    Extension(c): Extension<CallerIdentity>,
    Json(mut b): Json<BatchProposalRequest>,
) -> Response {
    if b.actor_id.is_empty() || b.actor_id == "agent" {
        b.actor_id = c.caller_id.clone();
    }
    let rec = rest_rec("propose", &c, &b.namespace);
    let actor_role = b.actor_role.as_str().to_string();
    let proposal_count = b.proposals.len();
    let tx = s.events_tx.clone();
    run_logged(
        s,
        rec,
        move |e| {
            let res = e.submit_batch(&b)?;
            let _ = tx.send(
                json!({ "change_seq": res.change_seq, "batch_id": res.batch_id }).to_string(),
            );
            Ok(res)
        },
        move |res, r| {
            r.result_count = res.outcomes.len();
            r.meta = json!({
                "batch_id": res.batch_id,
                "actor_role": actor_role,
                "proposal_count": proposal_count,
                "verdicts": res.outcomes.iter().map(|o| o.verdict.as_str()).collect::<Vec<_>>(),
            });
        },
    )
    .await
}

async fn v1_undo_batch(
    State(s): State<Arc<AppState>>,
    Extension(c): Extension<CallerIdentity>,
    Json(b): Json<UndoBody>,
) -> Response {
    let mut rec = rest_rec("undo", &c, DEFAULT_NAMESPACE);
    rec.query_text = Some(b.batch_id.clone());
    let actor = b.actor_id.unwrap_or(c.caller_id);
    let tx = s.events_tx.clone();
    run_logged(
        s,
        rec,
        move |e| {
            let res = e.undo_batch(&b.batch_id, &actor, &b.reason)?;
            let _ = tx.send(
                json!({ "change_seq": res.change_seq, "undo_batch_id": res.undo_batch_id })
                    .to_string(),
            );
            Ok(res)
        },
        |res, r| {
            r.result_count = res.reverted_claim_ids.len();
            r.meta = json!({ "conflicts": res.conflicts.len() });
        },
    )
    .await
}

async fn v1_transition(
    State(s): State<Arc<AppState>>,
    Path((id, action)): Path<(String, String)>,
    Extension(c): Extension<CallerIdentity>,
    Json(b): Json<TransitionBody>,
) -> Response {
    let status = match action.as_str() {
        "archive" => ClaimStatus::Archived,
        "revoke" => ClaimStatus::Revoked,
        "purge" => ClaimStatus::Purged,
        _ => return (StatusCode::NOT_FOUND, "unknown action").into_response(),
    };
    let mut rec = rest_rec("lifecycle", &c, DEFAULT_NAMESPACE);
    rec.query_text = Some(format!("{action}:{id}"));
    let actor = b.actor_id.unwrap_or(c.caller_id);
    let tx = s.events_tx.clone();
    let act_name = action.clone();
    run_logged(
        s,
        rec,
        move |e| {
            let (claim, seq) = e.transition_status(&id, status, b.actor_role, &actor, &b.reason)?;
            let _ = tx.send(
                json!({ "change_seq": seq, "claim_id": claim.id, "status": status.as_str() })
                    .to_string(),
            );
            Ok(claim)
        },
        move |claim, r| {
            r.result_count = 1;
            r.returned_uris = vec![claim.uri.clone()];
            r.meta = json!({ "action": act_name });
        },
    )
    .await
}

async fn v1_maintain(
    State(s): State<Arc<AppState>>,
    Extension(c): Extension<CallerIdentity>,
    Json(b): Json<MaintainBody>,
) -> Response {
    if s.embedding_model.is_some() {
        let eng = s.engine.clone();
        tokio::spawn(async move {
            let _ = tokio::task::spawn_blocking(move || eng.backfill_embeddings(25)).await;
        });
    }
    let rec = rest_rec("maintain", &c, DEFAULT_NAMESPACE);
    let pruned_inv = s.invocations.as_ref().map_or(0, |inv| inv.prune());
    run_logged(
        s,
        rec,
        move |e| e.maintain(b.undo_retention_days),
        move |_, r| {
            r.meta = json!({ "pruned_invocations": pruned_inv });
        },
    )
    .await
}

async fn v1_changes(
    State(s): State<Arc<AppState>>,
    Extension(c): Extension<CallerIdentity>,
    Query(q): Query<ChangesQuery>,
) -> Response {
    let mut rec = rest_rec("changes", &c, &q.namespace);
    rec.meta = json!({ "since_seq": q.since_seq, "limit": q.limit });
    run_logged(
        s,
        rec,
        move |e| e.changes_since(&q.namespace, q.since_seq, q.limit),
        |resp, r| {
            r.result_count = resp.entries.len();
        },
    )
    .await
}

async fn v1_invocations_list(
    State(s): State<Arc<AppState>>,
    Query(q): Query<InvocationQuery>,
) -> Response {
    let Some(inv) = s.invocations.clone() else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "error": "invocation logging is disabled" })),
        )
            .into_response();
    };
    match tokio::task::spawn_blocking(move || inv.list(&q)).await {
        Ok(Ok(entries)) => Json(json!({ "entries": entries })).into_response(),
        Ok(Err(e)) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": e })),
        )
            .into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

async fn v1_invocations_stats(
    State(s): State<Arc<AppState>>,
    Query(q): Query<StatsQuery>,
) -> Response {
    let Some(inv) = s.invocations.clone() else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "error": "invocation logging is disabled" })),
        )
            .into_response();
    };
    match tokio::task::spawn_blocking(move || inv.stats(q.since_ms, q.top_n)).await {
        Ok(Ok(stats)) => Json(stats).into_response(),
        Ok(Err(e)) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": e })),
        )
            .into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

async fn v1_events(
    State(s): State<Arc<AppState>>,
) -> Sse<impl tokio_stream::Stream<Item = Result<SseEvent, Infallible>>> {
    let stream = BroadcastStream::new(s.events_tx.subscribe()).filter_map(|m| {
        m.ok()
            .map(|d| Ok(SseEvent::default().event("change").data(d)))
    });
    Sse::new(stream).keep_alive(KeepAlive::default())
}

async fn v1_snapshot(
    State(s): State<Arc<AppState>>,
    Extension(c): Extension<CallerIdentity>,
) -> Response {
    if !c.is_admin {
        return (StatusCode::FORBIDDEN, "admin token required").into_response();
    }
    let dest = s
        .data_dir
        .join(format!("snapshot-{}.db", uuid::Uuid::now_v7()));
    run_core(s.engine.clone(), move |e| {
        e.export_snapshot(&dest)?;
        Ok(json!({ "snapshot_path": dest.display().to_string() }))
    })
    .await
}

async fn mcp_post(
    State(s): State<Arc<AppState>>,
    Extension(c): Extension<CallerIdentity>,
    Json(body): Json<Value>,
) -> Response {
    let (eng, inv, oauth, cid) = (
        s.engine.clone(),
        s.invocations.clone(),
        s.oauth_enabled,
        c.caller_id,
    );
    match tokio::task::spawn_blocking(move || {
        handle_mcp_request(&eng, inv.as_deref(), &cid, oauth, body)
    })
    .await
    {
        Ok(Some(v)) => Json(v).into_response(),
        Ok(None) => StatusCode::ACCEPTED.into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}
