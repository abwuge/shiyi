use std::sync::Arc;

use shiyi_client::{DeliveryStatus, OfflineOutbox, ShiyiClient};
use shiyi_core::{
    ActorRole, BatchProposalRequest, ClaimDraft, ClaimKind, Conditions, DirectiveLevel, EventKind,
    MemoryEngine, ProposalInput, ProposalOp, ResolveContext, ResolveEvent, Scope, SourceKind,
};
use tempfile::tempdir;

#[tokio::test]
async fn client_ledger_tracks_delivery_dedup_and_budget_truncation_in_explain() {
    let dir = tempdir().unwrap();
    let engine = Arc::new(MemoryEngine::open(dir.path().join("shiyi.db")).unwrap());
    let client = ShiyiClient::local(engine, dir.path().join("state"));

    let batch = client
        .propose_batch(BatchProposalRequest {
            namespace: "default".into(),
            actor_role: ActorRole::User,
            actor_id: "hxwu".into(),
            idempotency_key: None,
            proposals: vec![ProposalInput {
                op: ProposalOp::Create {
                    draft: ClaimDraft {
                        uri: Some("shiyi://default/rule/boot-style".into()),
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
                        logical_key: None,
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
        .await
        .unwrap();
    let claim_id = batch.outcomes[0].claim_id.clone().unwrap();

    // First boot resolves and delivers.
    let ctx = ResolveContext::default();
    let first = client
        .resolve_and_pack(
            "sess-1",
            0,
            &ctx,
            ResolveEvent {
                event_id: Some("ev-boot-1".into()),
                kind: EventKind::Boot,
                text: None,
                tool_name: None,
                command_family: None,
                error_code: None,
                last_change_seq: None,
                query_embedding: None,
                embedding_model: None,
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

    // Second boot in same session epoch is deduplicated.
    let second = client
        .resolve_and_pack(
            "sess-1",
            0,
            &ctx,
            ResolveEvent {
                event_id: Some("ev-boot-2".into()),
                kind: EventKind::Boot,
                text: None,
                tool_name: None,
                command_family: None,
                error_code: None,
                last_change_seq: None,
                query_embedding: None,
                embedding_model: None,
            },
        )
        .await;
    assert!(second.delivered_ids.is_empty());

    // Tiny prompt budget in new session records TruncatedBudget in delivery log.
    let tight_ctx = ResolveContext {
        total_token_budget: Some(2),
        ..ResolveContext::default()
    };
    let tight = client
        .resolve_and_pack(
            "sess-2",
            0,
            &tight_ctx,
            ResolveEvent {
                event_id: Some("ev-tight".into()),
                kind: EventKind::Boot,
                text: None,
                tool_name: None,
                command_family: None,
                error_code: None,
                last_change_seq: None,
                query_embedding: None,
                embedding_model: None,
            },
        )
        .await;
    assert_eq!(tight.truncated_ids, vec![claim_id.clone()]);

    // Unified explain() surfaces both core match and client TruncatedBudget history.
    let explained = client
        .explain("English codebase", &ctx, Some("ev-tight"))
        .await
        .unwrap();
    assert_eq!(explained.entries.len(), 1);
    assert_eq!(explained.entries[0].client_deliveries.len(), 1);
    assert_eq!(
        explained.entries[0].client_deliveries[0].status,
        DeliveryStatus::TruncatedBudget
    );
}

#[test]
fn offline_outbox_accepts_only_append_only_observations() {
    let obs = BatchProposalRequest {
        namespace: "default".into(),
        actor_role: ActorRole::Extractor,
        actor_id: "hook".into(),
        idempotency_key: None,
        proposals: vec![ProposalInput {
            op: ProposalOp::Create {
                draft: ClaimDraft {
                    uri: None,
                    scope: Scope::default(),
                    kind: ClaimKind::Episode,
                    source_kind: SourceKind::AutonomousExtract,
                    directive_level: DirectiveLevel::Normal,
                    title: "Build succeeded".into(),
                    cue: "cargo test passed cleanly".into(),
                    body: String::new(),
                    conditions: Conditions::default(),
                    logical_key: None,
                    priority: 60,
                    valid_from_ms: None,
                    valid_until_ms: None,
                },
            },
            reason: "obs".into(),
            evidences: vec![],
            expires_at_ms: None,
        }],
    };
    assert!(OfflineOutbox::is_offline_safe(&obs));

    let revoke = BatchProposalRequest {
        namespace: "default".into(),
        actor_role: ActorRole::User,
        actor_id: "hxwu".into(),
        idempotency_key: None,
        proposals: vec![ProposalInput {
            op: ProposalOp::Revoke {
                claim_id: "abc".into(),
                expected_rev: None,
            },
            reason: "revoke".into(),
            evidences: vec![],
            expires_at_ms: None,
        }],
    };
    assert!(!OfflineOutbox::is_offline_safe(&revoke));
}
