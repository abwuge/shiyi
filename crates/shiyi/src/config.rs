use std::{collections::BTreeMap, env, fs, path::PathBuf};

use serde::Deserialize;
use shiyi_core::DEFAULT_NAMESPACE;

#[derive(Debug, Clone, Default)]
pub struct ClientConfigOverrides {
    pub url: Option<String>,
    pub token: Option<String>,
    pub db_path: Option<PathBuf>,
    pub namespace: Option<String>,
    pub timeout_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedClientConfig {
    pub url: Option<String>,
    pub token: Option<String>,
    pub db_path: PathBuf,
    pub namespace: String,
    pub resolve_timeout_ms: Option<u64>,
    pub state_dir: PathBuf,
}

#[derive(Debug, Default, Deserialize)]
struct ClientConfigFile {
    url: Option<String>,
    token: Option<String>,
    db_path: Option<String>,
    namespace: Option<String>,
    resolve_timeout_ms: Option<u64>,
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

    let (cli_url, cli_db) = (clean(overrides.url.clone()), overrides.db_path.clone());
    let (env_url, env_db) = (clean(env_get("SHIYI_URL")), clean(env_get("SHIYI_DB")));
    let (dot_url, dot_db) = (
        clean(dotenv.get("SHIYI_URL").cloned()),
        clean(dotenv.get("SHIYI_DB").cloned()),
    );
    let url = [
        (cli_url, cli_db.is_some()),
        (env_url, env_db.is_some()),
        (dot_url, dot_db.is_some()),
        (clean(file.url), false),
    ]
    .into_iter()
    .find_map(|(u, has_db)| u.map(Some).or_else(|| has_db.then_some(None)))
    .flatten()
    .map(|u| u.trim_end_matches('/').to_string());

    let db_path = cli_db
        .or_else(|| env_db.map(PathBuf::from))
        .or_else(|| dot_db.map(PathBuf::from))
        .or_else(|| clean(file.db_path).map(PathBuf::from))
        .unwrap_or_else(|| base_dir.join("shiyi.db"));

    ResolvedClientConfig {
        url,
        token: clean(overrides.token.clone())
            .or_else(|| get("SHIYI_TOKEN"))
            .or_else(|| clean(file.token)),
        db_path,
        namespace: clean(overrides.namespace.clone())
            .or_else(|| get("SHIYI_NAMESPACE"))
            .or_else(|| clean(file.namespace))
            .unwrap_or_else(|| DEFAULT_NAMESPACE.to_string()),
        resolve_timeout_ms: overrides
            .timeout_ms
            .or_else(|| get("SHIYI_TIMEOUT_MS").and_then(|v| v.parse().ok()))
            .or(file.resolve_timeout_ms),
        state_dir: base_dir.join("state"),
    }
}
