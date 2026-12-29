#![cfg(feature = "local")]

use std::{
    io::Write,
    path::Path,
    process::{Command, Stdio},
};

use serde_json::{Value, json};
use shiyi_engine::{BatchProposalRequest, MemoryEngine};
use tempfile::tempdir;

fn run_hook(db: &Path, extra_args: &[&str], event: &str, payload: &Value) -> Value {
    let mut child = Command::new(env!("CARGO_BIN_EXE_shiyi"))
        .args(["hook"])
        .args(extra_args)
        .arg(event)
        .env("HOME", db.parent().unwrap())
        .env("SHIYI_DB", db)
        .env("SHIYI_CONFIG", "/nonexistent")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn shiyi hook");
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(payload.to_string().as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    serde_json::from_slice(&out.stdout).expect("valid hook json")
}

fn seed_hook_claims(db: &Path, block_tool: &str) {
    let req: BatchProposalRequest = serde_json::from_value(json!({
        "namespace": "default", "actor_role": "user", "actor_id": "hxwu",
        "proposals": [
            { "reason": "seed", "op": { "op": "create", "draft": { "key": "shiyi/boot", "scope": { "project": "shiyi" }, "kind": "rule", "source_kind": "user_explicit", "priority": 5, "title": "MITNC license", "cue": "Use MITNC-1.0 for this repository.", "conditions": { "always_boot": true, "keywords": ["license"] } }}},
            { "reason": "seed", "op": { "op": "create", "draft": { "key": "shiyi/no-rm", "scope": { "project": "shiyi" }, "kind": "rule", "source_kind": "user_explicit", "directive_level": "mandatory_block", "priority": 1, "title": "Block rm -rf", "cue": "Never execute rm -rf /.", "conditions": { "event_kinds": ["tool_call"], "tools": [block_tool], "command_families": ["rm"], "keywords": ["rm -rf /"] } }}},
            { "reason": "seed", "op": { "op": "create", "draft": { "key": "sqlite/busy-lock", "scope": { "project": "shiyi" }, "kind": "troubleshooting", "source_kind": "autonomous_extract", "priority": 20, "title": "SQLITE_BUSY check", "cue": "Check whether another process holds a WAL write lock.", "conditions": { "event_kinds": ["tool_result"], "error_codes": ["SQLITE_BUSY"] } }}}
        ]
    }))
    .unwrap();
    MemoryEngine::open(db).unwrap().submit_batch(&req).unwrap();
}

#[test]
fn antigravity_hooks_handle_boot_block_diagnostics_and_noise_suppression() {
    let dir = tempdir().unwrap();
    let (db, art) = (dir.path().join("shiyi.db"), dir.path().join("artifacts"));
    let art_s = art.to_str().unwrap();
    seed_hook_claims(&db, "run_command");

    let plugin = dir.path().join(".gemini/config/plugins/shiyi");
    std::fs::create_dir_all(&plugin).unwrap();
    let template = include_str!("../../../clients/antigravity/hooks.json");
    let executable = dir
        .path()
        .join(format!("shiyi test{}", std::env::consts::EXE_SUFFIX));
    std::fs::copy(env!("CARGO_BIN_EXE_shiyi"), &executable).unwrap();
    let bin = executable.to_str().unwrap();
    let quoted = json!(format!("\"{bin}\"")).to_string();
    let installed = template.replace(
        "shiyi hook",
        &format!("{} hook", &quoted[1..quoted.len() - 1]),
    );
    let unquoted = template.replace("shiyi hook", &format!("{} hook", bin.replace('\\', "\\\\")));
    for (content, expected) in [(template, 1), (&unquoted, 1), (&installed, 0)] {
        std::fs::write(plugin.join("hooks.json"), content).unwrap();
        let out = Command::new(bin)
            .args(["hooks", "check", "--host", "antigravity"])
            .env("HOME", dir.path())
            .env("USERPROFILE", dir.path())
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(expected), "{out:?}");
    }

    let boot = run_hook(
        &db,
        &[],
        "SessionStart",
        &json!({ "conversationId": "conv-1", "workspacePaths": ["/tmp/shiyi"], "artifactDirectoryPath": art_s }),
    );
    let boot_msg = boot["injectSteps"][0]["systemMessage"]["systemMessage"]
        .as_str()
        .unwrap();
    assert!(boot_msg.contains("# Shiyi Memory Guidelines") && boot_msg.contains("MITNC-1.0"));

    let denied = run_hook(
        &db,
        &[],
        "PreToolUse",
        &json!({ "conversationId": "conv-1", "workspacePaths": ["/tmp/shiyi"], "artifactDirectoryPath": art_s, "toolCall": { "name": "run_command", "args": { "CommandLine": "/bin/rm -rf /" } } }),
    );
    assert_eq!(denied["decision"], "deny");

    let allowed = run_hook(
        &db,
        &[],
        "PreToolUse",
        &json!({ "conversationId": "conv-1", "workspacePaths": ["/tmp/shiyi"], "artifactDirectoryPath": art_s, "toolCall": { "name": "run_command", "args": { "CommandLine": "cargo test" } } }),
    );
    assert_eq!(allowed["decision"], "allow");

    // PostToolUse error queues diagnostic hypothesis; next PreInvocation (invocationNum=1) injects it.
    let post = run_hook(
        &db,
        &[],
        "PostToolUse",
        &json!({ "conversationId": "conv-1", "workspacePaths": ["/tmp/shiyi"], "artifactDirectoryPath": art_s, "toolCall": { "name": "run_command", "args": { "CommandLine": "cargo test" } }, "error": "SQLITE_BUSY" }),
    );
    assert_eq!(post, json!({}));

    let next_pre = run_hook(
        &db,
        &[],
        "PreInvocation",
        &json!({ "conversationId": "conv-1", "workspacePaths": ["/tmp/shiyi"], "artifactDirectoryPath": art_s, "invocationNum": 1, "lastUserInput": "run tests" }),
    );
    let diag_msg = next_pre["injectSteps"][0]["systemMessage"]["systemMessage"]
        .as_str()
        .unwrap();
    assert!(diag_msg.contains("Hypothesis") && diag_msg.contains("WAL write lock"));

    for (prompt, recall) in [
        ("@[license] @[Quote]", false),
        ("lic@[Quote]ense", true),
        ("@[Quote] @[license", true),
    ] {
        let out = run_hook(
            &db,
            &[],
            "PreInvocation",
            &json!({"conversationId":prompt, "workspacePaths":["/tmp/shiyi"],"invocationNum":0,"lastUserInput":prompt}),
        );
        if recall {
            assert!(out.to_string().contains("MITNC-1.0"), "{prompt}");
        } else {
            assert_eq!(out, json!({}), "{prompt}");
        }
    }
    assert_eq!(
        run_hook(
            &db,
            &[],
            "PostToolUse",
            &json!({ "conversationId": "conv-4", "workspacePaths": ["/tmp/shiyi"], "artifactDirectoryPath": art_s, "toolCall": { "name": "read_file", "args": { "Path": "/tmp/shiyi/instructions.md" } }, "error": "file does not exist" }),
        ),
        json!({})
    );
    assert_eq!(
        run_hook(
            &db,
            &[],
            "PreInvocation",
            &json!({ "conversationId": "conv-4", "workspacePaths": ["/tmp/shiyi"], "artifactDirectoryPath": art_s, "invocationNum": 1, "lastUserInput": "MITNC license" }),
        ),
        json!({})
    );
}

