use std::{
    io::Write,
    path::Path,
    process::{Command, Stdio},
};

use serde_json::{Value, json};
use shiyi_core::{BatchProposalRequest, MemoryEngine};
use tempfile::tempdir;

fn run_hook(
    db: &Path,
    extra_args: &[&str],
    event: &str,
    payload: &Value,
    extra_env: &[(&str, &str)],
) -> Value {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_shiyi-hook"));
    cmd.args(extra_args)
        .arg(event)
        .env("HOME", db.parent().unwrap())
        .env("SHIYI_DB", db)
        .env_remove("SHIYI_URL")
        .env_remove("SHIYI_TOKEN")
        .env("SHIYI_CONFIG", "/nonexistent/shiyi-client.json")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    let mut child = cmd.spawn().expect("spawn shiyi-hook");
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
            { "reason": "seed", "op": { "op": "create", "draft": {
                "uri": "shiyi://default/rule/boot", "scope": { "project": "shiyi" },
                "kind": "rule", "source_kind": "user_explicit", "priority": 5,
                "title": "MITNC license", "cue": "Use MITNC-1.0 for this repository.",
                "conditions": { "always_boot": true }
            }}},
            { "reason": "seed", "op": { "op": "create", "draft": {
                "uri": "shiyi://default/rule/no-rm", "scope": { "project": "shiyi" },
                "kind": "rule", "source_kind": "user_explicit", "directive_level": "mandatory_block",
                "priority": 1, "title": "Block rm -rf", "cue": "Never execute rm -rf /.",
                "conditions": { "event_kinds": ["tool_call"], "tools": [block_tool], "keywords": ["rm -rf /"] }
            }}},
            { "reason": "seed", "op": { "op": "create", "draft": {
                "uri": "shiyi://default/troubleshoot/sqlite-lock", "scope": { "project": "shiyi" },
                "kind": "troubleshooting", "source_kind": "autonomous_extract", "priority": 20,
                "title": "SQLITE_BUSY check", "cue": "Check whether another process holds a WAL write lock.",
                "conditions": { "event_kinds": ["tool_result"], "error_codes": ["SQLITE_BUSY"] }
            }}}
        ]
    }))
    .unwrap();
    MemoryEngine::open(db).unwrap().submit_batch(&req).unwrap();
}

#[test]
fn antigravity_hooks_inject_boot_block_tool_and_relay_post_tool_diagnostics() {
    let dir = tempdir().unwrap();
    let (db, art) = (dir.path().join("shiyi.db"), dir.path().join("artifacts"));
    seed_hook_claims(&db, "run_command");

    // 1. SessionStart injects L0 boot rule.
    let boot = run_hook(
        &db,
        &[],
        "SessionStart",
        &json!({
            "conversationId": "conv-1",
            "workspacePaths": ["/tmp/shiyi"],
            "artifactDirectoryPath": art.to_str().unwrap(),
            "hookEventName": "SessionStart"
        }),
        &[],
    );
    let boot_msg = boot["injectSteps"][0]["systemMessage"]["systemMessage"]
        .as_str()
        .unwrap();
    assert!(boot_msg.contains("# Shiyi (拾遗) Memory Guidelines"));
    assert!(boot_msg.contains("MITNC-1.0"));

    // 2. PreToolUse denies mandatory_block match and allows benign command.
    let denied = run_hook(
        &db,
        &[],
        "PreToolUse",
        &json!({
            "conversationId": "conv-1",
            "workspacePaths": ["/tmp/shiyi"],
            "artifactDirectoryPath": art.to_str().unwrap(),
            "toolCall": { "name": "run_command", "args": { "CommandLine": "rm -rf /" } }
        }),
        &[],
    );
    assert_eq!(denied["decision"], "deny");

    let allowed = run_hook(
        &db,
        &[],
        "PreToolUse",
        &json!({
            "conversationId": "conv-1",
            "workspacePaths": ["/tmp/shiyi"],
            "artifactDirectoryPath": art.to_str().unwrap(),
            "toolCall": { "name": "run_command", "args": { "CommandLine": "cargo test" } }
        }),
        &[],
    );
    assert_eq!(allowed["decision"], "allow");

    // 3. PostToolUse error queues diagnostic hypothesis; next PreInvocation (invocationNum=1) injects it.
    let post = run_hook(
        &db,
        &[],
        "PostToolUse",
        &json!({
            "conversationId": "conv-1",
            "workspacePaths": ["/tmp/shiyi"],
            "artifactDirectoryPath": art.to_str().unwrap(),
            "toolCall": { "name": "run_command", "args": { "CommandLine": "cargo test" } },
            "error": "SQLITE_BUSY"
        }),
        &[],
    );
    assert_eq!(post, json!({}));

    let next_pre = run_hook(
        &db,
        &[],
        "PreInvocation",
        &json!({
            "conversationId": "conv-1",
            "workspacePaths": ["/tmp/shiyi"],
            "artifactDirectoryPath": art.to_str().unwrap(),
            "invocationNum": 1,
            "lastUserInput": "run tests"
        }),
        &[],
    );
    let diag_msg = next_pre["injectSteps"][0]["systemMessage"]["systemMessage"]
        .as_str()
        .unwrap();
    assert!(diag_msg.contains("Hypothesis"));
    assert!(diag_msg.contains("WAL write lock"));
}

