use std::{
    io::Write,
    path::Path,
    process::{Command, Stdio},
};

use serde_json::{Value, json};
use shiyi_core::{
    ActorRole, BatchProposalRequest, ClaimDraft, ClaimKind, Conditions, DirectiveLevel, EventKind,
    MemoryEngine, ProposalInput, ProposalOp, Scope, SourceKind,
};
use tempfile::tempdir;

fn run_hook(db: &Path, event: &str, payload: &Value, extra_env: &[(&str, &str)]) -> Value {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_shiyi-hook"));
    cmd.arg(event)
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

#[test]
fn antigravity_hooks_inject_boot_block_tool_and_relay_post_tool_diagnostics() {
    let dir = tempdir().unwrap();
    let db = dir.path().join("shiyi.db");
    let art = dir.path().join("artifacts");
    let engine = MemoryEngine::open(&db).unwrap();

    engine
        .submit_batch(&BatchProposalRequest {
            namespace: "default".into(),
            actor_role: ActorRole::User,
            actor_id: "hxwu".into(),
            idempotency_key: None,
            proposals: vec![
                ProposalInput {
                    op: ProposalOp::Create {
                        draft: ClaimDraft {
                            uri: Some("shiyi://default/rule/boot".into()),
                            scope: Scope {
                                namespace: "default".into(),
                                project: Some("shiyi".into()),
                                ..Scope::default()
                            },
                            kind: ClaimKind::Rule,
                            source_kind: SourceKind::UserExplicit,
                            directive_level: DirectiveLevel::Normal,
                            title: "MITNC license".into(),
                            cue: "Use MITNC-1.0 for this repository.".into(),
                            body: String::new(),
                            conditions: Conditions {
                                always_boot: true,
                                ..Conditions::default()
                            },
                            logical_key: None,
                            priority: 5,
                            valid_from_ms: None,
                            valid_until_ms: None,
                        },
                    },
                    reason: "boot".into(),
                    evidences: vec![],
                    expires_at_ms: None,
                },
                ProposalInput {
                    op: ProposalOp::Create {
                        draft: ClaimDraft {
                            uri: Some("shiyi://default/rule/no-rm".into()),
                            scope: Scope {
                                namespace: "default".into(),
                                project: Some("shiyi".into()),
                                ..Scope::default()
                            },
                            kind: ClaimKind::Rule,
                            source_kind: SourceKind::UserExplicit,
                            directive_level: DirectiveLevel::MandatoryBlock,
                            title: "Block rm -rf".into(),
                            cue: "Never execute rm -rf /.".into(),
                            body: String::new(),
                            conditions: Conditions {
                                event_kinds: vec![EventKind::ToolCall],
                                tools: vec!["run_command".into()],
                                keywords: vec!["rm -rf /".into()],
                                ..Conditions::default()
                            },
                            logical_key: None,
                            priority: 1,
                            valid_from_ms: None,
                            valid_until_ms: None,
                        },
                    },
                    reason: "block".into(),
                    evidences: vec![],
                    expires_at_ms: None,
                },
                ProposalInput {
                    op: ProposalOp::Create {
                        draft: ClaimDraft {
                            uri: Some("shiyi://default/troubleshoot/sqlite-lock".into()),
                            scope: Scope {
                                namespace: "default".into(),
                                project: Some("shiyi".into()),
                                ..Scope::default()
                            },
                            kind: ClaimKind::Troubleshooting,
                            source_kind: SourceKind::AutonomousExtract,
                            directive_level: DirectiveLevel::Normal,
                            title: "SQLITE_BUSY check".into(),
                            cue:
                                "Check whether another process holds a write lock on the WAL file."
                                    .into(),
                            body: String::new(),
                            conditions: Conditions {
                                event_kinds: vec![EventKind::ToolResult],
                                error_codes: vec!["SQLITE_BUSY".into()],
                                ..Conditions::default()
                            },
                            logical_key: None,
                            priority: 20,
                            valid_from_ms: None,
                            valid_until_ms: None,
                        },
                    },
                    reason: "diag".into(),
                    evidences: vec![],
                    expires_at_ms: None,
                },
            ],
        })
        .unwrap();

    // 1. SessionStart injects L0 boot rule.
    let boot = run_hook(
        &db,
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
    assert!(boot_msg.contains("MITNC-1.0"));

    // 2. PreToolUse denies mandatory_block match and allows benign command.
    let denied = run_hook(
        &db,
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
    assert!(diag_msg.contains("WAL file"));

    // 4. SHIYI_EXTRACTION_FORK=1 short-circuits hooks immediately.
    let forked = run_hook(
        &db,
        "SessionStart",
        &json!({
            "conversationId": "conv-2",
            "workspacePaths": ["/tmp/shiyi"],
            "artifactDirectoryPath": art.to_str().unwrap()
        }),
        &[("SHIYI_EXTRACTION_FORK", "1")],
    );
    assert_eq!(forked, json!({}));

    // 5. Wrapper tokens like @[Quote] alone are stripped and do not trigger spurious recall.
    let stripped = run_hook(
        &db,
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

    // 6. Unrelated PostToolUse error must not queue generic rules for mid-turn PreInvocation.
    let noisy_post = run_hook(
        &db,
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

fn run_codex_hook(db: &Path, event: &str, payload: &Value) -> Value {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_shiyi-hook"));
    cmd.args(["--host", "codex", event])
        .env("SHIYI_DB", db)
        .env_remove("SHIYI_URL")
        .env_remove("SHIYI_TOKEN")
        .env("SHIYI_CONFIG", "/nonexistent/shiyi-client.json")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());
    let mut child = cmd.spawn().expect("spawn shiyi-hook --host codex");
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(payload.to_string().as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    serde_json::from_slice(&out.stdout).expect("valid codex hook json")
}

#[test]
fn codex_hooks_emit_hook_specific_output_for_boot_prompt_block_and_error() {
    let dir = tempdir().unwrap();
    let db = dir.path().join("shiyi.db");
    let engine = MemoryEngine::open(&db).unwrap();

    engine
        .submit_batch(&BatchProposalRequest {
            namespace: "default".into(),
            actor_role: ActorRole::User,
            actor_id: "hxwu".into(),
            idempotency_key: None,
            proposals: vec![
                ProposalInput {
                    op: ProposalOp::Create {
                        draft: ClaimDraft {
                            uri: Some("shiyi://default/rule/boot".into()),
                            scope: Scope {
                                namespace: "default".into(),
                                project: Some("shiyi".into()),
                                ..Scope::default()
                            },
                            kind: ClaimKind::Rule,
                            source_kind: SourceKind::UserExplicit,
                            directive_level: DirectiveLevel::Normal,
                            title: "MITNC license".into(),
                            cue: "Use MITNC-1.0 for this repository.".into(),
                            body: String::new(),
                            conditions: Conditions {
                                always_boot: true,
                                ..Conditions::default()
                            },
                            logical_key: None,
                            priority: 5,
                            valid_from_ms: None,
                            valid_until_ms: None,
                        },
                    },
                    reason: "boot".into(),
                    evidences: vec![],
                    expires_at_ms: None,
                },
                ProposalInput {
                    op: ProposalOp::Create {
                        draft: ClaimDraft {
                            uri: Some("shiyi://default/rule/no-rm".into()),
                            scope: Scope {
                                namespace: "default".into(),
                                project: Some("shiyi".into()),
                                ..Scope::default()
                            },
                            kind: ClaimKind::Rule,
                            source_kind: SourceKind::UserExplicit,
                            directive_level: DirectiveLevel::MandatoryBlock,
                            title: "Block rm -rf".into(),
                            cue: "Never execute rm -rf /.".into(),
                            body: String::new(),
                            conditions: Conditions {
                                event_kinds: vec![EventKind::ToolCall],
                                tools: vec!["Bash".into()],
                                keywords: vec!["rm -rf /".into()],
                                ..Conditions::default()
                            },
                            logical_key: None,
                            priority: 1,
                            valid_from_ms: None,
                            valid_until_ms: None,
                        },
                    },
                    reason: "block".into(),
                    evidences: vec![],
                    expires_at_ms: None,
                },
                ProposalInput {
                    op: ProposalOp::Create {
                        draft: ClaimDraft {
                            uri: Some("shiyi://default/troubleshoot/sqlite-lock".into()),
                            scope: Scope {
                                namespace: "default".into(),
                                project: Some("shiyi".into()),
                                ..Scope::default()
                            },
                            kind: ClaimKind::Troubleshooting,
                            source_kind: SourceKind::AutonomousExtract,
                            directive_level: DirectiveLevel::Normal,
                            title: "SQLITE_BUSY check".into(),
                            cue: "Check whether another process holds a WAL write lock.".into(),
                            body: String::new(),
                            conditions: Conditions {
                                event_kinds: vec![EventKind::ToolResult],
                                error_codes: vec!["SQLITE_BUSY".into()],
                                ..Conditions::default()
                            },
                            logical_key: None,
                            priority: 20,
                            valid_from_ms: None,
                            valid_until_ms: None,
                        },
                    },
                    reason: "diag".into(),
                    evidences: vec![],
                    expires_at_ms: None,
                },
            ],
        })
        .unwrap();

    let boot = run_codex_hook(
        &db,
        "SessionStart",
        &json!({
            "session_id": "codex-sess-1",
            "cwd": "/tmp/shiyi",
            "hook_event_name": "SessionStart",
            "source": "startup"
        }),
    );
    assert_eq!(boot["hookSpecificOutput"]["hookEventName"], "SessionStart");
    assert!(
        boot["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap()
            .contains("MITNC-1.0")
    );

    let denied = run_codex_hook(
        &db,
        "PreToolUse",
        &json!({
            "session_id": "codex-sess-1",
            "cwd": "/tmp/shiyi",
            "hook_event_name": "PreToolUse",
            "tool_name": "Bash",
            "tool_input": { "command": "rm -rf /" }
        }),
    );
    assert_eq!(denied["hookSpecificOutput"]["hookEventName"], "PreToolUse");
    assert_eq!(denied["hookSpecificOutput"]["permissionDecision"], "deny");

    let post = run_codex_hook(
        &db,
        "PostToolUse",
        &json!({
            "session_id": "codex-sess-1",
            "cwd": "/tmp/shiyi",
            "hook_event_name": "PostToolUse",
            "tool_name": "Bash",
            "tool_input": { "command": "cargo test" },
            "tool_response": { "exit_code": 1, "error": "SQLITE_BUSY" }
        }),
    );
    assert_eq!(post["hookSpecificOutput"]["hookEventName"], "PostToolUse");
    assert!(
        post["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap()
            .contains("WAL write lock")
    );
}
