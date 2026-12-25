#![cfg(feature = "local")]

use shiyi::{backend::Backend, config::ResolvedClientConfig};
use shiyi_engine::{
    ActorRole, BatchProposalRequest, ClaimDraft, ClaimKind, Conditions, DirectiveLevel, EventKind,
    MemoryEngine, ProposalInput, ProposalOp, ResolveContext, ResolveEvent, Scope, SourceKind,
};
use tempfile::tempdir;

#[tokio::test]
async fn client_ledger_deduplicates_sessions_and_enforces_token_budget() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("shiyi.db");
    let batch = MemoryEngine::open(&db_path)
        .unwrap()
        .submit_batch(&BatchProposalRequest {
            namespace: "default".into(),
            actor_role: ActorRole::User,
            actor_id: "hxwu".into(),
            proposals: vec![ProposalInput {
                op: ProposalOp::Create {
                    draft: ClaimDraft {
                        key: Some("rule/boot-style".into()),
                        scope: Scope::default(),
                        kind: ClaimKind::Rule,
                        source_kind: SourceKind::UserExplicit,
                        directive_level: DirectiveLevel::Normal,
                        title: "English codebase".into(),
                        cue: "Write all source code, comments, and documentation in English."
                            .into(),
                        body: String::new(),
                        conditions: Conditions {
                            always_boot: true,
                            ..Conditions::default()
                        },
                        priority: 5,
                        valid_until_ms: None,
                    },
                },
                reason: "standing rule".into(),
            }],
        })
        .unwrap();
    let claim_id = batch.outcomes[0].claim_id.clone().unwrap();
    let cfg = ResolvedClientConfig {
        db_path,
        data_dir: dir.path().to_path_buf(),
        namespace: "default".into(),
        embedding: None,
        invocation_log_retention_days: 0,
        state_dir: dir.path().join("state"),
    };
    let backend = Backend::open(&cfg, cfg.state_dir.clone(), false).unwrap();

    let ctx = ResolveContext::default();
    let first = backend
        .resolve_and_pack(
            "sess-1",
            &ctx,
            ResolveEvent {
                event_id: Some("ev-boot-1".into()),
                kind: EventKind::Boot,
                ..ResolveEvent::default()
            },
        )
        .await;
    assert_eq!(first.delivered_ids, vec![claim_id.clone()]);
    assert!(
        first
            .prompt_block
            .as_deref()
            .unwrap()
            .contains("English codebase")
    );

    let second = backend
        .resolve_and_pack(
            "sess-1",
            &ctx,
            ResolveEvent {
                event_id: Some("ev-boot-2".into()),
                kind: EventKind::Boot,
                ..ResolveEvent::default()
            },
        )
        .await;
    assert!(second.delivered_ids.is_empty());

    let tight_ctx = ResolveContext {
        total_token_budget: Some(2),
        ..ResolveContext::default()
    };
    let tight = backend
        .resolve_and_pack(
            "sess-2",
            &tight_ctx,
            ResolveEvent {
                event_id: Some("ev-tight".into()),
                kind: EventKind::Boot,
                ..ResolveEvent::default()
            },
        )
        .await;
    assert_eq!(tight.truncated_ids, vec![claim_id]);
}