#[test]
fn antigravity_hooks_suppress_extraction_fork_wrapper_tokens_and_mid_turn_noise() {
    let dir = tempdir().unwrap();
    let (db, art) = (dir.path().join("shiyi.db"), dir.path().join("artifacts"));
    seed_hook_claims(&db, "run_command");

    // SHIYI_EXTRACTION_FORK=1 short-circuits hooks immediately.
    let forked = run_hook(
        &db,
        &[],
        "SessionStart",
        &json!({
            "conversationId": "conv-2",
            "workspacePaths": ["/tmp/shiyi"],
            "artifactDirectoryPath": art.to_str().unwrap()
        }),
        &[("SHIYI_EXTRACTION_FORK", "1")],
    );
    assert_eq!(forked, json!({}));

    // Wrapper tokens like @[Quote] alone are stripped and do not trigger spurious recall.
    let stripped = run_hook(
        &db,
        &[],
        "PreInvocation",
        &json!({
            "conversationId": "conv-3",
            "workspacePaths": ["/tmp/shiyi"],
            "artifactDirectoryPath": art.to_str().unwrap(),
            "invocationNum": 0,
            "lastUserInput": "@[Quote]"
        }),
        &[],
    );
    assert_eq!(stripped, json!({}));

    // Unrelated PostToolUse error must not queue generic rules for mid-turn PreInvocation.
    let noisy_post = run_hook(
        &db,
        &[],
        "PostToolUse",
        &json!({
            "conversationId": "conv-4",
            "workspacePaths": ["/tmp/shiyi"],
            "artifactDirectoryPath": art.to_str().unwrap(),
            "toolCall": { "name": "read_file", "args": { "Path": "/tmp/shiyi/instructions.md" } },
            "error": "file does not exist"
        }),
        &[],
    );
    assert_eq!(noisy_post, json!({}));

    let mid_turn = run_hook(
        &db,
        &[],
        "PreInvocation",
        &json!({
            "conversationId": "conv-4",
            "workspacePaths": ["/tmp/shiyi"],
            "artifactDirectoryPath": art.to_str().unwrap(),
            "invocationNum": 1,
            "lastUserInput": "MITNC license"
        }),
        &[],
    );
    assert_eq!(mid_turn, json!({}));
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
        &json!({
            "session_id": "codex-sess-1",
            "cwd": "/tmp/shiyi",
            "hook_event_name": "SessionStart",
            "source": "startup"
        }),
        &[],
    );
    assert_eq!(boot["hookSpecificOutput"]["hookEventName"], "SessionStart");
    let codex_boot = boot["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap();
    assert!(codex_boot.contains("# Shiyi (拾遗) Memory Guidelines"));
    assert!(codex_boot.contains("MITNC-1.0"));

    // Empty database still injects the startup memory guidelines.
    let empty_boot = run_hook(
        &dir.path().join("empty.db"),
        &["--host", "codex"],
        "SessionStart",
        &json!({
            "session_id": "codex-empty-1",
            "cwd": "/tmp/shiyi",
            "hook_event_name": "SessionStart",
            "source": "startup"
        }),
        &[],
    );
    assert!(
        empty_boot["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap()
            .contains("# Shiyi (拾遗) Memory Guidelines")
    );

    let denied = run_hook(
        &db,
        &["--host", "codex"],
        "PreToolUse",
        &json!({
            "session_id": "codex-sess-1",
            "cwd": "/tmp/shiyi",
            "hook_event_name": "PreToolUse",
            "tool_name": "Bash",
            "tool_input": { "command": "rm -rf /" }
        }),
        &[],
    );
    assert_eq!(denied["hookSpecificOutput"]["hookEventName"], "PreToolUse");
    assert_eq!(denied["hookSpecificOutput"]["permissionDecision"], "deny");

    let post = run_hook(
        &db,
        &["--host", "codex"],
        "PostToolUse",
        &json!({
            "session_id": "codex-sess-1",
            "cwd": "/tmp/shiyi",
            "hook_event_name": "PostToolUse",
            "tool_name": "Bash",
            "tool_input": { "command": "cargo test" },
            "tool_response": { "exit_code": 1, "error": "SQLITE_BUSY" }
        }),
        &[],
    );
    assert_eq!(post["hookSpecificOutput"]["hookEventName"], "PostToolUse");
    assert!(
        post["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap()
            .contains("WAL write lock")
    );
}
