use std::{
    env,
    io::{self, Read},
    path::Path,
};

use serde::Deserialize;
use serde_json::{Value, json};
use shiyi_proto::{ContextAction, EventKind, ResolveContext, ResolveEvent, Scope};

use crate::{
    backend::Backend,
    config::{ClientConfigOverrides, load_client_config},
};

const SESSION_START_GUIDE: &str = include_str!("../assets/session_start.md");

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct HookInput {
    #[serde(alias = "session_id")]
    conversation_id: String,
    #[serde(alias = "workspace_roots")]
    workspace_paths: Vec<String>,
    #[serde(alias = "prompt")]
    last_user_input: String,
    #[serde(alias = "hook_event_name")]
    hook_event_name: String,
    cwd: String,
    invocation_num: u64,
    tool_call: Option<ToolCallPayload>,
    #[serde(alias = "tool_name")]
    codex_tool_name: String,
    #[serde(alias = "tool_input")]
    codex_tool_input: Value,
    #[serde(alias = "tool_response")]
    codex_tool_response: Value,
    error: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct ToolCallPayload {
    name: String,
    args: Value,
}

pub async fn run_hook(
    host_name: &str,
    event_arg: Option<String>,
    overrides: &ClientConfigOverrides,
) {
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

    let codex = host_name.eq_ignore_ascii_case("codex");
    let event_name = event_arg
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or(input.hook_event_name.as_str());
    let cfg = load_client_config(overrides);
    let output = match Backend::open(&cfg, cfg.state_dir.clone(), false) {
        Ok(backend) => dispatch_event(&backend, &cfg.namespace, codex, event_name, &input).await,
        Err(e) => {
            eprintln!("shiyi hook: {e}");
            json!({})
        }
    };
    println!("{output}");
}

fn effective_tool_call(input: &HookInput) -> Option<(&str, &Value)> {
    input
        .tool_call
        .as_ref()
        .map(|tc| (tc.name.as_str(), &tc.args))
        .or_else(|| {
            (!input.codex_tool_name.is_empty())
                .then_some((input.codex_tool_name.as_str(), &input.codex_tool_input))
        })
}

fn build_context(namespace: &str, codex: bool, input: &HookInput) -> ResolveContext {
    let mut active_paths = input.workspace_paths.clone();
    if active_paths.is_empty() && !input.cwd.is_empty() {
        active_paths.push(input.cwd.clone());
    }
    if let Some((_, args)) = effective_tool_call(input) {
        for key in ["Path", "path", "TargetFile", "file_path"] {
            if let Some(p) = args.get(key).and_then(Value::as_str) {
                active_paths.push(p.into());
            }
        }
    }
    let workspace = input
        .workspace_paths
        .first()
        .filter(|p| !p.is_empty())
        .map(String::as_str)
        .or_else(|| (!input.cwd.is_empty()).then_some(input.cwd.as_str()));
    let project = workspace
        .and_then(|p| Path::new(p).file_name())
        .and_then(|n| n.to_str())
        .map(ToOwned::to_owned);
    ResolveContext {
        scope: Scope {
            namespace: namespace.into(),
            project,
            workspace: workspace.map(ToOwned::to_owned),
            agent: Some(if codex { "codex" } else { "antigravity" }.into()),
        },
        active_paths,
        environment: Some(env::consts::OS.into()),
        ..ResolveContext::default()
    }
}

fn tool_event_ctx(input: &HookInput) -> Option<(String, Option<String>, String)> {
    let (name, args) = effective_tool_call(input)?;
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
            .into()
    });
    let text = if !cmd.is_empty() {
        cmd.into()
    } else if args.is_null() {
        String::new()
    } else {
        args.to_string()
    };
    Some((name.into(), family, text))
}

