mod auth;
mod oauth;

use std::{net::SocketAddr, path::PathBuf, sync::Arc};

use axum::{
    Extension, Json, Router,
    extract::{DefaultBodyLimit, Request, State},
    http::{HeaderMap, HeaderName, HeaderValue, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use clap::{Args, Parser, Subcommand};
use serde_json::{Value, json};
use shiyi_engine::{
    DEFAULT_NAMESPACE, TRANSPORT_HEADER, VERSION, VERSION_HEADER,
    embed::EmbeddingConfig,
    retrieve::{active_tool_call_claims, current_change_seq},
    runtime::{LocalRuntime, RuntimeConfig},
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
    #[arg(long, env = "SHIYI_API_TOKEN", value_parser = non_empty)]
    api_token: String,
    #[arg(long, env = "SHIYI_PUBLIC_BASE_URL", value_parser = non_empty)]
    public_base_url: Option<String>,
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
    /// Update this native server from GitHub Releases
    Update,
}

struct AppState {
    runtime: LocalRuntime,
    auth: Arc<AuthGuard>,
    oauth_enabled: bool,
}

fn non_empty(value: &str) -> Result<String, &'static str> {
    match value.trim() {
        "" => Err("expected a non-empty value"),
        value => Ok(value.to_owned()),
    }
}

#[tokio::main]
async fn main() -> std::io::Result<()> {
    match Cli::parse().command {
        Command::Init => println!("SHIYI_API_TOKEN={}", random_token("shiyi_live_")),
        Command::Serve(args) => serve(*args).await,
        Command::Update => {
            if !cfg!(target_os = "linux") {
                eprintln!("Native shiyid releases are available only for Linux.");
                std::process::exit(1);
            }
            let status = std::process::Command::new("sh")
                .args([
                    "-c",
                    r#"script=$(curl -fsSL https://raw.githubusercontent.com/abwuge/shiyi/main/scripts/install.sh) && exec sh -c "$script" sh --server"#,
                ])
                .env("SHIYI_UPDATE_EXE", std::env::current_exe()?)
                .status()?;
            std::process::exit(status.code().unwrap_or(1));
        }
    }
    Ok(())
}

async fn serve(a: ServeArgs) {
    if !a.listen.ip().is_loopback() && !a.trust_proxy {
        eprintln!(
            "Refusing non-loopback bind {} without --trust-proxy.",
            a.listen
        );
        std::process::exit(2);
    }
    let token_hash = auth::token_hash(&a.api_token);
    let oauth = a.public_base_url.map(|base| {
        Arc::new(
            OAuth::open(&base, token_hash, a.data_dir.join("oauth-state.json"))
                .expect("init OAuth"),
        )
    });
    std::fs::create_dir_all(&a.data_dir).expect("create data_dir");
    let embedding = EmbeddingConfig::from_parts(
        a.embedding_url,
        a.embedding_api_key,
        a.embedding_model,
        a.embedding_dimensions,
        Some(a.embedding_timeout_ms),
    );
    let rt = RuntimeConfig {
        db_path: a.data_dir.join("shiyi.db"),
        data_dir: a.data_dir,
        embedding,
        retention_days: a.invocation_log_retention_days,
    }
    .open(true)
    .expect("open shiyid runtime");
    let (oauth_enabled, inv_on) = (oauth.is_some(), rt.invocations.is_some());
    let embed_label = rt.embedding_model.clone();
    let state = Arc::new(AppState {
        runtime: rt,
        auth: Arc::new(AuthGuard::new(token_hash, oauth.clone())),
        oauth_enabled,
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
        "oauth_enabled": s.oauth_enabled, "embedding_model": s.runtime.embedding_model,
        "invocation_logging": s.runtime.invocations.is_some()
    }))
}

async fn mcp_post(
    State(s): State<Arc<AppState>>,
    Extension(c): Extension<CallerIdentity>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if body.get("method").and_then(Value::as_str) == Some("shiyi/tool_rules") {
        let id = body.get("id").cloned().unwrap_or(Value::Null);
        let ns = body
            .pointer("/params/namespace")
            .and_then(Value::as_str)
            .filter(|v| !v.trim().is_empty())
            .unwrap_or(DEFAULT_NAMESPACE)
            .to_string();
        let since = body
            .pointer("/params/last_change_seq")
            .and_then(Value::as_u64);
        let engine = s.runtime.engine.clone();
        return match tokio::task::spawn_blocking(move || {
            engine.with_reader(|conn| {
                let seq = current_change_seq(conn, &ns)?;
                let rules = (since != Some(seq))
                    .then(|| active_tool_call_claims(conn, &ns))
                    .transpose()?;
                Ok(match rules {
                    Some(r) => json!({ "change_seq": seq, "rules": r }),
                    None => json!({ "change_seq": seq }),
                })
            })
        })
        .await
        {
            Ok(Ok(res)) => {
                Json(json!({ "jsonrpc": "2.0", "id": id, "result": res })).into_response()
            }
            Ok(Err(e)) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
            Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
        };
    }
    let transport = match headers.get(TRANSPORT_HEADER).and_then(|v| v.to_str().ok()) {
        Some("hook") => "hook",
        _ => "mcp",
    };
    match s
        .runtime
        .dispatch_mcp(
            transport,
            c.caller_id,
            s.oauth_enabled.then_some(OAUTH_SCOPE),
            body,
        )
        .await
    {
        Ok(Some(v)) => Json(v).into_response(),
        Ok(None) => StatusCode::ACCEPTED.into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e).into_response(),
    }
}
