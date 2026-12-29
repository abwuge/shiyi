use std::{env, fs, path::PathBuf};

use serde_json::Value;
#[cfg(feature = "local")]
use shiyi_engine::embed::EmbeddingConfig;
use shiyi_proto::DEFAULT_NAMESPACE;

#[derive(Debug, Clone, Default, clap::Args)]
pub struct ClientConfigOverrides {
    #[cfg(not(feature = "local"))]
    #[arg(long)]
    pub url: Option<String>,
    #[cfg(not(feature = "local"))]
    #[arg(long)]
    pub token: Option<String>,
    #[cfg(feature = "local")]
    #[arg(long = "db")]
    pub db_path: Option<PathBuf>,
    #[arg(long)]
    pub namespace: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ResolvedClientConfig {
    #[cfg(not(feature = "local"))]
    pub url: String,
    #[cfg(not(feature = "local"))]
    pub token: Option<String>,
    #[cfg(not(feature = "local"))]
    pub resolve_timeout_ms: u64,
    #[cfg(not(feature = "local"))]
    pub tool_sync_secs: u64,
    #[cfg(feature = "local")]
    pub db_path: PathBuf,
    #[cfg(feature = "local")]
    pub data_dir: PathBuf,
    #[cfg(feature = "local")]
    pub embedding: Option<EmbeddingConfig>,
    #[cfg(feature = "local")]
    pub invocation_log_retention_days: u64,
    pub namespace: String,
    pub state_dir: PathBuf,
}

fn clean(v: Option<String>) -> Option<String> {
    v.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

pub fn load_client_config(overrides: &ClientConfigOverrides) -> ResolvedClientConfig {
    resolve_client_config_with(overrides, |k| env::var(k).ok())
}

pub fn resolve_client_config_with<F: Fn(&str) -> Option<String>>(
    overrides: &ClientConfigOverrides,
    env_get: F,
) -> ResolvedClientConfig {
    let ev = |k: &str| clean(env_get(k));
    let base = ev("SHIYI_CONFIG_DIR")
        .map(PathBuf::from)
        .or_else(|| {
            ev("HOME")
                .or_else(|| ev("USERPROFILE"))
                .map(|h| PathBuf::from(h).join(".config/shiyi"))
        })
        .unwrap_or_else(|| env::temp_dir().join("shiyi"));
    let path_or = |v: Option<String>, f| v.map_or_else(|| base.join(f), PathBuf::from);
    let file: Value = fs::read(path_or(ev("SHIYI_CONFIG"), "client.json"))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or(Value::Null);
    let get = |ek, jk| ev(ek).or_else(|| clean(file[jk].as_str().map(String::from)));
    let u64v = |ek, jk| {
        ev(ek)
            .and_then(|v| v.parse().ok())
            .or_else(|| file[jk].as_u64())
    };
    let namespace = clean(overrides.namespace.clone())
        .or_else(|| get("SHIYI_NAMESPACE", "namespace"))
        .unwrap_or_else(|| DEFAULT_NAMESPACE.into());
    let state_dir = base.join("state");

    #[cfg(not(feature = "local"))]
    return ResolvedClientConfig {
        url: clean(overrides.url.clone())
            .or_else(|| get("SHIYI_URL", "url"))
            .unwrap_or_default()
            .trim_end_matches('/')
            .into(),
        token: clean(overrides.token.clone()).or_else(|| get("SHIYI_TOKEN", "token")),
        resolve_timeout_ms: u64v("SHIYI_TIMEOUT_MS", "resolve_timeout_ms").unwrap_or(800),
        tool_sync_secs: u64v("SHIYI_TOOL_SYNC_SECS", "tool_sync_secs")
            .unwrap_or(300)
            .max(5),
        namespace,
        state_dir,
    };
    #[cfg(feature = "local")]
    {
        let db_path = overrides
            .db_path
            .clone()
            .unwrap_or_else(|| path_or(get("SHIYI_DB", "db_path"), "shiyi.db"));
        let data_dir = db_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(PathBuf::from)
            .unwrap_or(base);
        ResolvedClientConfig {
            db_path,
            data_dir,
            namespace,
            embedding: EmbeddingConfig::from_parts(
                get("SHIYI_EMBEDDING_URL", "embedding_url"),
                get("SHIYI_EMBEDDING_API_KEY", "embedding_api_key"),
                get("SHIYI_EMBEDDING_MODEL", "embedding_model"),
                u64v("SHIYI_EMBEDDING_DIMENSIONS", "embedding_dimensions").map(|d| d as usize),
                u64v("SHIYI_EMBEDDING_TIMEOUT_MS", "embedding_timeout_ms"),
            ),
            invocation_log_retention_days: u64v(
                "SHIYI_INVOCATION_LOG_RETENTION_DAYS",
                "invocation_log_retention_days",
            )
            .unwrap_or(30),
            state_dir,
        }
    }
}