fn extract_codex_tool_error(resp: &Value) -> Option<String> {
    match resp {
        Value::String(s) => {
            let l = s.to_ascii_lowercase();
            ((l.contains("exit code:") && !l.contains("exit code: 0"))
                || ["command failed", "traceback", "error:"]
                    .iter()
                    .any(|p| l.contains(p)))
            .then(|| s.chars().take(600).collect())
        }
        Value::Object(m) => {
            if m.get("isError").and_then(Value::as_bool) == Some(true)
                || m.get("ok").and_then(Value::as_bool) == Some(false)
                || m.get("exit_code")
                    .or_else(|| m.get("exitCode"))
                    .and_then(Value::as_i64)
                    .is_some_and(|c| c != 0)
            {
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
    out.trim().into()
}

fn inject_json(codex: bool, codex_event: &str, text: String) -> Value {
    if codex {
        json!({ "hookSpecificOutput": { "hookEventName": codex_event, "additionalContext": text } })
    } else {
        json!({ "injectSteps": [{ "systemMessage": { "systemMessage": text } }] })
    }
}

fn allow_json(codex: bool) -> Value {
    if codex {
        json!({})
    } else {
        json!({ "decision": "allow" })
    }
}

async fn dispatch_event(
    backend: &Backend,
    namespace: &str,
    codex: bool,
    event_name: &str,
    input: &HookInput,
) -> Value {
    let sid = if input.conversation_id.is_empty() {
        "default-session"
    } else {
        input.conversation_id.as_str()
    };
    let ctx = build_context(namespace, codex, input);
    match event_name {
        "SessionStart" => {
            let ev = ResolveEvent {
                kind: EventKind::Boot,
                ..ResolveEvent::default()
            };
            let guide = SESSION_START_GUIDE.trim();
            let packed = backend.resolve_and_pack(sid, &ctx, ev).await;
            let text = match packed.prompt_block {
                Some(b) => format!("{guide}\n\n{b}"),
                None if packed.stale_cache => format!(
                    "{guide}\n\n[Shiyi warning] Failed to load boot rules and offline cache is empty; call memory_search to inspect standing rules."
                ),
                None => guide.into(),
            };
            inject_json(codex, "SessionStart", text)
        }
        "PreInvocation" | "UserPromptSubmit" => {
            let mut blocks = backend.take_diagnostics(sid);
            let cleaned = clean_hook_query(&input.last_user_input);
            if (codex || input.invocation_num == 0) && !cleaned.is_empty() {
                let ev = ResolveEvent {
                    kind: EventKind::UserMessage,
                    text: Some(cleaned),
                    ..ResolveEvent::default()
                };
                if let Some(b) = backend.resolve_and_pack(sid, &ctx, ev).await.prompt_block {
                    blocks.insert(0, b);
                }
            }
            if blocks.is_empty() {
                json!({})
            } else {
                inject_json(codex, "UserPromptSubmit", blocks.join("\n\n"))
            }
        }
        "PreToolUse" => {
            let Some((tool, family, text)) = tool_event_ctx(input) else {
                return allow_json(codex);
            };
            let ev = ResolveEvent {
                kind: EventKind::ToolCall,
                text: Some(text),
                tool_name: Some(tool),
                command_family: family,
                ..ResolveEvent::default()
            };
            let packed = backend.resolve_and_pack(sid, &ctx, ev).await;
            if let Some(ContextAction::BlockTool { reason, .. }) = packed.actions.into_iter().next()
            {
                let msg = format!("Blocked by Shiyi mandatory rule: {reason}");
                return if codex {
                    json!({ "hookSpecificOutput": { "hookEventName": "PreToolUse", "permissionDecision": "deny", "permissionDecisionReason": msg } })
                } else {
                    json!({ "decision": "deny", "reason": msg })
                };
            }
            if let Some(block) = packed.prompt_block {
                if codex {
                    return json!({ "hookSpecificOutput": { "hookEventName": "PreToolUse", "permissionDecision": "allow", "additionalContext": block } });
                }
                backend.queue_diagnostic(sid, block);
            }
            allow_json(codex)
        }
        "PostToolUse" => {
            let err_text = if !input.error.trim().is_empty() {
                Some(input.error.clone())
            } else if codex {
                extract_codex_tool_error(&input.codex_tool_response)
            } else {
                None
            };
            let Some(err_text) = err_text else {
                return json!({});
            };
            let (tool_name, command_family) = tool_event_ctx(input)
                .map(|(n, f, _)| (Some(n), f))
                .unwrap_or((None, None));
            let snip: String = err_text.chars().take(400).collect();
            let ev = ResolveEvent {
                kind: EventKind::ToolResult,
                text: Some(snip.clone()),
                tool_name,
                command_family,
                error_code: Some(snip),
                ..ResolveEvent::default()
            };
            if let Some(b) = backend.resolve_and_pack(sid, &ctx, ev).await.prompt_block {
                if codex {
                    return inject_json(true, "PostToolUse", b);
                }
                backend.queue_diagnostic(sid, b);
            }
            json!({})
        }
        _ => json!({}),
    }
}
