mod auth;
mod embed;
mod mcp;
mod oauth;

use std::{convert::Infallible, net::SocketAddr, path::PathBuf, sync::Arc};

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
}

#[derive(Subcommand)]
enum Command {
    Serve(Box<ServeArgs>),
    Init,
}

struct AppState {
    engine: Arc<MemoryEngine>,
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
            } = *args;
            if !listen.ip().is_loopback() && !trust_proxy {
                eprintln!("Refusing non-loopback bind {listen} without --trust-proxy.");
                std::process::exit(2);
            }
            std::fs::create_dir_all(&data_dir).expect("create data_dir");
            let mut engine = MemoryEngine::open(data_dir.join("shiyi.db")).expect("open db");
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
            let state = Arc::new(AppState {
                engine,
                auth: Arc::new(AuthGuard::new(api_token, oauth.clone())),
                oauth_enabled,
                embedding_model: active_embed_model.clone(),
                events_tx: broadcast::channel(256).0,
                data_dir,
            });
            let protected = Router::new()
                .route(
                    "/v1/resolve",
                    post(
                        |State(s): State<Arc<AppState>>, Json(b): Json<ResolveBody>| async move {
                            run_core(s.engine.clone(), move |e| e.resolve(&b.context, &b.event))
                                .await
                        },
                    ),
                )
                .route("/v1/propose-batch", post(v1_propose_batch))
                .route(
                    "/v1/explain",
                    post(
                        |State(s): State<Arc<AppState>>, Json(b): Json<ExplainBody>| async move {
                            run_core(s.engine.clone(), move |e| {
                                e.explain(&b.query, &b.context, None)
                            })
                            .await
                        },
                    ),
                )
                .route("/v1/undo-batch", post(v1_undo_batch))
                .route(
                    "/v1/search",
                    post(
                        |State(s): State<Arc<AppState>>, Json(b): Json<SearchBody>| async move {
                            run_core(s.engine.clone(), move |e| {
                                e.search(
                                    &b.namespace,
                                    b.project.as_deref(),
                                    b.uri_prefix.as_deref(),
                                    &b.query,
                                    b.limit,
                                )
                            })
                            .await
                        },
                    ),
                )
                .route(
                    "/v1/claims/lookup",
                    post(
                        |State(s): State<Arc<AppState>>, Json(b): Json<LookupBody>| async move {
                            run_core(s.engine.clone(), move |e| {
                                e.get_claim(&b.id_or_uri, &b.namespace)
                            })
                            .await
                        },
                    ),
                )
                .route("/v1/claims/{id}/{action}", post(v1_transition))
                .route(
                    "/v1/maintain",
                    post(
                        |State(s): State<Arc<AppState>>, Json(b): Json<MaintainBody>| async move {
                            if s.embedding_model.is_some() {
                                let eng = s.engine.clone();
                                tokio::spawn(async move {
                                    let _ = tokio::task::spawn_blocking(move || {
                                        eng.backfill_embeddings(25)
                                    })
                                    .await;
                                });
                            }
                            run_core(s.engine.clone(), move |e| e.maintain(b.undo_retention_days))
                                .await
                        },
                    ),
                )
                .route(
                    "/v1/changes",
                    get(
                        |State(s): State<Arc<AppState>>, Query(q): Query<ChangesQuery>| async move {
                            run_core(s.engine.clone(), move |e| {
                                e.changes_since(&q.namespace, q.since_seq, q.limit)
                            })
                            .await
                        },
                    ),
                )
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
                "shiyid listening on {listen} (oauth={oauth_enabled}, embedding={})",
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
    Json(
        json!({ "status": "ok", "service": "shiyid", "version": shiyi_core::VERSION, "protocol_version": 1, "oauth_enabled": s.oauth_enabled, "embedding_model": s.embedding_model }),
    )
}

async fn run_core<T, F>(eng: Arc<MemoryEngine>, f: F) -> Response
where
    T: Serialize + Send + 'static,
    F: FnOnce(&MemoryEngine) -> shiyi_core::Result<T> + Send + 'static,
{
    match tokio::task::spawn_blocking(move || f(&eng)).await {
        Ok(Ok(val)) => Json(val).into_response(),
        Ok(Err(err)) => {
            let status = match &err {
                CoreError::NotFound(_) => StatusCode::NOT_FOUND,
                CoreError::RevConflict { .. } => StatusCode::CONFLICT,
                CoreError::PermissionDenied(_) => StatusCode::FORBIDDEN,
                CoreError::Validation(_) | CoreError::CycleDetected => StatusCode::BAD_REQUEST,
                _ => StatusCode::INTERNAL_SERVER_ERROR,
            };
            (status, Json(json!({ "error": err.to_string() }))).into_response()
        }
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

async fn v1_propose_batch(
    State(s): State<Arc<AppState>>,
    Extension(c): Extension<CallerIdentity>,
    Json(mut b): Json<BatchProposalRequest>,
) -> Response {
    if b.actor_id.is_empty() || b.actor_id == "agent" {
        b.actor_id = c.caller_id;
    }
    let tx = s.events_tx.clone();
    run_core(s.engine.clone(), move |e| {
        let res = e.submit_batch(&b)?;
        let _ =
            tx.send(json!({ "change_seq": res.change_seq, "batch_id": res.batch_id }).to_string());
        Ok(res)
    })
    .await
}

async fn v1_undo_batch(
    State(s): State<Arc<AppState>>,
    Extension(c): Extension<CallerIdentity>,
    Json(b): Json<UndoBody>,
) -> Response {
    let actor = b.actor_id.unwrap_or(c.caller_id);
    let tx = s.events_tx.clone();
    run_core(s.engine.clone(), move |e| {
        let res = e.undo_batch(&b.batch_id, &actor, &b.reason)?;
        let _ = tx.send(
            json!({ "change_seq": res.change_seq, "undo_batch_id": res.undo_batch_id }).to_string(),
        );
        Ok(res)
    })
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
    let actor = b.actor_id.unwrap_or(c.caller_id);
    let tx = s.events_tx.clone();
    run_core(s.engine.clone(), move |e| {
        let (claim, seq) = e.transition_status(&id, status, b.actor_role, &actor, &b.reason)?;
        let _ = tx.send(
            json!({ "change_seq": seq, "claim_id": claim.id, "status": status.as_str() })
                .to_string(),
        );
        Ok(claim)
    })
    .await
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
    let (eng, oauth, cid) = (s.engine.clone(), s.oauth_enabled, c.caller_id);
    match tokio::task::spawn_blocking(move || handle_mcp_request(&eng, &cid, oauth, body)).await {
        Ok(Some(v)) => Json(v).into_response(),
        Ok(None) => StatusCode::ACCEPTED.into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}
