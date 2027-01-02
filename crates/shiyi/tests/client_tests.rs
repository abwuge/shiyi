#![cfg(feature = "local")]

use shiyi::{backend::Backend, config::ResolvedClientConfig, ledger::ClientLedgerState};
use shiyi_engine::{
    ActorRole, BatchProposalRequest, ClaimDraft, ClaimKind, Conditions, DirectiveLevel, EventKind,
    MemoryEngine, ProposalInput, ProposalOp, ResolveContext, ResolveEvent, Scope, SourceKind,
};
use tempfile::tempdir;

#[tokio::test]
async fn client_ledger_deduplicates_sessions_and_enforces_token_budget() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("shiyi.db");
    let engine = MemoryEngine::open(&db_path).unwrap();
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
                        valid_until_ms: None,
                    },
                },
                reason: "standing rule".into(),
            }],
        })
        .unwrap();
    let claim_id = batch.outcomes[0].claim_id.clone().unwrap();
    let cfg = ResolvedClientConfig {
        runtime: shiyi_engine::runtime::RuntimeConfig {
            db_path,
            data_dir: dir.path().to_path_buf(),
            embedding: None,
            retention_days: 0,
        },
        namespace: "default".into(),
        state_dir: dir.path().join("state"),
    };
    let mut backend = Backend::open(&cfg, false).unwrap();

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
    assert_eq!(second.delivered_ids, vec![claim_id.clone()]);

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
    assert_eq!(tight.delivered_ids, vec![claim_id]);
    assert!(tight.truncated_ids.is_empty());

    let mut plan = engine
        .resolve(
            &ctx,
            &ResolveEvent {
                kind: EventKind::Boot,
                ..Default::default()
            },
        )
        .unwrap();
    let mut dynamic = plan.required[0].clone();
    dynamic.is_boot = false;
    dynamic.claim_id = "dynamic".into();
    plan.required[0].cue = "Long standing policy. ".repeat(300);
    plan.required[0].estimated_tokens = 1660;
    plan.suggestions.push(dynamic);
    let mut ledger = ClientLedgerState::default();
    let mixed = ledger.pack_plan("mixed", &ctx, EventKind::Boot, &plan, false);
    assert_eq!(mixed.delivered_ids.len(), 2);
    assert!(mixed.prompt_block.unwrap().contains(&plan.required[0].cue));
    let limited = ledger.pack_plan("limited", &tight_ctx, EventKind::Boot, &plan, false);
    assert_eq!(limited.truncated_ids, ["dynamic"]);
    let mut repeated = plan.clone();
    repeated.required[0].is_boot = false;
    let dedup = ledger.pack_plan("mixed", &ctx, EventKind::UserMessage, &repeated, false);
    assert!(dedup.delivered_ids.is_empty());
    let reboot = ledger.pack_plan("mixed", &ctx, EventKind::Boot, &plan, false);
    assert_eq!(reboot.delivered_ids.len(), 2);
    let cached = ledger.cached_boot_plan();
    let offline = ledger.pack_plan("offline", &tight_ctx, EventKind::Boot, &cached, true);
    assert_eq!(offline.delivered_ids, tight.delivered_ids);
    let capped = ResolveContext {
        l0_token_budget: Some(1500),
        ..ctx
    };
    let offline = ledger.pack_plan("capped", &capped, EventKind::Boot, &cached, true);
    assert!(offline.delivered_ids.is_empty());
    assert_eq!(offline.truncated_ids, tight.delivered_ids);
}
