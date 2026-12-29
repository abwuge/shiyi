use std::{env, io, path::Path};

use serde_json::{Value, json};
use shiyi_proto::{ContextAction, EventKind, ResolveContext, ResolveEvent, Scope, VERSION};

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
    let Ok(input) = serde_json::from_reader::<_, Value>(io::stdin().lock()) else {
        println!("{{}}");
        return;
    };
    let codex = host.eq_ignore_ascii_case("codex");
    let event = event_arg
        .as_deref()
        .filter(|s| !s.is_empty())
        .or_else(|| pick_str(&input, &["hookEventName", "hook_event_name"]))
        .unwrap_or_default();
    let cfg = load_client_config(overrides);
    let out = match Backend::open(&cfg, false) {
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
    let roots = input["workspacePaths"]
        .as_array()
        .or_else(|| input["workspace_roots"].as_array());
    let mut paths: Vec<_> = roots
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    if paths.is_empty() {
        paths.extend(pick_str(input, &["cwd"]));
    }
    let ws = paths.iter().find(|p| !p.is_empty()).copied();
    if let Some((_, args)) = tc {
        paths.extend(pick_str(args, &["Path", "path", "TargetFile", "file_path"]));
    }

    ResolveContext {
        scope: Scope {
            namespace: namespace.into(),
            project: ws.and_then(basename),
            workspace: ws.map(String::from),
            agent: Some(if codex { "codex" } else { "antigravity" }.into()),
        },
        active_paths: paths.into_iter().map(String::from).collect(),
        environment: Some(env::consts::OS.into()),
        ..Default::default()
    }
}

fn basename(path: &str) -> Option<String> {
    Path::new(path).file_name()?.to_str().map(String::from)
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
            let nz = resp["exit_code"]
                .as_i64()
                .or(resp["exitCode"].as_i64())
                .is_some_and(|c| c != 0);
            if resp["isError"] == true || resp["ok"] == false || nz {
                Some(resp.to_string())
            } else {
                pick_str(resp, &["error"])
                    .filter(|e| !e.trim().is_empty())
                    .map(String::from)
            }
        }
        _ => None,
    }
}

fn clean_hook_query(mut rest: &str) -> String {
    let mut out = String::with_capacity(rest.len());
    while let Some(s) = rest.find("@[")
        && let Some(e) = rest[s + 2..].find(']')
    {
        out.push_str(&rest[..s]);
        rest = &rest[s + 2 + e + 1..];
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

fn make_event(kind: EventKind, text: Option<String>) -> ResolveEvent {
    ResolveEvent {
        kind,
        text,
        ..Default::default()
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
    let resolve = |event| backend.resolve_and_pack(sid, &ctx, event);
    match event_name {
        "SessionStart" => {
            let guide = SESSION_START_GUIDE.trim();
            let packed = resolve(make_event(EventKind::Boot, None)).await;
            let mut text = match packed.prompt_block {
                Some(b) => format!("{guide}\n\n{b}"),
                None if packed.stale_cache => format!(
                    "{guide}\n\n[Shiyi warning] Failed to load boot rules and offline cache is empty; call memory_search to inspect standing rules."
                ),
                None => guide.into(),
            };
            if let Some(srv) = packed
                .server_version
                .as_deref()
                .filter(|v| !v.is_empty() && *v != VERSION)
            {
                text.push_str(&format!("\n\n[Shiyi warning] Client version ({VERSION}) differs from server version ({srv}); upgrade client or server to match."));
            }
            inject_json(codex, "SessionStart", text)
        }
        "PreInvocation" | "UserPromptSubmit" => {
            let mut blocks = backend.diagnostics(sid, None);
            let q = clean_hook_query(pick_str(input, &["lastUserInput", "prompt"]).unwrap_or(""));
            if (codex || input["invocationNum"].as_u64().unwrap_or(0) == 0)
                && !q.is_empty()
                && let Some(b) = resolve(make_event(EventKind::UserMessage, Some(q)))
                    .await
                    .prompt_block
            {
                blocks.insert(0, b);
            }
            if blocks.is_empty() {
                json!({})
            } else {
                inject_json(codex, "UserPromptSubmit", blocks.join("\n\n"))
            }
        }
        "PreToolUse" | "PostToolUse" => {
            let pre = event_name == "PreToolUse";
            let mut output = if pre && !codex {
                json!({"decision":"allow"})
            } else {
                json!({})
            };
            let args = tc.map_or(&Value::Null, |(_, args)| args);
            let cmd = pick_str(args, &["CommandLine", "command", "cmd"]);
            let mut ev = if pre {
                if tc.is_none() {
                    return output;
                }
                let text = cmd
                    .map(String::from)
                    .or_else(|| (!args.is_null()).then(|| args.to_string()));
                make_event(EventKind::ToolCall, text)
            } else {
                let err = match pick_str(input, &["error"]) {
                    Some(s) if !s.trim().is_empty() => Some(s.to_owned()),
                    _ if codex => extract_codex_tool_error(&input["tool_response"]),
                    _ => None,
                };
                let Some(err) = err else { return output };
                let snip: String = err.chars().take(400).collect();
                let mut ev = make_event(EventKind::ToolResult, Some(snip.clone()));
                ev.error_code = Some(snip);
                ev
            };
            ev.tool_name = tc.map(|(name, _)| name.into());
            ev.command_family = cmd
                .and_then(|s| s.split_whitespace().next())
                .map(|s| basename(s).unwrap_or_else(|| s.into()));
            let packed = resolve(ev).await;
            if pre && let Some(ContextAction::BlockTool { reason, .. }) = packed.actions.first() {
                let msg = format!("Blocked by Shiyi mandatory rule: {reason}");
                return if codex {
                    json!({ "hookSpecificOutput": { "hookEventName": event_name, "permissionDecision": "deny", "permissionDecisionReason": msg } })
                } else {
                    json!({ "decision": "deny", "reason": msg })
                };
            }
            if let Some(b) = packed.prompt_block {
                if codex {
                    output = inject_json(true, event_name, b);
                    if pre {
                        output["hookSpecificOutput"]["permissionDecision"] = json!("allow");
                    }
                } else {
                    backend.diagnostics(sid, Some(b));
                }
            }
            output
        }
        _ => json!({}),
    }
}
