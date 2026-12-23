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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HostKind {
    Antigravity,
    Codex,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HookInput {
    #[serde(default, alias = "session_id")]
    conversation_id: String,
    #[serde(default, alias = "workspace_roots")]
    workspace_paths: Vec<String>,
    #[serde(default)]
    artifact_directory_path: String,
    #[serde(default, alias = "prompt")]
    last_user_input: String,
    #[serde(default, alias = "hook_event_name")]
    hook_event_name: String,
    #[serde(default)]
    cwd: String,
    #[serde(default)]
    invocation_num: u64,
    #[serde(default)]
    tool_call: Option<ToolCallPayload>,
    #[serde(default, alias = "tool_name")]
    codex_tool_name: String,
    #[serde(default, alias = "tool_input")]
    codex_tool_input: Value,
    #[serde(default, alias = "tool_response")]
    codex_tool_response: Value,
    #[serde(default)]
    error: String,
    #[serde(default)]
    termination_reason: String,
    #[serde(default)]
    continuation_active: bool,
    #[serde(default, alias = "stop_hook_active")]
    stop_hook_active: bool,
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

fn parse_cli_args() -> (HostKind, String) {
    let mut host = HostKind::Antigravity;
    let mut event_arg = String::new();
    let mut iter = env::args().skip(1);
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--host" => {
                if let Some(v) = iter.next()
                    && v.eq_ignore_ascii_case("codex")
                {
                    host = HostKind::Codex;
                }
            }
            "--codex" => host = HostKind::Codex,
            _ if event_arg.is_empty() => event_arg = arg,
            _ => {}
        }
    }
    (host, event_arg)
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

    let (host, event_arg) = parse_cli_args();
    let event_name = if !event_arg.is_empty() {
        event_arg
    } else {
        input.hook_event_name.clone()
    };

    let output = match build_client(&input) {
        Some((client, namespace)) => {
            dispatch_event(&client, &namespace, host, &event_name, &input).await
        }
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

fn effective_tool_call(input: &HookInput) -> Option<(String, &Value)> {
    if let Some(tc) = &input.tool_call {
        return Some((tc.name.clone(), &tc.args));
    }
    if !input.codex_tool_name.is_empty() {
        return Some((input.codex_tool_name.clone(), &input.codex_tool_input));
    }
    None
}

fn build_context(namespace: &str, host: HostKind, input: &HookInput) -> ResolveContext {
    let mut active_paths = input.workspace_paths.clone();
    if active_paths.is_empty() && !input.cwd.is_empty() {
        active_paths.push(input.cwd.clone());
    }
    if let Some((_, args)) = effective_tool_call(input) {
        for key in ["Path", "path", "TargetFile", "file_path"] {
            if let Some(p) = args.get(key).and_then(Value::as_str) {
                active_paths.push(p.to_string());
            }
        }
    }
    let agent = match host {
        HostKind::Antigravity => "antigravity",
        HostKind::Codex => "codex",
    };
    ResolveContext {
        scope: Scope {
            namespace: namespace.to_string(),
            project: infer_project(input),
            workspace: input
                .workspace_paths
                .first()
                .cloned()
                .or_else(|| (!input.cwd.is_empty()).then(|| input.cwd.clone())),
            agent: Some(agent.to_string()),
            ..Scope::default()
        },
        active_paths,
        environment: Some(env::consts::OS.to_string()),
        ..ResolveContext::default()
    }
}

fn extract_tool_text(args: &Value) -> (Option<String>, String) {
    let cmd = args
        .get("CommandLine")
        .or_else(|| args.get("command"))
        .or_else(|| args.get("cmd"))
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
    } else if args.is_null() {
        String::new()
    } else {
        args.to_string()
    };
    (family, text)
}

