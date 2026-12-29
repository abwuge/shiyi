use super::*;
use std::{process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::Command,
    time::timeout,
};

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

const INIT: &[u8] = br#"{"id":1,"method":"initialize","params":{"clientInfo":{"name":"shiyi","version":"1"},"capabilities":{"experimentalApi":true}}}
{"method":"initialized","params":{}}
"#;
const LIST: &[u8] = br#"{"id":2,"method":"hooks/list","params":{"cwds":[]}}
"#;

pub(super) async fn check(trust: bool) -> io::Result<Vec<String>> {
    timeout(Duration::from_secs(10), inspect(trust)).await?
}

async fn inspect(mut trust: bool) -> io::Result<Vec<String>> {
    let codex = which::which("codex").map_err(io::Error::other)?;
    let mut child = Command::new(codex)
        .arg("app-server")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(INIT).await?;
    stdin.write_all(LIST).await?;
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    while let Some(line) = lines.next_line().await? {
        let reply: Value = serde_json::from_str(&line)?;
        if reply["id"] == 3 {
            if reply["result"]["status"] != "ok" {
                return Err(io::Error::other("Codex rejected the trust update"));
            }
            stdin.write_all(LIST).await?;
            continue;
        }
        if reply["id"] != 2 {
            continue;
        }
        let hooks = reply["result"]["data"][0]["hooks"]
            .as_array()
            .ok_or_else(|| io::Error::other("invalid hooks/list response"))?;
        let mut state = serde_json::Map::new();
        let mut pending = Vec::new();
        for (event, commands) in expected(TEMPLATE, "hooks")? {
            let matching = hooks.iter().filter(|h| {
                h["enabled"] == true
                    && h["eventName"]
                        .as_str()
                        .is_some_and(|s| s.eq_ignore_ascii_case(&event))
                    && commands.iter().any(|c| h["command"] == *c)
            });
            let ready =
                |h: &Value| matches!(h["trustStatus"].as_str(), Some("trusted" | "managed"));
            if matching.clone().any(ready) {
                continue;
            }
            for h in matching {
                if trust
                    && h["source"] == "user"
                    && h["isManaged"] == false
                    && let (Some(key), Some(hash)) = (h["key"].as_str(), h["currentHash"].as_str())
                {
                    state.insert(key.into(), json!({"trusted_hash":hash}));
                }
            }
            pending.push(event);
        }
        if state.is_empty() {
            drop(stdin);
            let _ = timeout(Duration::from_secs(1), child.wait()).await;
            return Ok(pending);
        }
        let request = json!({"id":3,"method":"config/value/write","params":{
            "keyPath":"hooks.state","mergeStrategy":"upsert","value":state}});
        stdin.write_all(format!("{request}\n").as_bytes()).await?;
        trust = false;
    }
    Err(io::Error::other("Codex closed the connection"))
}
