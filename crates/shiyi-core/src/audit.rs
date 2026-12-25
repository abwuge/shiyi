//! Deterministic health diagnostics and built-in consolidation skill for Shiyi.

use std::collections::{BTreeMap, BTreeSet};

use rusqlite::params;
use serde::{Deserialize, Serialize};

use crate::{
    Claim, ClaimKind, ClaimStatus, DEFAULT_L0_TOKEN_BUDGET, DEFAULT_NAMESPACE, MemoryEngine,
    Result, estimate_tokens,
    retrieve::{CLAIM_SELECT_COLS, query_claims},
    text::{cosine_i8_pair, now_ms},
};

pub use crate::ORGANIZE_SKILL;

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct AuditOptions {
    pub namespace: Option<String>,
    pub project: Option<String>,
    pub key_prefix: Option<String>,
    pub stale_episode_days: Option<u64>,
    pub bloated_tokens: Option<usize>,
    pub similarity_threshold: Option<f32>,
    pub max_findings: Option<usize>,
}

#[derive(Debug, Clone, Serialize)]
pub struct AuditSummary {
    pub active_claims: usize,
    pub archived_claims: usize,
    pub conflicted_claims: usize,
    pub always_boot_claims: usize,
    pub boot_tokens_used: usize,
    pub boot_token_budget: usize,
    pub embeddings_indexed: usize,
    pub embeddings_missing: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct AuditFinding {
    pub id: String,
    pub key: String,
    pub title: String,
    pub source_kind: String,
    pub rev: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub estimated_tokens: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SimilarPair {
    pub a_id: String,
    pub a_key: String,
    pub b_id: String,
    pub b_key: String,
    pub similarity: f32,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct AuditReport {
    pub namespace: String,
    pub summary: AuditSummary,
    pub boot_claims: Vec<AuditFinding>,
    pub malformed_keys: Vec<AuditFinding>,
    pub weak_cues: Vec<AuditFinding>,
    pub bloated_claims: Vec<AuditFinding>,
    pub similar_pairs: Vec<SimilarPair>,
    pub stale_episodes: Vec<AuditFinding>,
    pub conflicted_claims: Vec<AuditFinding>,
    pub relative_date_claims: Vec<AuditFinding>,
}

fn finding(c: &Claim, tok: Option<usize>, detail: Option<String>) -> AuditFinding {
    AuditFinding {
        id: c.id.clone(),
        key: c.key.clone(),
        title: c.title.clone(),
        source_kind: c.source_kind.as_str().into(),
        rev: c.rev,
        estimated_tokens: tok,
        detail,
    }
}

pub fn audit_memory(engine: &MemoryEngine, opts: &AuditOptions) -> Result<AuditReport> {
    let (now, ns) = (
        now_ms(),
        opts.namespace.as_deref().unwrap_or(DEFAULT_NAMESPACE),
    );
    let cap = opts.max_findings.unwrap_or(25).clamp(1, 100);
    let bloated_lim = opts.bloated_tokens.unwrap_or(800);
    let sim_thresh = opts.similarity_threshold.unwrap_or(0.85);
    let prefix = opts
        .key_prefix
        .as_deref()
        .filter(|s| !s.is_empty())
        .map(|p| format!("{p}%"));
    let stale_cutoff =
        now.saturating_sub(opts.stale_episode_days.unwrap_or(14).max(1) as i64 * 86_400_000);
    let note = |c: &Claim, msg: String| finding(c, None, Some(msg));

    engine.with_reader(|conn| {
        let sql = format!(
            "SELECT {CLAIM_SELECT_COLS} FROM claims
             WHERE namespace = ?1 AND status IN ('active','archived','conflicted')
               AND (?2 IS NULL OR scope_project = ?2) AND (?3 IS NULL OR key LIKE ?3)
             ORDER BY updated_at_ms DESC"
        );
        let claims = query_claims(conn, &sql, params![ns, opts.project, prefix])?;
        let linked: BTreeSet<_> = conn
            .prepare_cached("SELECT src_id, dst_id FROM claim_edges WHERE relation IN ('duplicate_of','supersedes')")?
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?
            .into_iter()
            .map(|(a, b)| if a <= b { (a, b) } else { (b, a) })
            .collect();
        let vecs: BTreeMap<String, Vec<u8>> = conn
            .prepare_cached("SELECT e.claim_id, e.vec_i8 FROM claim_embeddings e JOIN claims c ON c.id = e.claim_id WHERE c.namespace = ?1 AND c.status = 'active'")?
            .query_map(params![ns], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;

        let (mut archived, mut boot_tokens, mut indexed) = (0, 0, 0);
        let (mut active, mut boot, mut malformed, mut weak) = (vec![], vec![], vec![], vec![]);
        let (mut bloated, mut stale, mut conflicted, mut rel) = (vec![], vec![], vec![], vec![]);
        for c in &claims {
            match c.status {
                ClaimStatus::Archived => archived += 1,
                ClaimStatus::Conflicted => conflicted.push(finding(c, Some(estimate_tokens(&c.body)), None)),
                ClaimStatus::Active => active.push(c),
                _ => {}
            }
        }
        for c in &active {
            indexed += usize::from(vecs.contains_key(&c.id));
            if c.conditions.always_boot {
                let tok = estimate_tokens(&c.title) + estimate_tokens(&c.cue) + 8;
                boot_tokens += tok;
                boot.push(finding(c, Some(tok), None));
            }
            if c.key.contains("://") {
                malformed.push(note(c, "key uses legacy URI scheme; replace with short schemeless slug".into()));
            } else if c.key.matches('/').count() > 2 || c.key.len() > 64 {
                malformed.push(note(c, "key is overly deep or long; keep 1-2 short segments".into()));
            }
            let cue_l = c.cue.trim().to_ascii_lowercase();
            if c.cue.trim().chars().count() < 24 {
                weak.push(note(c, "cue shorter than 24 characters".into()));
            } else if cue_l.starts_with("recall:")
                || cue_l.starts_with("see ")
                || ["see child", "refer to child", "contains the following"].iter().any(|p| cue_l.contains(p))
            {
                weak.push(note(c, "routing-only stub phrasing in cue".into()));
            }
            let body_tok = estimate_tokens(&c.body);
            if body_tok > bloated_lim {
                bloated.push(finding(c, Some(body_tok), None));
            }
            if c.valid_until_ms.is_some_and(|u| u <= now) {
                stale.push(note(c, "expired; verify before archiving".into()));
            } else if c.kind == ClaimKind::Episode && c.updated_at_ms < stale_cutoff {
                let d = (now - c.updated_at_ms) / 86_400_000;
                stale.push(note(c, format!("episode untouched {d}d; verify before archiving")));
            }
            let hay = format!("{}\n{}", c.cue, c.body).to_ascii_lowercase();
            if let Some(p) = ["yesterday", "last week", "last month", "earlier today", "days ago"]
                .into_iter()
                .find(|p| hay.contains(p))
            {
                rel.push(note(c, format!("relative time phrase '{p}'")));
            }
        }
        bloated.sort_by_key(|a| std::cmp::Reverse(a.estimated_tokens));
        let similar_pairs = find_similar_pairs(&active, &vecs, &linked, sim_thresh, cap);
        for v in [&mut malformed, &mut weak, &mut bloated, &mut stale, &mut conflicted, &mut rel] {
            v.truncate(cap);
        }
        Ok(AuditReport {
            namespace: ns.into(),
            summary: AuditSummary {
                active_claims: active.len(), archived_claims: archived, conflicted_claims: conflicted.len(),
                always_boot_claims: boot.len(), boot_tokens_used: boot_tokens, boot_token_budget: DEFAULT_L0_TOKEN_BUDGET,
                embeddings_indexed: indexed, embeddings_missing: active.len().saturating_sub(indexed),
            },
            boot_claims: boot, malformed_keys: malformed, weak_cues: weak, bloated_claims: bloated,
            similar_pairs, stale_episodes: stale, conflicted_claims: conflicted, relative_date_claims: rel,
        })
    })
}

fn find_similar_pairs(
    active: &[&Claim],
    vecs: &BTreeMap<String, Vec<u8>>,
    linked: &BTreeSet<(String, String)>,
    threshold: f32,
    cap: usize,
) -> Vec<SimilarPair> {
    let scan = &active[..active.len().min(400)];
    let mut pairs = Vec::new();
    for (i, a) in scan.iter().enumerate() {
        for b in &scan[(i + 1)..] {
            let pair = if a.id <= b.id {
                (a.id.clone(), b.id.clone())
            } else {
                (b.id.clone(), a.id.clone())
            };
            if linked.contains(&pair) {
                continue;
            }
            let (similarity, reason) = if a.title.eq_ignore_ascii_case(&b.title) {
                (1.0, "duplicate title")
            } else if let (Some(va), Some(vb)) = (vecs.get(&a.id), vecs.get(&b.id)) {
                let s = cosine_i8_pair(va, vb);
                if s < threshold {
                    continue;
                }
                ((s * 1000.0).round() / 1000.0, "high embedding similarity")
            } else {
                continue;
            };
            pairs.push(SimilarPair {
                a_id: a.id.clone(),
                a_key: a.key.clone(),
                b_id: b.id.clone(),
                b_key: b.key.clone(),
                similarity,
                reason: reason.into(),
            });
        }
    }
    pairs.sort_by(|x, y| {
        y.similarity
            .total_cmp(&x.similarity)
            .then_with(|| x.a_key.cmp(&y.a_key))
    });
    pairs.truncate(cap);
    pairs
}
