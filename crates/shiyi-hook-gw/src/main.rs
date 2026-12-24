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

const SESSION_START_GUIDE: &str = include_str!("../assets/session_start.md");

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
    let (mut host, mut event_arg) = (HostKind::Antigravity, String::new());
    let mut iter = env::args().skip(1);
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--host" if iter.next().is_some_and(|v| v.eq_ignore_ascii_case("codex")) => {
                host = HostKind::Codex;
            }
            "--host" => {}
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
    let Ok(input) = io::stdin()
        .read_to_string(&mut raw)
        .ok()
        .filter(|_| !raw.trim().is_empty())
        .map(|_| serde_json::from_str::<HookInput>(&raw))
        .unwrap_or_else(|| Err(serde::de::Error::custom("empty")))
    else {
        println!("{{}}");
        return;
    };

    let (host, event_arg) = parse_cli_args();
    let event_name = if event_arg.is_empty() {
        input.hook_event_name.as_str()
    } else {
        event_arg.as_str()
    };
    let output = match build_client(&input) {
        Some((client, ns)) => dispatch_event(&client, &ns, host, event_name, &input).await,
        None => json!({}),
    };
    println!("{output}");
}

fn home_dir() -> Option<PathBuf> {
    env_non_empty("HOME")
        .or_else(|| env_non_empty("USERPROFILE"))
        .map(PathBuf::from)
}

fn env_non_empty(key: &str) -> Option<String> {
    env::var(key).ok().filter(|v| !v.trim().is_empty())
}

fn default_state_dir(input: &HookInput) -> PathBuf {
    if !input.artifact_directory_path.is_empty() {
        return PathBuf::from(&input.artifact_directory_path).join("scratch/shiyi");
    }
    home_dir()
        .map(|h| h.join(".config/shiyi/state"))
        .unwrap_or_else(|| env::temp_dir().join("shiyi-state"))
}

