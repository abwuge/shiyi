mod antigravity;
mod codex;

use std::{env, io, path::Path};

use EventKind::*;
use serde_json::{Value, json};
use shiyi_proto::{ContextAction, EventKind, ResolveContext, ResolveEvent, Scope, VERSION};

use crate::backend::Backend;
use crate::config::{ClientConfigOverrides, load_client_config};

const SESSION_START_GUIDE: &str = include_str!("../assets/session_start.md");

fn pick_str<'a>(v: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .find_map(|k| v[*k].as_str().filter(|s| !s.is_empty()))
}

#[derive(Clone, Copy, clap::ValueEnum)]
pub enum Host {
    Antigravity,
    Codex,
}

pub async fn run_hook(host: Host, event: Option<String>, overrides: &ClientConfigOverrides) {
    let input = serde_json::from_reader(io::stdin().lock()).unwrap_or(Value::Null);
    let cfg = load_client_config(overrides);
    let event = event
        .as_deref()
        .filter(|s| input.is_object() && !s.is_empty());
    let request = match host {
        Host::Codex => codex::parse(event, &input),
        Host::Antigravity => antigravity::parse(event, &input),
    };
    let out = match (request, Backend::open(&cfg, false)) {
        (Some(req), Ok(mut backend)) => {
            #[cfg(all(unix, not(feature = "local")))]
            if overrides.url.is_none() && overrides.token.is_none() {
                backend.spawn_relay = true;
            }
            let result = req.resolve(&mut backend, cfg.namespace, &input).await;
            (req.render)(&mut backend, &req, result)
        }
        (_, Err(e)) => {
            eprintln!("shiyi hook: {e}");
            json!({})
        }
        _ => json!({}),
    };
    println!("{out}");
}

struct Request<'a> {
    agent: &'static str,
    kind: EventKind,
    event: &'a str,
    sid: &'a str,
    roots: &'a Value,
    tool: Option<&'a str>,
    args: &'a Value,
    message: Option<String>,
    render: fn(&mut Backend, &Request, Delivery) -> Value,
}

fn clean_hook_query(mut rest: &str) -> String {
    let mut text = String::new();
    while let Some((prefix, tag)) = rest.split_once("@[")
        && let Some((_, suffix)) = tag.split_once(']')
    {
        text.push_str(prefix);
        rest = suffix;
    }
    if text.is_empty() {
        return rest.trim().into();
    }
    text.push_str(rest);
    text.trim().into()
}

type Delivery = Result<Option<String>, String>;

impl Request<'_> {
    async fn resolve(&self, backend: &mut Backend, namespace: String, input: &Value) -> Delivery {
        let args = self.args;
        let roots = self.roots.as_array().into_iter().flatten();
        let mut paths: Vec<_> = roots.filter_map(Value::as_str).collect();
        if paths.is_empty() {
            paths.extend(pick_str(input, &["cwd"]));
        }
        let ws = paths.iter().find(|p| !p.is_empty()).copied();
        let basename = |s: &str| Path::new(s).file_name()?.to_str().map(String::from);
        paths.extend(pick_str(args, &["Path", "path", "TargetFile", "file_path"]));
        let ctx = ResolveContext {
            scope: Scope {
                namespace,
                project: ws.and_then(basename),
                workspace: ws.map(String::from),
                agent: Some(self.agent.into()),
            },
            active_paths: paths.into_iter().map(String::from).collect(),
            environment: Some(env::consts::OS.into()),
            ..Default::default()
        };
        let kind = self.kind;
        let cmd = pick_str(args, &["CommandLine", "command", "cmd"]);
        let message = self.message.as_deref().unwrap_or_default();
        let text = match kind {
            Boot => None,
            ToolCall if self.tool.is_none() => return Ok(None),
            ToolCall => cmd
                .map(String::from)
                .or_else(|| (!args.is_null()).then(|| args.to_string())),
            ToolResult if message.trim().is_empty() => return Ok(None),
            ToolResult => Some(message.chars().take(400).collect()),
            UserMessage => Some(clean_hook_query(message)),
        };
        if kind == UserMessage && text.as_deref() == Some("") {
            return Ok(None);
        }
        let command = cmd.and_then(|s| s.split_whitespace().next());
        let ev = ResolveEvent {
            kind,
            tool_name: self.tool.map(String::from),
            command_family: command.and_then(basename),
            error_code: text.as_ref().filter(|_| kind == ToolResult).cloned(),
            text,
            ..Default::default()
        };
        let packed = backend.resolve_and_pack(self.sid, &ctx, ev).await;
        if kind == ToolCall
            && let Some(ContextAction::BlockTool { reason, .. }) = packed.actions.first()
        {
            return Err(format!("Blocked by Shiyi mandatory rule: {reason}"));
        }
        if kind == Boot {
            let guide = SESSION_START_GUIDE.trim();
            let mut text = match packed.prompt_block {
                Some(b) => format!("{guide}\n\n{b}"),
                None if packed.stale_cache => format!(
                    "{guide}\n\n[Shiyi warning] Failed to load boot rules and offline cache is empty; call memory_search to inspect standing rules."
                ),
                None => guide.into(),
            };
            if let Some(srv) = packed.server_version
                && !srv.is_empty()
                && srv != VERSION
            {
                text.push_str(&format!("\n\n[Shiyi warning] Client version ({VERSION}) differs from server version ({srv}); upgrade client or server to match."));
            }
            return Ok(Some(text));
        }
        Ok(packed.prompt_block)
    }
}

pub async fn check(host: Host, trust: bool) {
    let result = match host {
        Host::Codex => codex::check(trust).await,
        Host::Antigravity => antigravity::check(),
    };
    match result {
        Ok(events) if events.is_empty() => println!("Shiyi hook check passed."),
        Ok(events) => {
            println!("Review Shiyi hooks: {}", events.join(", "));
            std::process::exit(1);
        }
        Err(e) => {
            println!("Could not verify Shiyi hooks: {e}");
            std::process::exit(2);
        }
    }
}

fn expected(template: &str, key: &str) -> io::Result<Vec<(String, [String; 2])>> {
    let exe = env::current_exe()?;
    let path = exe
        .to_str()
        .ok_or_else(|| io::Error::other("invalid hook path"))?;
    if path.contains(['"', '$', '`', '%', '\n', '\r']) {
        return Err(io::Error::other("unsupported hook path"));
    }
    let quoted = format!("\"{path}\"");
    let safe = path
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || "_./:\\-".contains(c));
    let plain = if safe { path } else { &quoted };
    let template: Value = serde_json::from_str(template)?;
    let mut commands = Vec::new();
    for (event, groups) in template[key].as_object().unwrap() {
        let group = &groups[0];
        let hook = group.pointer("/hooks/0").unwrap_or(group);
        let cmd = hook["command"].as_str().unwrap();
        commands.push((
            event.clone(),
            [plain, &quoted].map(|p| cmd.replacen("shiyi", p, 1)),
        ));
    }
    Ok(commands)
}
