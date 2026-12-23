use std::{
    env,
    io::{self, Read},
    path::{Path, PathBuf},
    sync::Arc,
};

use serde::Deserialize;
use serde_json::{Value, json};
use shiyi_client::{RemoteConfig, ShiyiClient};
use shiyi_core::{
    ContextAction, DEFAULT_NAMESPACE, EventKind, MemoryEngine, ResolveContext, ResolveEvent, Scope,
};

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HookInput {
    #[serde(default)]
    conversation_id: String,
    #[serde(default)]
    workspace_paths: Vec<String>,
    #[serde(default)]
    artifact_directory_path: String,
    #[serde(default)]
    last_user_input: String,
    #[serde(default)]
    hook_event_name: String,
    #[serde(default)]
    cwd: String,
    #[serde(default)]
    invocation_num: u64,
    #[serde(default)]
    tool_call: Option<ToolCallPayload>,
    #[serde(default)]
    error: String,
    #[serde(default)]
    termination_reason: String,
    #[serde(default)]
    continuation_active: bool,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ToolCallPayload {
    #[serde(default)]
    name: String,
    #[serde(default)]
    args: Value,
}

#[derive(Debug, Default, Deserialize)]
struct HookConfigFile {
    url: Option<String>,
    token: Option<String>,
    db_path: Option<String>,
    namespace: Option<String>,
    resolve_timeout_ms: Option<u64>,
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    if env::var("SHIYI_EXTRACTION_FORK").as_deref() == Ok("1") {
        println!("{{}}");
        return;
    }

    let mut raw = String::new();
    if io::stdin().read_to_string(&mut raw).is_err() || raw.trim().is_empty() {
        println!("{{}}");
        return;
    }

    let input: HookInput = match serde_json::from_str(&raw) {
        Ok(v) => v,
        Err(_) => {
            println!("{{}}");
            return;
        }
    };

    let event_arg = env::args().nth(1).unwrap_or_default();
    let event_name = if !event_arg.is_empty() {
        event_arg
    } else {
        input.hook_event_name.clone()
    };

    let output = match build_client(&input) {
        Some((client, namespace)) => dispatch_event(&client, &namespace, &event_name, &input).await,
        None => json!({}),
    };
    println!("{output}");
}

fn default_state_dir(input: &HookInput) -> PathBuf {
    if !input.artifact_directory_path.is_empty() {
        return PathBuf::from(&input.artifact_directory_path)
            .join("scratch")
            .join("shiyi");
    }
    if let Ok(home) = env::var("HOME") {
        return PathBuf::from(home)
            .join(".config")
            .join("shiyi")
            .join("state");
    }
    env::temp_dir().join("shiyi-state")
}

fn load_config_file() -> HookConfigFile {
    let path = match env::var("SHIYI_CONFIG") {
        Ok(p) => Some(PathBuf::from(p)),
        Err(_) => env::var("HOME").ok().map(|h| {
            PathBuf::from(h)
                .join(".config")
                .join("shiyi")
                .join("client.json")
        }),
    };
    if let Some(p) = path
        && let Ok(bytes) = std::fs::read(&p)
        && let Ok(cfg) = serde_json::from_slice::<HookConfigFile>(&bytes)
    {
        return cfg;
    }
    HookConfigFile::default()
}

fn build_client(input: &HookInput) -> Option<(ShiyiClient, String)> {
    let file_cfg = load_config_file();
    let namespace = env::var("SHIYI_NAMESPACE")
        .ok()
        .or(file_cfg.namespace)
        .unwrap_or_else(|| DEFAULT_NAMESPACE.to_string());
    let state_dir = default_state_dir(input);

    let env_url = env::var("SHIYI_URL").ok().filter(|u| !u.trim().is_empty());
    let env_db = env::var("SHIYI_DB").ok().filter(|p| !p.trim().is_empty());
    let url = if env_url.is_some() {
        env_url
    } else if env_db.is_some() {
        None
    } else {
        file_cfg.url.filter(|u| !u.trim().is_empty())
    };
    if let Some(base_url) = url {
        let token = env::var("SHIYI_TOKEN").ok().or(file_cfg.token);
        let mut cfg = RemoteConfig::new(base_url, token, state_dir);
        if let Some(ms) = env::var("SHIYI_TIMEOUT_MS")
            .ok()
            .and_then(|v| v.parse().ok())
            .or(file_cfg.resolve_timeout_ms)
        {
            cfg.resolve_timeout_ms = ms;
        }
        return ShiyiClient::remote(cfg).ok().map(|c| (c, namespace));
    }

    let db_path = env_db.or(file_cfg.db_path).map(PathBuf::from).or_else(|| {
        env::var("HOME").ok().map(|h| {
            PathBuf::from(h)
                .join(".config")
                .join("shiyi")
                .join("shiyi.db")
        })
    })?;
    let engine = Arc::new(MemoryEngine::open(db_path).ok()?);
    Some((ShiyiClient::local(engine, state_dir), namespace))
}

fn infer_project(input: &HookInput) -> Option<String> {
    let raw_path = input
        .workspace_paths
        .first()
        .filter(|p| !p.is_empty())
        .map(String::as_str)
        .or_else(|| (!input.cwd.is_empty()).then_some(input.cwd.as_str()))?;
    Path::new(raw_path)
        .file_name()
        .and_then(|n| n.to_str())
        .map(ToOwned::to_owned)
}

fn build_context(namespace: &str, input: &HookInput) -> ResolveContext {
    let mut active_paths = input.workspace_paths.clone();
    if let Some(tc) = &input.tool_call {
        for key in ["Path", "path", "TargetFile", "file_path"] {
            if let Some(p) = tc.args.get(key).and_then(Value::as_str) {
                active_paths.push(p.to_string());
            }
        }
    }
    ResolveContext {
        scope: Scope {
            namespace: namespace.to_string(),
            project: infer_project(input),
            workspace: input.workspace_paths.first().cloned(),
            agent: Some("antigravity".to_string()),
            ..Scope::default()
        },
        active_paths,
        environment: Some(env::consts::OS.to_string()),
        ..ResolveContext::default()
    }
}

fn extract_tool_text(tc: &ToolCallPayload) -> (Option<String>, String) {
    let cmd = tc
        .args
        .get("CommandLine")
        .or_else(|| tc.args.get("command"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let family = cmd
        .split_whitespace()
        .next()
        .filter(|s| !s.is_empty())
        .map(|s| {
            Path::new(s)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(s)
                .to_string()
        });
    let text = if !cmd.is_empty() {
        cmd.to_string()
    } else {
        tc.args.to_string()
    };
    (family, text)
}

fn clean_hook_query(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(start) = rest.find("@[") {
        out.push_str(&rest[..start]);
        if let Some(end) = rest[start + 2..].find(']') {
            rest = &rest[start + 2 + end + 1..];
        } else {
            out.push_str("@[");
            rest = &rest[start + 2..];
        }
    }
    out.push_str(rest);
    out.trim().to_string()
}

fn system_inject_json(text: String) -> Value {
    json!({
        "injectSteps": [
            { "systemMessage": { "systemMessage": text } }
        ]
    })
}

async fn dispatch_event(
    client: &ShiyiClient,
    namespace: &str,
    event_name: &str,
    input: &HookInput,
) -> Value {
    let session_id = if input.conversation_id.is_empty() {
        "default-session"
    } else {
        input.conversation_id.as_str()
    };
    let ctx = build_context(namespace, input);

    match event_name {
        "SessionStart" => {
            let ev = ResolveEvent {
                event_id: None,
                kind: EventKind::Boot,
                text: None,
                tool_name: None,
                command_family: None,
                error_code: None,
                last_change_seq: None,
                query_embedding: None,
                embedding_model: None,
            };
            let packed = client.resolve_and_pack(session_id, 0, &ctx, ev).await;
            match packed.prompt_block {
                Some(block) => system_inject_json(block),
                None => json!({}),
            }
        }
        "PreInvocation" => {
            let mut blocks = client.take_diagnostics(session_id);
            let cleaned = clean_hook_query(&input.last_user_input);
            if input.invocation_num == 0 && !cleaned.is_empty() {
                let ev = ResolveEvent {
                    event_id: None,
                    kind: EventKind::UserMessage,
                    text: Some(cleaned),
                    tool_name: None,
                    command_family: None,
                    error_code: None,
                    last_change_seq: None,
                    query_embedding: None,
                    embedding_model: None,
                };
                let packed = client.resolve_and_pack(session_id, 0, &ctx, ev).await;
                if let Some(block) = packed.prompt_block {
                    blocks.insert(0, block);
                }
            }
            if blocks.is_empty() {
                json!({})
            } else {
                system_inject_json(blocks.join("\n\n"))
            }
        }
        "PreToolUse" => {
            let Some(tc) = &input.tool_call else {
                return json!({ "decision": "allow" });
            };
            let (family, text) = extract_tool_text(tc);
            let ev = ResolveEvent {
                event_id: None,
                kind: EventKind::ToolCall,
                text: Some(text),
                tool_name: Some(tc.name.clone()),
                command_family: family,
                error_code: None,
                last_change_seq: None,
                query_embedding: None,
                embedding_model: None,
            };
            let packed = client.resolve_and_pack(session_id, 0, &ctx, ev).await;
            for action in packed.actions {
                if let ContextAction::BlockTool { reason, .. } = action {
                    return json!({
                        "decision": "deny",
                        "reason": format!("Blocked by Shiyi mandatory rule: {reason}")
                    });
                }
            }
            if let Some(block) = packed.prompt_block {
                client.queue_diagnostic(session_id, block);
            }
            json!({ "decision": "allow" })
        }
        "PostToolUse" => {
            if input.error.trim().is_empty() {
                return json!({});
            }
            let (tool_name, family, args_text) = match &input.tool_call {
                Some(tc) => {
                    let (f, t) = extract_tool_text(tc);
                    (Some(tc.name.clone()), f, t)
                }
                None => (None, None, String::new()),
            };
            let ev = ResolveEvent {
                event_id: None,
                kind: EventKind::ToolResult,
                text: Some(format!("{} {}", input.error, args_text)),
                tool_name,
                command_family: family,
                error_code: Some(input.error.clone()),
                last_change_seq: None,
                query_embedding: None,
                embedding_model: None,
            };
            let packed = client.resolve_and_pack(session_id, 0, &ctx, ev).await;
            if let Some(block) = packed.prompt_block {
                client.queue_diagnostic(session_id, block);
            }
            json!({})
        }
        "Stop" => {
            if !input.continuation_active && input.termination_reason == "NO_TOOL_CALL" {
                let _ = client.flush_outbox().await;
            }
            json!({})
        }
        _ => json!({}),
    }
}
