use std::sync::Arc;

use serde_json::json;
use shiyi_engine::{
    AuditOptions, BatchProposalRequest, Embedder, MemoryEngine, ORGANIZE_SKILL, Result,
    audit::audit_memory,
};

struct FakeEmbedder;
impl Embedder for FakeEmbedder {
    fn model_id(&self) -> &str {
        "fake-audit-v1"
    }
    fn embed(&self, text: &str) -> Result<Vec<f32>> {
        let lower = text.to_ascii_lowercase();
        if lower.contains("timeout") {
            Ok(vec![0.99, 0.14, 0.0])
        } else if lower.contains("boot") {
            Ok(vec![0.0, 1.0, 0.0])
        } else {
            Ok(vec![0.0, 0.0, 1.0])
        }
    }
}

#[test]
fn audit_flags_hygiene_signals_and_embeds_english_organize_skill() {
    assert!(ORGANIZE_SKILL.contains("name: shiyi-memory-organize"));
    assert!(ORGANIZE_SKILL.contains("memory_audit"));
    assert!(ORGANIZE_SKILL.contains("memory_undo_batch"));

    let engine = MemoryEngine::open_in_memory()
        .unwrap()
        .with_embedder(Arc::new(FakeEmbedder));
    let long_body = "Detailed procedure step. ".repeat(220);
    let req: BatchProposalRequest = serde_json::from_value(json!({
        "namespace": "default", "actor_role": "user", "actor_id": "hxwu",
        "proposals": [
            { "reason": "boot", "op": { "op": "create", "draft": {
                "key": "rules/boot", "kind": "rule", "source_kind": "user_explicit",
                "title": "Boot Invariant", "cue": "Always verify live state before acting.",
                "conditions": { "always_boot": true }
            }}},
            { "reason": "legacy-uri", "op": { "op": "create", "draft": {
                "key": "core://projects/demo/timeout_a", "scope": { "project": "demo" },
                "kind": "fact", "source_kind": "authorized_maintainer",
                "title": "Timeout A", "cue": "Increase resolve timeout for remote server.",
                "body": "Yesterday we saw timeout spikes on remote gateway."
            }}},
            { "reason": "similar", "op": { "op": "create", "draft": {
                "key": "demo/timeout-b", "scope": { "project": "demo" },
                "kind": "fact", "source_kind": "authorized_maintainer",
                "title": "Timeout B", "cue": "Raise resolve timeout on remote gateway.",
                "body": long_body
            }}},
            { "reason": "stub", "op": { "op": "create", "draft": {
                "key": "notes/stub", "kind": "fact", "source_kind": "authorized_maintainer",
                "title": "Weak Stub", "cue": "See children for details."
            }}}
        ]
    }))
    .unwrap();
    engine.submit_batch(&req).unwrap();

    let report = audit_memory(&engine, &AuditOptions::default()).unwrap();
    assert_eq!(report.summary.active_claims, 4);
    assert_eq!(report.summary.always_boot_claims, 1);
    assert!(report.summary.boot_tokens_used > 0);
    assert_eq!(report.summary.boot_token_budget, None);
    assert_eq!(report.malformed_keys.len(), 1);
    assert_eq!(
        report.malformed_keys[0].key,
        "core://projects/demo/timeout_a"
    );
    assert_eq!(report.weak_cues.len(), 1);
    assert_eq!(report.weak_cues[0].key, "notes/stub");
    assert_eq!(report.bloated_claims.len(), 1);
    assert_eq!(report.bloated_claims[0].key, "demo/timeout-b");
    assert_eq!(report.relative_date_claims.len(), 1);
    assert_eq!(
        report.relative_date_claims[0].key,
        "core://projects/demo/timeout_a"
    );
    assert_eq!(report.similar_pairs.len(), 1);
    assert!(report.similar_pairs[0].similarity >= 0.99);
}