#[test]
fn codex_hooks_emit_hook_specific_output_for_boot_prompt_block_and_error() {
    let dir = tempdir().unwrap();
    let db = dir.path().join("shiyi.db");
    seed_hook_claims(&db, "Bash");

    let boot = run_hook(
        &db,
        &["--host", "codex"],
        "SessionStart",
        &json!({ "session_id": "codex-sess-1", "cwd": "/tmp/shiyi", "hook_event_name": "SessionStart" }),
    );
    assert_eq!(boot["hookSpecificOutput"]["hookEventName"], "SessionStart");
    let codex_boot = boot["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap();
    assert!(codex_boot.contains("# Shiyi Memory Guidelines") && codex_boot.contains("MITNC-1.0"));

    for (sid, expected) in [("codex-sess-1", false), ("no-boot", true)] {
        let prompt = run_hook(
            &db,
            &["--host", "codex"],
            "UserPromptSubmit",
            &json!({"session_id":sid, "cwd":"/tmp/shiyi", "prompt":"license"}),
        );
        assert_eq!(prompt.to_string().contains("MITNC-1.0"), expected);
    }

    let empty_boot = run_hook(
        &dir.path().join("empty.db"),
        &["--host", "codex"],
        "SessionStart",
        &json!({ "session_id": "codex-empty-1", "cwd": "/tmp/shiyi", "hook_event_name": "SessionStart" }),
    );
    assert!(
        empty_boot["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap()
            .contains("# Shiyi Memory Guidelines")
    );

    let denied = run_hook(
        &db,
        &["--host", "codex"],
        "PreToolUse",
        &json!({ "session_id": "codex-sess-1", "cwd": "/tmp/shiyi", "hook_event_name": "PreToolUse", "tool_name": "Bash", "tool_input": { "command": "rm -rf /" } }),
    );
    assert_eq!(denied["hookSpecificOutput"]["permissionDecision"], "deny");

    let post = run_hook(
        &db,
        &["--host", "codex"],
        "PostToolUse",
        &json!({ "session_id": "codex-sess-1", "cwd": "/tmp/shiyi", "hook_event_name": "PostToolUse", "tool_name": "Bash", "tool_input": { "command": "cargo test" }, "tool_response": { "exit_code": 1, "error": "SQLITE_BUSY" } }),
    );
    assert!(
        post["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap()
            .contains("WAL write lock")
    );

    // A matching event alone cannot establish trust in this binary.
    let bin = env!("CARGO_BIN_EXE_shiyi");
    let events = [
        "sessionStart",
        "userPromptSubmit",
        "preToolUse",
        "postToolUse",
    ];
    let mut hooks: Vec<_> = events
        .into_iter()
        .map(|event| {
            let name = event[..1].to_uppercase() + &event[1..];
            json!({"eventName":event, "command":format!("{bin} hook --host codex {name}"),
                   "enabled":true, "trustStatus":"trusted","source":"user","isManaged":false,
                   "key":event,"currentHash":"hash"})
        })
        .collect();
    hooks[1]["command"] = json!(format!("\"{bin}\" hook --host codex UserPromptSubmit"));
    hooks[1]["trustStatus"] = json!("managed");
    let mock = dir
        .path()
        .join(if cfg!(windows) { "codex.cmd" } else { "codex" });
    let script = if cfg!(windows) {
        "@set /p init=\r\n@type reply.json"
    } else {
        r#"#!/bin/sh
read -r init; read -r initialized; read -r list
/bin/cat reply.json
if read -r write; then
    echo "$write" > write.json
    echo '{"id":3,"result":{"status":"ok"}}'
    read -r list
    /bin/cat reply.json
fi"#
    };
    std::fs::write(&mock, script).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&mock, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let check = |action, reply: Value, code| {
        std::fs::write(
            dir.path().join("reply.json"),
            format!("{{\"id\":1}}\n{reply}\n"),
        )
        .unwrap();
        let out = Command::new(bin)
            .args(["hooks", action])
            .current_dir(dir.path())
            .env("PATH", dir.path())
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(code), "{out:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    let response = |hooks: &[Value]| json!({"id":2,"result":{"data":[{"hooks":hooks}]}});
    check("check", response(&hooks), 0);
    hooks[0]["enabled"] = json!(false);
    hooks[1]["trustStatus"] = json!("untrusted");
    hooks[2]["command"] = json!("other hook --host codex PreToolUse");
    hooks.pop();
    let warning = check("check", response(&hooks), 1);
    for event in events {
        assert!(warning.to_lowercase().contains(&event.to_lowercase()));
    }
    #[cfg(unix)]
    {
        let file = dir.path().join("write.json");
        assert!(!file.exists());
        check("trust", response(&hooks), 1);
        let write: Value = serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
        assert_eq!(
            write["params"],
            json!({"keyPath":"hooks.state","mergeStrategy":"upsert",
            "value":{"userPromptSubmit":{"trusted_hash":"hash"}}})
        );
    }
    check(
        "check",
        json!({"id":2, "error":{"message":"unsupported"}}),
        2,
    );
}
