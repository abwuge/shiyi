#![cfg(feature = "local")]

use std::sync::Arc;

use shiyi::client::ShiyiClient;
use shiyi_core::{
    ActorRole, BatchProposalRequest, ClaimDraft, ClaimKind, Conditions, DirectiveLevel, EventKind,
    MemoryEngine, ProposalInput, ProposalOp, ResolveContext, ResolveEvent, Scope, SourceKind,
};
use tempfile::tempdir;

#[tokio::test]
async fn client_ledger_deduplicates_sessions_and_enforces_token_budget() {
    let dir = tempdir().unwrap();
    let engine = Arc::new(MemoryEngine::open(dir.path().join("shiyi.db")).unwrap());
    let batch = engine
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
                        valid_from_ms: None,
                        valid_until_ms: None,
                    },
                },
                reason: "standing rule".into(),
                evidences: vec![],
                expires_at_ms: None,
            }],
        })
        .unwrap();
    let claim_id = batch.outcomes[0].claim_id.clone().unwrap();
    let client = ShiyiClient::local(engine, None, dir.path().join("state"));

    let ctx = ResolveContext::default();
    let first = client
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

    // Second boot in same session is deduplicated.
    let second = client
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

    // Tiny prompt budget in new session truncates non-mandatory item.
    let tight_ctx = ResolveContext {
        total_token_budget: Some(2),
        ..ResolveContext::default()
    };
    let tight = client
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
