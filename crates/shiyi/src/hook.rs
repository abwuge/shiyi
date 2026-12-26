use std::{env, io, path::Path};

use serde_json::{Value, json};
use shiyi_proto::{ContextAction, EventKind, ResolveContext, ResolveEvent, Scope};

use crate::{
    backend::Backend,
    config::{ClientConfigOverrides, load_client_config},
};

const SESSION_START_GUIDE: &str = include_str!("../assets/session_start.md");

fn pick_str<'a>(v: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .find_map(|k| v[*k].as_str().filter(|s| !s.is_empty()))
}

pub async fn run_hook(host: &str, event_arg: Option<String>, overrides: &ClientConfigOverrides) {
    let Some(input) = io::read_to_string(io::stdin())
        .ok()
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
    else {
        println!("{{}}");
        return;
    };
    let codex = host.eq_ignore_ascii_case("codex");
    let event = event_arg
        .as_deref()
        .filter(|s| !s.is_empty())
        .or_else(|| pick_str(&input, &["hookEventName", "hook_event_name"]))
        .unwrap_or("");
    let cfg = load_client_config(overrides);
    let out = match Backend::open(&cfg, cfg.state_dir.clone(), false) {
        #[allow(unused_mut)]
        Ok(mut backend) => {
            #[cfg(all(unix, not(feature = "local")))]
            if overrides.url.is_none() && overrides.token.is_none() {
                backend.spawn_relay = true;
            }
            dispatch_event(&backend, &cfg.namespace, codex, event, &input).await
        }
        Err(e) => {
            eprintln!("shiyi hook: {e}");
            json!({})
        }
    };
    println!("{out}");
}

fn tool_call(input: &Value) -> Option<(&str, &Value)> {
    pick_str(&input["toolCall"], &["name"])
        .map(|n| (n, &input["toolCall"]["args"]))
        .or_else(|| pick_str(input, &["tool_name"]).map(|n| (n, &input["tool_input"])))
}

fn build_context(
    namespace: &str,
    codex: bool,
    input: &Value,
    tc: Option<(&str, &Value)>,
) -> ResolveContext {
    let mut paths: Vec<String> = input["workspacePaths"]
        .as_array()
        .or_else(|| input["workspace_roots"].as_array())
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str().map(String::from))
        .collect();
    if paths.is_empty()
        && let Some(cwd) = pick_str(input, &["cwd"])
    {
        paths.push(cwd.into());
    }
    let ws = paths.iter().find(|p| !p.is_empty()).cloned();
    if let Some((_, args)) = tc {
        paths.extend(
            ["Path", "path", "TargetFile", "file_path"]
                .into_iter()
                .filter_map(|k| args[k].as_str().map(String::from)),
        );
    }
    ResolveContext {
        scope: Scope {
            namespace: namespace.into(),
            project: ws
                .as_deref()
                .and_then(|p| Path::new(p).file_name()?.to_str())
                .map(String::from),
            workspace: ws,
            agent: Some(if codex { "codex" } else { "antigravity" }.into()),
        },
        active_paths: paths,
        environment: Some(env::consts::OS.into()),
        ..ResolveContext::default()
    }
}

fn tool_event_ctx(tc: Option<(&str, &Value)>) -> Option<(String, Option<String>, String)> {
    let (name, args) = tc?;
    let cmd = pick_str(args, &["CommandLine", "command", "cmd"]).unwrap_or("");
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
            .then(|| s.clone())
        }
        Value::Object(_) => {
            let code = resp["exit_code"].as_i64().or(resp["exitCode"].as_i64());
            if resp["isError"] == true || resp["ok"] == false || code.is_some_and(|c| c != 0) {
                Some(resp.to_string())
            } else {
                resp["error"]
                    .as_str()
                    .filter(|e| !e.trim().is_empty())
                    .map(String::from)
            }
        }
        _ => None,
    }
}

fn clean_hook_query(mut rest: &str) -> String {
    let mut out = String::with_capacity(rest.len());
    while let Some(s) = rest.find("@[") {
        out.push_str(&rest[..s]);
        match rest[s + 2..].find(']') {
            Some(e) => rest = &rest[s + 2 + e + 1..],
            None => {
                out.push_str("@[");
                rest = &rest[s + 2..];
            }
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

async fn dispatch_event(
    backend: &Backend,
    namespace: &str,
    codex: bool,
    event_name: &str,
    input: &Value,
) -> Value {
    let sid = pick_str(input, &["conversationId", "session_id"]).unwrap_or("default-session");
    let tc = tool_call(input);
    let ctx = build_context(namespace, codex, input, tc);
    match event_name {
        "SessionStart" => {
            let guide = SESSION_START_GUIDE.trim();
            let ev = ResolveEvent {
                kind: EventKind::Boot,
                ..Default::default()
            };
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
            let mut blocks = backend.diagnostics(sid, None);
            let q = clean_hook_query(pick_str(input, &["lastUserInput", "prompt"]).unwrap_or(""));
            if (codex || input["invocationNum"].as_u64().unwrap_or(0) == 0) && !q.is_empty() {
                let ev = ResolveEvent {
                    kind: EventKind::UserMessage,
                    text: Some(q),
                    ..Default::default()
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
            let allow = if codex {
                json!({})
            } else {
                json!({ "decision": "allow" })
            };
            let Some((tool, family, text)) = tool_event_ctx(tc) else {
                return allow;
            };
            let ev = ResolveEvent {
                kind: EventKind::ToolCall,
                text: Some(text),
                tool_name: Some(tool),
                command_family: family,
                ..Default::default()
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
            if let Some(b) = packed.prompt_block {
                if codex {
                    return json!({ "hookSpecificOutput": { "hookEventName": "PreToolUse", "permissionDecision": "allow", "additionalContext": b } });
                }
                backend.diagnostics(sid, Some(b));
            }
            allow
        }
        "PostToolUse" => {
            let err = input["error"]
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .map(String::from)
                .or_else(|| {
                    codex
                        .then(|| extract_codex_tool_error(&input["tool_response"]))
                        .flatten()
                });
            let Some(err) = err else { return json!({}) };
            let (tool_name, command_family) = tool_event_ctx(tc)
                .map(|(n, f, _)| (Some(n), f))
                .unwrap_or((None, None));
            let snip: String = err.chars().take(400).collect();
            let ev = ResolveEvent {
                kind: EventKind::ToolResult,
                text: Some(snip.clone()),
                tool_name,
                command_family,
                error_code: Some(snip),
                ..Default::default()
            };
            if let Some(b) = backend.resolve_and_pack(sid, &ctx, ev).await.prompt_block {
                if codex {
                    return inject_json(true, "PostToolUse", b);
                }
                backend.diagnostics(sid, Some(b));
            }
            json!({})
        }
        _ => json!({}),
    }
}
