mod auth;
mod oauth;

use std::{net::SocketAddr, path::PathBuf, sync::Arc};

use axum::{
    Extension, Json, Router,
    extract::{DefaultBodyLimit, Request, State},
    http::{HeaderName, HeaderValue, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use clap::{Args, Parser, Subcommand};
use serde_json::{Value, json};
use shiyi_engine::{
    MemoryEngine, VERSION, VERSION_HEADER,
    embed::EmbeddingConfig,
    mcp::handle_mcp_request,
    runtime::{open_runtime, spawn_backfill},
    telemetry::InvocationLogger,
};

use crate::{
    auth::{AuthGuard, CallerIdentity},
    oauth::{OAUTH_SCOPE, OAuth, random_token},
};

#[derive(Parser)]
#[command(
    name = "shiyid",
    version = VERSION,
    about = "Centralized Shiyi Streamable HTTP MCP server"
)]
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
}

fn non_empty(v: Option<String>) -> Option<String> {
    v.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

#[tokio::main]
async fn main() {
    match Cli::parse().command {
        Command::Init => {
            println!("SHIYI_API_TOKEN={}", random_token("shiyi_live_"));
            println!("SHIYI_OAUTH_PASSWORD={}", random_token("shiyi_key_"));
        }
        Command::Serve(args) => serve(*args).await,
    }
}

async fn serve(a: ServeArgs) {
    if !a.listen.ip().is_loopback() && !a.trust_proxy {
        eprintln!(
            "Refusing non-loopback bind {} without --trust-proxy.",
            a.listen
        );
        std::process::exit(2);
    }
    std::fs::create_dir_all(&a.data_dir).expect("create data_dir");
    let embedding = match (
        non_empty(a.embedding_url),
        non_empty(a.embedding_api_key),
        non_empty(a.embedding_model),
    ) {
        (Some(url), Some(api_key), Some(model)) => Some(EmbeddingConfig {
            url,
            api_key,
            model,
            dimensions: a.embedding_dimensions.filter(|&d| d > 0),
            timeout_ms: a.embedding_timeout_ms.max(100),
        }),
        _ => None,
    };
    let rt = open_runtime(
        &a.data_dir.join("shiyi.db"),
        &a.data_dir,
        embedding,
        a.invocation_log_retention_days,
        true,
        "",
    )
    .expect("open shiyid runtime");
    let oauth = match (non_empty(a.public_base_url), non_empty(a.oauth_password)) {
        (Some(base), Some(pass)) => Some(Arc::new(
            OAuth::open(&base, Arc::from(pass), a.data_dir.join("oauth-state.json"))
                .expect("init OAuth"),
        )),
        _ => None,
    };
    let (oauth_enabled, inv_on) = (oauth.is_some(), rt.invocations.is_some());
    let embed_label = rt.embedding_model.clone();
    let state = Arc::new(AppState {
        engine: rt.engine,
        invocations: rt.invocations,
        auth: Arc::new(AuthGuard::new(a.api_token, oauth.clone())),
        oauth_enabled,
        embedding_model: rt.embedding_model,
    });
    let protected = Router::new()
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
    let app = app.layer(middleware::from_fn(add_version_header));
    let listener = tokio::net::TcpListener::bind(a.listen).await.expect("bind");
    eprintln!(
        "shiyid listening on {} (oauth={oauth_enabled}, embedding={}, invocation_log={inv_on})",
        a.listen,
        embed_label.as_deref().unwrap_or("disabled")
    );
    axum::serve(listener, app)
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await
        .expect("serve");
}

async fn add_version_header(req: Request, next: Next) -> Response {
    let mut resp = next.run(req).await;
    if let Ok(v) = HeaderValue::from_str(VERSION) {
        resp.headers_mut()
            .insert(HeaderName::from_static(VERSION_HEADER), v);
    }
    resp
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
        "status": "ok", "service": "shiyid", "version": VERSION, "protocol_version": 1,
        "oauth_enabled": s.oauth_enabled, "embedding_model": s.embedding_model,
        "invocation_logging": s.invocations.is_some()
    }))
}

async fn mcp_post(
    State(s): State<Arc<AppState>>,
    Extension(c): Extension<CallerIdentity>,
    Json(body): Json<Value>,
) -> Response {
    if s.embedding_model.is_some()
        && body
            .get("params")
            .and_then(|p| p.get("name"))
            .and_then(Value::as_str)
            == Some("memory_maintain")
    {
        spawn_backfill(s.engine.clone(), None, "");
    }
    let (eng, inv, oauth, cid) = (
        s.engine.clone(),
        s.invocations.clone(),
        s.oauth_enabled,
        c.caller_id,
    );
    match tokio::task::spawn_blocking(move || {
        handle_mcp_request(
            &eng,
            inv.as_deref(),
            &cid,
            oauth.then_some(OAUTH_SCOPE),
            body,
        )
    })
    .await
    {
        Ok(Some(v)) => Json(v).into_response(),
        Ok(None) => StatusCode::ACCEPTED.into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}
