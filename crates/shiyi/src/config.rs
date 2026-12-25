use std::{collections::BTreeMap, env, fs, path::PathBuf};

use serde::Deserialize;
use shiyi_core::DEFAULT_NAMESPACE;
#[cfg(feature = "local")]
use shiyi_core::embed::EmbeddingConfig;

#[derive(Debug, Clone, Default)]
pub struct ClientConfigOverrides {
    #[cfg(not(feature = "local"))]
    pub url: Option<String>,
    #[cfg(not(feature = "local"))]
    pub token: Option<String>,
    #[cfg(feature = "local")]
    pub db_path: Option<PathBuf>,
    pub namespace: Option<String>,
    #[cfg(not(feature = "local"))]
    pub timeout_ms: Option<u64>,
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

#[derive(Debug, Default, Deserialize)]
struct ClientConfigFile {
    #[cfg(not(feature = "local"))]
    url: Option<String>,
    #[cfg(not(feature = "local"))]
    token: Option<String>,
    #[cfg(feature = "local")]
    db_path: Option<String>,
    namespace: Option<String>,
    #[cfg(not(feature = "local"))]
    resolve_timeout_ms: Option<u64>,
    #[cfg(feature = "local")]
    embedding_url: Option<String>,
    #[cfg(feature = "local")]
    embedding_api_key: Option<String>,
    #[cfg(feature = "local")]
    embedding_model: Option<String>,
    #[cfg(feature = "local")]
    embedding_dimensions: Option<usize>,
    #[cfg(feature = "local")]
    embedding_timeout_ms: Option<u64>,
    #[cfg(feature = "local")]
    invocation_log_retention_days: Option<u64>,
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
                .map(|h| PathBuf::from(h).join(".config").join("shiyi"))
        })
        .unwrap_or_else(|| env::temp_dir().join("shiyi"))
}

pub fn home_shiyi_dir() -> PathBuf {
    home_shiyi_dir_with(&|k| env::var(k).ok())
}

pub fn parse_dotenv(content: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for raw in content.lines() {
        let line = raw.trim();
        let line = line.strip_prefix("export ").map_or(line, str::trim_start);
        let Some((k, v)) = (!line.is_empty() && !line.starts_with('#'))
            .then(|| line.split_once('='))
            .flatten()
        else {
            continue;
        };
        let key = k.trim();
        if !key.is_empty() {
            map.insert(key.to_string(), parse_dotenv_value(v.trim()));
        }
    }
    map
}

fn parse_dotenv_value(raw: &str) -> String {
    if let Some(rest) = raw.strip_prefix('\'')
        && let Some(end) = rest.find('\'')
    {
        return rest[..end].to_string();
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
                    Some(other) => {
                        out.push('\\');
                        out.push(other);
                    }
                    None => out.push('\\'),
                },
                _ => out.push(c),
            }
        }
        return out;
    }
    raw.split(" #").next().unwrap_or(raw).trim().to_string()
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
    let get = |k: &str| clean(env_get(k)).or_else(|| clean(dotenv.get(k).cloned()));

    let cfg_path = get("SHIYI_CONFIG")
        .map(PathBuf::from)
        .unwrap_or_else(|| base_dir.join("client.json"));
    let file: ClientConfigFile = fs::read(&cfg_path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();

    let namespace = clean(overrides.namespace.clone())
        .or_else(|| get("SHIYI_NAMESPACE"))
        .or_else(|| clean(file.namespace))
        .unwrap_or_else(|| DEFAULT_NAMESPACE.to_string());

    #[cfg(not(feature = "local"))]
    {
        ResolvedClientConfig {
            url: clean(overrides.url.clone())
                .or_else(|| get("SHIYI_URL"))
                .or_else(|| clean(file.url))
                .map(|u| u.trim_end_matches('/').to_string()),
            token: clean(overrides.token.clone())
                .or_else(|| get("SHIYI_TOKEN"))
                .or_else(|| clean(file.token)),
            namespace,
            resolve_timeout_ms: overrides
                .timeout_ms
                .or_else(|| get("SHIYI_TIMEOUT_MS").and_then(|v| v.parse().ok()))
                .or(file.resolve_timeout_ms),
            state_dir: base_dir.join("state"),
        }
    }

    #[cfg(feature = "local")]
    {
        let db_path = overrides
            .db_path
            .clone()
            .or_else(|| get("SHIYI_DB").map(PathBuf::from))
            .or_else(|| clean(file.db_path).map(PathBuf::from))
            .unwrap_or_else(|| base_dir.join("shiyi.db"));
        let data_dir = db_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| base_dir.clone());
        let embedding = match (
            get("SHIYI_EMBEDDING_URL").or_else(|| clean(file.embedding_url)),
            get("SHIYI_EMBEDDING_API_KEY").or_else(|| clean(file.embedding_api_key)),
            get("SHIYI_EMBEDDING_MODEL").or_else(|| clean(file.embedding_model)),
        ) {
            (Some(url), Some(api_key), Some(model)) => Some(EmbeddingConfig {
                url,
                api_key,
                model,
                dimensions: get("SHIYI_EMBEDDING_DIMENSIONS")
                    .and_then(|v| v.parse().ok())
                    .or(file.embedding_dimensions)
                    .filter(|&d| d > 0),
                timeout_ms: get("SHIYI_EMBEDDING_TIMEOUT_MS")
                    .and_then(|v| v.parse().ok())
                    .or(file.embedding_timeout_ms)
                    .unwrap_or(800)
                    .max(100),
            }),
            _ => None,
        };
        let retention = get("SHIYI_INVOCATION_LOG_RETENTION_DAYS")
            .and_then(|v| v.parse().ok())
            .or(file.invocation_log_retention_days)
            .unwrap_or(30);
        ResolvedClientConfig {
            db_path,
            data_dir,
            namespace,
            embedding,
            invocation_log_retention_days: retention,
            state_dir: base_dir.join("state"),
        }
    }
}
