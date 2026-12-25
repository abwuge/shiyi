use std::{collections::BTreeMap, env, fs, path::PathBuf};

use serde_json::Value;
#[cfg(feature = "local")]
use shiyi_engine::embed::EmbeddingConfig;
use shiyi_proto::DEFAULT_NAMESPACE;

#[derive(Debug, Clone, Default)]
pub struct ClientConfigOverrides {
    #[cfg(not(feature = "local"))]
    pub url: Option<String>,
    #[cfg(not(feature = "local"))]
    pub token: Option<String>,
    #[cfg(feature = "local")]
    pub db_path: Option<PathBuf>,
    pub namespace: Option<String>,
}

#[cfg(not(feature = "local"))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedClientConfig {
    pub url: Option<String>,
    pub token: Option<String>,
    pub namespace: String,
    pub resolve_timeout_ms: Option<u64>,
    pub state_dir: PathBuf,
}

#[cfg(feature = "local")]
#[derive(Debug, Clone)]
pub struct ResolvedClientConfig {
    pub db_path: PathBuf,
    pub data_dir: PathBuf,
    pub namespace: String,
    pub embedding: Option<EmbeddingConfig>,
    pub invocation_log_retention_days: u64,
    pub state_dir: PathBuf,
}

fn clean(v: Option<String>) -> Option<String> {
    v.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

pub fn home_shiyi_dir_with<F: Fn(&str) -> Option<String>>(env_get: &F) -> PathBuf {
    clean(env_get("SHIYI_CONFIG_DIR"))
        .map(PathBuf::from)
        .or_else(|| {
            clean(env_get("HOME"))
                .or_else(|| clean(env_get("USERPROFILE")))
                .map(|h| PathBuf::from(h).join(".config/shiyi"))
        })
        .unwrap_or_else(|| env::temp_dir().join("shiyi"))
}

pub fn parse_dotenv(content: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for raw in content.lines() {
        let line = raw.trim();
        let line = line.strip_prefix("export ").map_or(line, str::trim_start);
        if let Some((k, v)) = (!line.is_empty() && !line.starts_with('#'))
            .then(|| line.split_once('='))
            .flatten()
            && !k.trim().is_empty()
        {
            map.insert(k.trim().into(), parse_dotenv_value(v.trim()));
        }
    }
    map
}

fn parse_dotenv_value(raw: &str) -> String {
    if let Some(rest) = raw.strip_prefix('\'')
        && let Some(end) = rest.find('\'')
    {
        return rest[..end].into();
    }
    if let Some(rest) = raw.strip_prefix('"') {
        let (mut out, mut chars) = (String::with_capacity(rest.len()), rest.chars());
        while let Some(c) = chars.next() {
            match c {
                '"' => return out,
                '\\' => match chars.next() {
                    Some('n') => out.push('\n'),
                    Some('r') => out.push('\r'),
                    Some('t') => out.push('\t'),
                    Some(esc @ ('"' | '\\')) => out.push(esc),
                    Some(o) => out.push_str(&format!("\\{o}")),
                    None => out.push('\\'),
                },
                _ => out.push(c),
            }
        }
        return out;
    }
    raw.split(" #").next().unwrap_or(raw).trim().into()
}

pub fn load_client_config(overrides: &ClientConfigOverrides) -> ResolvedClientConfig {
    resolve_client_config_with(overrides, |k| env::var(k).ok())
}

pub fn resolve_client_config_with<F: Fn(&str) -> Option<String>>(
    overrides: &ClientConfigOverrides,
    env_get: F,
) -> ResolvedClientConfig {
    let base_dir = home_shiyi_dir_with(&env_get);
    let dotenv_path = clean(env_get("SHIYI_ENV_FILE"))
        .map(PathBuf::from)
        .unwrap_or_else(|| base_dir.join(".env"));
    let dotenv = fs::read_to_string(&dotenv_path)
        .map(|s| parse_dotenv(&s))
        .unwrap_or_default();
    let get_env = |k: &str| clean(env_get(k)).or_else(|| clean(dotenv.get(k).cloned()));
    let cfg_path = get_env("SHIYI_CONFIG")
        .map(PathBuf::from)
        .unwrap_or_else(|| base_dir.join("client.json"));
    let file: Value = fs::read(&cfg_path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or(Value::Null);
    let get = |env_k: &str, json_k: &str| {
        get_env(env_k).or_else(|| clean(file.get(json_k).and_then(Value::as_str).map(String::from)))
    };
    let get_u64 = |env_k: &str, json_k: &str| {
        get_env(env_k)
            .and_then(|v| v.parse::<u64>().ok())
            .or_else(|| file.get(json_k).and_then(Value::as_u64))
    };
    let namespace = clean(overrides.namespace.clone())
        .or_else(|| get("SHIYI_NAMESPACE", "namespace"))
        .unwrap_or_else(|| DEFAULT_NAMESPACE.into());

    #[cfg(not(feature = "local"))]
    {
        ResolvedClientConfig {
            url: clean(overrides.url.clone())
                .or_else(|| get("SHIYI_URL", "url"))
                .map(|u| u.trim_end_matches('/').into()),
            token: clean(overrides.token.clone()).or_else(|| get("SHIYI_TOKEN", "token")),
            namespace,
            resolve_timeout_ms: get_u64("SHIYI_TIMEOUT_MS", "resolve_timeout_ms"),
            state_dir: base_dir.join("state"),
        }
    }
    #[cfg(feature = "local")]
    {
        let db_path = overrides
            .db_path
            .clone()
            .or_else(|| get("SHIYI_DB", "db_path").map(PathBuf::from))
            .unwrap_or_else(|| base_dir.join("shiyi.db"));
        let data_dir = db_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| base_dir.clone());
        let embedding = match (
            get("SHIYI_EMBEDDING_URL", "embedding_url"),
            get("SHIYI_EMBEDDING_API_KEY", "embedding_api_key"),
            get("SHIYI_EMBEDDING_MODEL", "embedding_model"),
        ) {
            (Some(url), Some(api_key), Some(model)) => Some(EmbeddingConfig {
                url,
                api_key,
                model,
                dimensions: get_u64("SHIYI_EMBEDDING_DIMENSIONS", "embedding_dimensions")
                    .map(|d| d as usize)
                    .filter(|&d| d > 0),
                timeout_ms: get_u64("SHIYI_EMBEDDING_TIMEOUT_MS", "embedding_timeout_ms")
                    .unwrap_or(800)
                    .max(100),
            }),
            _ => None,
        };
        ResolvedClientConfig {
            db_path,
            data_dir,
            namespace,
            embedding,
            invocation_log_retention_days: get_u64(
                "SHIYI_INVOCATION_LOG_RETENTION_DAYS",
                "invocation_log_retention_days",
            )
            .unwrap_or(30),
            state_dir: base_dir.join("state"),
        }
    }
}
