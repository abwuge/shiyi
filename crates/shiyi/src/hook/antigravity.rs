use super::*;

const TEMPLATE: &str = include_str!("../../../../clients/antigravity/hooks.json");

pub(super) fn parse<'a>(event: Option<&'a str>, v: &'a Value) -> Option<Request<'a>> {
    let event = event.or_else(|| v["hookEventName"].as_str())?;
    let prompt = v["lastUserInput"]
        .as_str()
        .filter(|_| v["invocationNum"].as_u64().unwrap_or(0) == 0);
    let (kind, message) = match event {
        "SessionStart" => (Boot, None),
        "PreInvocation" => (UserMessage, prompt),
        "PreToolUse" => (ToolCall, None),
        "PostToolUse" => (ToolResult, v["error"].as_str()),
        _ => return None,
    };
    Some(Request {
        agent: "antigravity",
        event,
        kind,
        message: message.map(String::from),
        sid: pick_str(v, &["conversationId"]).unwrap_or("default-session"),
        roots: &v["workspacePaths"],
        tool: pick_str(&v["toolCall"], &["name"]),
        args: &v["toolCall"]["args"],
        render,
    })
}

fn render(backend: &Backend, req: &Request, result: Delivery) -> Value {
    let sid = req.sid;
    let mut blocks = match (req.kind, result) {
        (_, Err(reason)) => return json!({"decision":"deny","reason":reason}),
        (ToolCall | ToolResult, Ok(text)) => {
            if text.is_some() {
                backend.diagnostics(sid, text);
            }
            return match req.kind {
                ToolCall => json!({"decision":"allow"}),
                _ => json!({}),
            };
        }
        (_, Ok(text)) => Vec::from_iter(text),
    };
    if req.kind == UserMessage {
        blocks.extend(backend.diagnostics(sid, None));
    }
    match blocks.is_empty() {
        true => json!({}),
        false => json!({"injectSteps":[{"systemMessage":{"systemMessage":blocks.join("\n\n")}}]}),
    }
}

pub(super) fn check() -> io::Result<Vec<String>> {
    let home = env::home_dir().ok_or_else(|| io::Error::other("missing home directory"))?;
    let path = home.join(".gemini/config/plugins/shiyi/hooks.json");
    let file: Value = serde_json::from_slice(&std::fs::read(path)?)?;
    let mut pending = vec![];
    for (event, commands) in expected(TEMPLATE, "shiyi-memory")? {
        let group = &file["shiyi-memory"][&event][0];
        let hook = group.pointer("/hooks/0").unwrap_or(group);
        if hook["type"] != "command" || !commands.iter().any(|c| hook["command"] == *c) {
            pending.push(event);
        }
    }
    Ok(pending)
}
