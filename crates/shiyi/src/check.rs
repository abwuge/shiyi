use std::{env, io, process::Stdio, time::Duration};

use serde_json::Value;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::Command,
    time::timeout,
};

const REQUESTS: &[u8] = br#"{"id":1,"method":"initialize","params":{"clientInfo":{"name":"shiyi","version":"1"},"capabilities":{"experimentalApi":true}}}
{"method":"initialized","params":{}}
{"id":2,"method":"hooks/list","params":{"cwds":[]}}
"#;

async fn pending_hooks() -> io::Result<Vec<String>> {
    let codex = which::which("codex").map_err(io::Error::other)?;
    let mut child = Command::new(codex)
        .arg("app-server")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    child.stdin.as_mut().unwrap().write_all(REQUESTS).await?;
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    while let Some(line) = lines.next_line().await? {
        let reply: Value = serde_json::from_str(&line)?;
        if reply["id"] != 2 {
            continue;
        }
        let hooks = reply["result"]["data"][0]["hooks"]
            .as_array()
            .ok_or_else(|| io::Error::other("invalid hooks/list response"))?;
        let exe = env::current_exe()?;
        let path = exe.to_string_lossy();
        let template: Value =
            serde_json::from_str(include_str!("../../../clients/codex/hooks.json"))?;
        let mut pending = Vec::new();
        for (event, groups) in template["hooks"].as_object().unwrap() {
            let command = groups[0]["hooks"][0]["command"].as_str().unwrap();
            let cmd = command.replacen("shiyi", &path, 1);
            let quoted = command.replacen("shiyi", &format!("\"{path}\""), 1);
            let ready = hooks.iter().any(|h| {
                h["eventName"]
                    .as_str()
                    .is_some_and(|s| s.eq_ignore_ascii_case(event))
                    && (h["command"] == cmd || h["command"] == quoted)
                    && h["enabled"] == true
                    && matches!(h["trustStatus"].as_str(), Some("trusted" | "managed"))
            });
            if !ready {
                pending.push(event.clone());
            }
        }
        let _ = timeout(Duration::from_secs(1), child.wait()).await;
        return Ok(pending);
    }
    Err(io::Error::other("Codex closed the connection"))
}

pub async fn run() {
    match timeout(Duration::from_secs(10), pending_hooks()).await {
        Ok(Ok(events)) if events.is_empty() => {
            println!("All Shiyi hooks are enabled and trusted in Codex.");
            return;
        }
        Ok(Ok(events)) => {
            println!(
                "Review these Shiyi hooks in Codex /hooks: {}",
                events.join(", ")
            );
            std::process::exit(1);
        }
        Ok(Err(e)) => println!("Could not verify Codex hooks: {e}"),
        Err(_) => println!("Codex hook check timed out."),
    }
    std::process::exit(2)
}