fn extract_codex_tool_error(resp: &Value) -> Option<String> {
    match resp {
        Value::Null => None,
        Value::String(s) => {
            let lower = s.to_ascii_lowercase();
            let has_err = lower.contains("exit code:") && !lower.contains("exit code: 0")
                || lower.contains("command failed")
                || lower.contains("traceback")
                || lower.contains("error:");
            has_err.then(|| s.chars().take(600).collect())
        }
        Value::Object(map) => {
            if map.get("isError").and_then(Value::as_bool) == Some(true)
                || map.get("ok").and_then(Value::as_bool) == Some(false)
                || map
                    .get("exit_code")
                    .or_else(|| map.get("exitCode"))
                    .and_then(Value::as_i64)
                    .is_some_and(|c| c != 0)
            {
                return Some(resp.to_string().chars().take(600).collect());
            }
            if let Some(err) = map.get("error").and_then(Value::as_str)
                && !err.trim().is_empty()
            {
                return Some(err.chars().take(600).collect());
            }
            None
        }
        _ => None,
    }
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

fn codex_context_json(event_name: &str, text: String) -> Value {
    json!({
        "hookSpecificOutput": {
            "hookEventName": event_name,
            "additionalContext": text
        }
    })
}

async fn dispatch_event(
    client: &ShiyiClient,
    namespace: &str,
    host: HostKind,
    event_name: &str,
    input: &HookInput,
) -> Value {
    let session_id = if input.conversation_id.is_empty() {
        "default-session"
    } else {
        input.conversation_id.as_str()
    };
    let ctx = build_context(namespace, host, input);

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
                Some(block) if host == HostKind::Codex => codex_context_json("SessionStart", block),
                Some(block) => system_inject_json(block),
                None => json!({}),
            }
        }
        "PreInvocation" | "UserPromptSubmit" => {
            let mut blocks = client.take_diagnostics(session_id);
            let cleaned = clean_hook_query(&input.last_user_input);
            let should_resolve =
                (host == HostKind::Codex || input.invocation_num == 0) && !cleaned.is_empty();
            if should_resolve {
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
            } else if host == HostKind::Codex {
                codex_context_json("UserPromptSubmit", blocks.join("\n\n"))
            } else {
                system_inject_json(blocks.join("\n\n"))
            }
        }
        "PreToolUse" => {
            let Some((tool_name, args)) = effective_tool_call(input) else {
                return if host == HostKind::Codex {
                    json!({})
                } else {
                    json!({ "decision": "allow" })
                };
            };
            let (family, text) = extract_tool_text(args);
            let ev = ResolveEvent {
                event_id: None,
                kind: EventKind::ToolCall,
                text: Some(text),
                tool_name: Some(tool_name),
                command_family: family,
                error_code: None,
                last_change_seq: None,
                query_embedding: None,
                embedding_model: None,
            };
            let packed = client.resolve_and_pack(session_id, 0, &ctx, ev).await;
            for action in packed.actions {
                if let ContextAction::BlockTool { reason, .. } = action {
                    let msg = format!("Blocked by Shiyi mandatory rule: {reason}");
                    return if host == HostKind::Codex {
                        json!({
                            "hookSpecificOutput": {
                                "hookEventName": "PreToolUse",
                                "permissionDecision": "deny",
                                "permissionDecisionReason": msg
                            }
                        })
                    } else {
                        json!({ "decision": "deny", "reason": msg })
                    };
                }
            }
            if let Some(block) = packed.prompt_block {
                if host == HostKind::Codex {
                    return json!({
                        "hookSpecificOutput": {
                            "hookEventName": "PreToolUse",
                            "permissionDecision": "allow",
                            "additionalContext": block
                        }
                    });
                }
                client.queue_diagnostic(session_id, block);
            }
            if host == HostKind::Codex {
                json!({})
            } else {
                json!({ "decision": "allow" })
            }
        }
        "PostToolUse" => {
            let err_text = if !input.error.trim().is_empty() {
                Some(input.error.clone())
            } else if host == HostKind::Codex {
                extract_codex_tool_error(&input.codex_tool_response)
            } else {
                None
            };
            let Some(err_text) = err_text else {
                return json!({});
            };
            let (tool_name, family, args_text) = match effective_tool_call(input) {
                Some((name, args)) => {
                    let (f, t) = extract_tool_text(args);
                    (Some(name), f, t)
                }
                None => (None, None, String::new()),
            };
            let ev = ResolveEvent {
                event_id: None,
                kind: EventKind::ToolResult,
                text: Some(format!("{err_text} {args_text}")),
                tool_name,
                command_family: family,
                error_code: Some(err_text),
                last_change_seq: None,
                query_embedding: None,
                embedding_model: None,
            };
            let packed = client.resolve_and_pack(session_id, 0, &ctx, ev).await;
            if let Some(block) = packed.prompt_block {
                if host == HostKind::Codex {
                    return codex_context_json("PostToolUse", block);
                }
                client.queue_diagnostic(session_id, block);
            }
            json!({})
        }
        "Stop" => {
            let should_flush = match host {
                HostKind::Codex => !input.stop_hook_active,
                HostKind::Antigravity => {
                    !input.continuation_active && input.termination_reason == "NO_TOOL_CALL"
                }
            };
            if should_flush {
                let _ = client.flush_outbox().await;
            }
            json!({})
        }
        _ => json!({}),
    }
}