fn load_config_file() -> HookConfigFile {
    env::var("SHIYI_CONFIG")
        .ok()
        .map(PathBuf::from)
        .or_else(|| home_dir().map(|h| h.join(".config/shiyi/client.json")))
        .and_then(|p| std::fs::read(p).ok())
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn build_client(input: &HookInput) -> Option<(ShiyiClient, String)> {
    let cfg = load_config_file();
    let ns = env_non_empty("SHIYI_NAMESPACE")
        .or(cfg.namespace)
        .unwrap_or_else(|| DEFAULT_NAMESPACE.into());
    let state_dir = default_state_dir(input);
    let (env_url, env_db) = (env_non_empty("SHIYI_URL"), env_non_empty("SHIYI_DB"));
    let url = env_url.or_else(|| env_db.is_none().then_some(cfg.url).flatten());
    if let Some(base) = url.filter(|u| !u.trim().is_empty()) {
        let mut r = RemoteConfig::new(base, env_non_empty("SHIYI_TOKEN").or(cfg.token), state_dir);
        if let Some(ms) = env_non_empty("SHIYI_TIMEOUT_MS")
            .and_then(|v| v.parse().ok())
            .or(cfg.resolve_timeout_ms)
        {
            r.resolve_timeout_ms = ms;
        }
        return ShiyiClient::remote(r).ok().map(|c| (c, ns));
    }
    let db = env_db
        .or(cfg.db_path)
        .map(PathBuf::from)
        .or_else(|| home_dir().map(|h| h.join(".config/shiyi/shiyi.db")))?;
    Some((
        ShiyiClient::local(Arc::new(MemoryEngine::open(db).ok()?), state_dir),
        ns,
    ))
}

fn primary_workspace(input: &HookInput) -> Option<&str> {
    input
        .workspace_paths
        .first()
        .filter(|p| !p.is_empty())
        .map(String::as_str)
        .or_else(|| (!input.cwd.is_empty()).then_some(input.cwd.as_str()))
}

fn effective_tool_call(input: &HookInput) -> Option<(&str, &Value)> {
    if let Some(tc) = &input.tool_call {
        return Some((tc.name.as_str(), &tc.args));
    }
    (!input.codex_tool_name.is_empty())
        .then_some((input.codex_tool_name.as_str(), &input.codex_tool_input))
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
    let workspace = primary_workspace(input);
    let project = workspace
        .and_then(|p| Path::new(p).file_name())
        .and_then(|n| n.to_str())
        .map(ToOwned::to_owned);
    let agent = match host {
        HostKind::Antigravity => "antigravity",
        HostKind::Codex => "codex",
    };
    ResolveContext {
        scope: Scope {
            namespace: namespace.to_string(),
            project,
            workspace: workspace.map(ToOwned::to_owned),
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
    let family = cmd.split_whitespace().next().map(|s| {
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
        Value::String(s) => {
            let l = s.to_ascii_lowercase();
            let hit = (l.contains("exit code:") && !l.contains("exit code: 0"))
                || l.contains("command failed")
                || l.contains("traceback")
                || l.contains("error:");
            hit.then(|| s.chars().take(600).collect())
        }
        Value::Object(m) => {
            let failed = m.get("isError").and_then(Value::as_bool) == Some(true)
                || m.get("ok").and_then(Value::as_bool) == Some(false)
                || m.get("exit_code")
                    .or_else(|| m.get("exitCode"))
                    .and_then(Value::as_i64)
                    .is_some_and(|c| c != 0);
            if failed {
                return Some(resp.to_string().chars().take(600).collect());
            }
            m.get("error")
                .and_then(Value::as_str)
                .filter(|e| !e.trim().is_empty())
                .map(|e| e.chars().take(600).collect())
        }
        _ => None,
    }
}

fn clean_hook_query(raw: &str) -> String {
    let (mut out, mut rest) = (String::with_capacity(raw.len()), raw);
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

fn inject_json(host: HostKind, codex_event: &str, text: String) -> Value {
    if host == HostKind::Codex {
        json!({ "hookSpecificOutput": { "hookEventName": codex_event, "additionalContext": text } })
    } else {
        json!({ "injectSteps": [{ "systemMessage": { "systemMessage": text } }] })
    }
}

fn allow_json(host: HostKind) -> Value {
    if host == HostKind::Codex {
        json!({})
    } else {
        json!({ "decision": "allow" })
    }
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
                kind: EventKind::Boot,
                ..ResolveEvent::default()
            };
            let guide = SESSION_START_GUIDE.trim();
            let text = client
                .resolve_and_pack(session_id, 0, &ctx, ev)
                .await
                .prompt_block
                .map_or_else(|| guide.to_string(), |b| format!("{guide}\n\n{b}"));
            inject_json(host, "SessionStart", text)
        }
        "PreInvocation" | "UserPromptSubmit" => {
            let mut blocks = client.take_diagnostics(session_id);
            let cleaned = clean_hook_query(&input.last_user_input);
            if (host == HostKind::Codex || input.invocation_num == 0) && !cleaned.is_empty() {
                let ev = ResolveEvent {
                    kind: EventKind::UserMessage,
                    text: Some(cleaned),
                    ..ResolveEvent::default()
                };
                if let Some(block) = client
                    .resolve_and_pack(session_id, 0, &ctx, ev)
                    .await
                    .prompt_block
                {
                    blocks.insert(0, block);
                }
            }
            if blocks.is_empty() {
                json!({})
            } else {
                inject_json(host, "UserPromptSubmit", blocks.join("\n\n"))
            }
        }
        "PreToolUse" => {
            let Some((tool_name, args)) = effective_tool_call(input) else {
                return allow_json(host);
            };
            let (family, text) = extract_tool_text(args);
            let ev = ResolveEvent {
                kind: EventKind::ToolCall,
                text: Some(text),
                tool_name: Some(tool_name.to_string()),
                command_family: family,
                ..ResolveEvent::default()
            };
            let packed = client.resolve_and_pack(session_id, 0, &ctx, ev).await;
            if let Some(reason) = packed.actions.into_iter().find_map(|a| match a {
                ContextAction::BlockTool { reason, .. } => Some(reason),
                _ => None,
            }) {
                let msg = format!("Blocked by Shiyi mandatory rule: {reason}");
                return if host == HostKind::Codex {
                    json!({ "hookSpecificOutput": { "hookEventName": "PreToolUse", "permissionDecision": "deny", "permissionDecisionReason": msg } })
                } else {
                    json!({ "decision": "deny", "reason": msg })
                };
            }
            if let Some(block) = packed.prompt_block {
                if host == HostKind::Codex {
                    return json!({ "hookSpecificOutput": { "hookEventName": "PreToolUse", "permissionDecision": "allow", "additionalContext": block } });
                }
                client.queue_diagnostic(session_id, block);
            }
            allow_json(host)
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
            let (tool_name, family) = effective_tool_call(input)
                .map(|(n, a)| (Some(n.to_string()), extract_tool_text(a).0))
                .unwrap_or((None, None));
            let err_snippet: String = err_text.chars().take(400).collect();
            let ev = ResolveEvent {
                kind: EventKind::ToolResult,
                text: Some(err_snippet.clone()),
                tool_name,
                command_family: family,
                error_code: Some(err_snippet),
                ..ResolveEvent::default()
            };
            if let Some(block) = client
                .resolve_and_pack(session_id, 0, &ctx, ev)
                .await
                .prompt_block
            {
                if host == HostKind::Codex {
                    return inject_json(host, "PostToolUse", block);
                }
                client.queue_diagnostic(session_id, block);
            }
            json!({})
        }
        "Stop" => {
            let flush = match host {
                HostKind::Codex => !input.stop_hook_active,
                HostKind::Antigravity => {
                    !input.continuation_active && input.termination_reason == "NO_TOOL_CALL"
                }
            };
            if flush {
                let _ = client.flush_outbox().await;
            }
            json!({})
        }
        _ => json!({}),
    }
}
