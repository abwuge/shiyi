use super::*;
use heck::ToSnakeCase;
use sha2::{Digest, Sha256};
use std::{fs, io::Write, path::PathBuf};
use toml_edit::{DocumentMut, Item, table, value};

const TEMPLATE: &str = include_str!("../../../../clients/codex/hooks.json");

pub(super) fn parse<'a>(event: Option<&'a str>, v: &'a Value) -> Option<Request<'a>> {
    let event = event.or_else(|| v["hook_event_name"].as_str())?;
    let (kind, message) = match event {
        "SessionStart" => (Boot, None),
        "UserPromptSubmit" => (UserMessage, v["prompt"].as_str().map(String::from)),
        "PreToolUse" => (ToolCall, None),
        "PostToolUse" => (ToolResult, tool_error(v)),
        _ => return None,
    };
    Some(Request {
        agent: "codex",
        event,
        kind,
        message,
        sid: pick_str(v, &["session_id"]).unwrap_or("default-session"),
        roots: &v["workspace_roots"],
        tool: pick_str(v, &["tool_name"]),
        args: &v["tool_input"],
        render,
    })
}

fn render(_: &mut Backend, req: &Request, result: Delivery) -> Value {
    let name = req.event;
    let output = match result {
        Ok(None) => return json!({}),
        Err(reason) => {
            json!({"hookEventName":name,"permissionDecision":"deny","permissionDecisionReason":reason})
        }
        Ok(Some(text)) if name == "PreToolUse" => {
            json!({"hookEventName":name,"permissionDecision":"allow","additionalContext":text})
        }
        Ok(Some(text)) => json!({"hookEventName":name,"additionalContext":text}),
    };
    json!({"hookSpecificOutput":output})
}

fn tool_error(v: &Value) -> Option<String> {
    if let Some(err) = pick_str(v, &["error"]).filter(|s| !s.trim().is_empty()) {
        return Some(err.into());
    }
    let resp = &v["tool_response"];
    if let Some(text) = resp.as_str() {
        let lower = text.to_ascii_lowercase();
        let failed = lower.contains("exit code:") && !lower.contains("exit code: 0");
        let errors = ["command failed", "traceback", "error:"];
        return (failed || errors.iter().any(|e| lower.contains(e))).then(|| text.into());
    }
    let code = resp["exit_code"].as_i64().or(resp["exitCode"].as_i64());
    if resp["isError"] == true || resp["ok"] == false || code.unwrap_or(0) != 0 {
        return Some(resp.to_string());
    }
    pick_str(resp, &["error"]).map(String::from)
}

fn read(path: &Path) -> io::Result<String> {
    match fs::read_to_string(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(String::new()),
        result => result,
    }
}

pub(super) fn check(trust: bool) -> io::Result<Vec<String>> {
    let home = env::var_os("CODEX_HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(|| env::home_dir().map(|h| h.join(".codex")))
        .ok_or_else(|| io::Error::other("missing Codex home"))?;
    let path = home.join("hooks.json");
    let config = home.join("config.toml");
    let original = read(&config)?;
    let mut doc = original.parse::<DocumentMut>().map_err(io::Error::other)?;
    let hooks: Value = match crate::read_json(&path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Value::Null,
        result => result?,
    };
    let invalid = || io::Error::other("invalid hooks.state in config.toml");
    let mut pending = vec![];
    let mut changed = false;
    for (event, commands) in expected(TEMPLATE, "hooks")? {
        let label = event.to_snake_case();
        let mut ready = false;
        let groups = hooks["hooks"][&event].as_array().into_iter().flatten();
        for (i, group) in groups.enumerate() {
            for (j, hook) in group["hooks"].as_array().into_iter().flatten().enumerate() {
                if group.get("matcher").is_some() || !commands.contains(hook) {
                    continue;
                }
                let key = format!("{}:{label}:{i}:{j}", path.display());
                let mut state = doc.as_item_mut();
                for k in ["hooks", "state", &key] {
                    let parent = state.as_table_mut().ok_or_else(invalid)?;
                    state = parent.entry(k).or_insert_with(table);
                }
                let state = state.as_table_like_mut().ok_or_else(invalid)?;
                let enabled = state.get("enabled");
                if enabled.is_some_and(|v| v.as_bool() != Some(true)) {
                    continue;
                }
                // Codex hashes one normalized handler with an explicit async default.
                let mut identity = json!({"event_name":label, "hooks":[hook]});
                identity["hooks"][0]["async"] = json!(false);
                identity.sort_all_objects();
                let hash = format!("sha256:{:x}", Sha256::digest(identity.to_string()));
                let trusted = state.get("trusted_hash").and_then(Item::as_str) == Some(&hash);
                if trust && !trusted {
                    state.insert("trusted_hash", value(hash));
                    changed = true;
                }
                ready |= trusted || trust;
            }
        }
        if !ready {
            pending.push(event);
        }
    }
    if changed {
        if config.is_symlink() {
            return Err(io::Error::other(
                "Approve hooks in Codex for symlinked config.toml",
            ));
        }
        let mut file = tempfile::NamedTempFile::new_in(&home)?;
        write!(file, "{doc}")?;
        if read(&config)? != original {
            return Err(io::Error::other("config.toml changed. Retry hooks trust"));
        }
        file.persist(config)?;
    }
    Ok(pending)
}
