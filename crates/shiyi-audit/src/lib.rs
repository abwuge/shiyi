//! Deterministic health diagnostics and built-in consolidation skill for Shiyi (拾遗).

use std::collections::{BTreeMap, BTreeSet};

use rusqlite::params;
use serde::{Deserialize, Serialize};
use shiyi_core::{
    Claim, ClaimKind, ClaimStatus, DEFAULT_L0_TOKEN_BUDGET, DEFAULT_NAMESPACE, MemoryEngine,
    Result,
    retrieve::{CLAIM_SELECT_COLS, query_claims},
    text::{estimate_tokens, now_ms},
};

/// Canonical pure-English memory organization skill embedded directly in Shiyi binaries.
pub const ORGANIZE_SKILL: &str = include_str!("../assets/SKILL.md");

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct AuditOptions {
    pub namespace: Option<String>,
    pub project: Option<String>,
    pub uri_prefix: Option<String>,
    pub stale_episode_days: Option<u64>,
    pub bloated_tokens: Option<usize>,
    pub crowded_children: Option<usize>,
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
    pub aliases_count: usize,
    pub embeddings_indexed: usize,
    pub embeddings_missing: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct AuditFinding {
    pub id: String,
    pub uri: String,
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
    pub a_uri: String,
    pub b_id: String,
    pub b_uri: String,
    pub similarity: f32,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct AuditReport {
    pub namespace: String,
    pub summary: AuditSummary,
    pub boot_claims: Vec<AuditFinding>,
    pub unscoped_project_claims: Vec<AuditFinding>,
    pub weak_or_stub_cues: Vec<AuditFinding>,
    pub bloated_claims: Vec<AuditFinding>,
    pub crowded_prefixes: BTreeMap<String, usize>,
    pub similar_pairs: Vec<SimilarPair>,
    pub stale_temporary_episodes: Vec<AuditFinding>,
    pub conflicted_claims: Vec<AuditFinding>,
    pub relative_date_claims: Vec<AuditFinding>,
}

fn item(c: &Claim, tok: Option<usize>, detail: Option<String>) -> AuditFinding {
    AuditFinding {
        id: c.id.clone(),
        uri: c.uri.clone(),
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
    let (bloated_lim, crowded_lim) = (
        opts.bloated_tokens.unwrap_or(800),
        opts.crowded_children.unwrap_or(10),
    );
    let sim_thresh = opts.similarity_threshold.unwrap_or(0.85);
    let prefix = opts.uri_prefix.as_deref().filter(|s| !s.is_empty());
    let prefix_like = prefix.map(|p| format!("{p}%"));
    let stale_days = opts.stale_episode_days.unwrap_or(14).max(1) as i64;
    let stale_cutoff = now.saturating_sub(stale_days * 86_400_000);

    engine.with_reader(|conn| {
        let sql = format!(
            "SELECT {CLAIM_SELECT_COLS} FROM claims
             WHERE namespace = ?1 AND status IN ('active','archived','conflicted')
               AND (?2 IS NULL OR scope_project = ?2) AND (?3 IS NULL OR uri LIKE ?3)
             ORDER BY updated_at_ms DESC"
        );
        let claims = query_claims(conn, &sql, params![ns, opts.project, prefix_like])?;
        let alias_sql = "SELECT COUNT(*) FROM claim_aliases WHERE namespace = ?1";
        let aliases_count = conn.query_row(alias_sql, params![ns], |r| r.get::<_, i64>(0))? as usize;
        let edge_sql = "SELECT src_id, dst_id FROM claim_edges WHERE relation IN ('duplicate_of','supersedes')";
        let linked: BTreeSet<_> = conn
            .prepare_cached(edge_sql)?
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?
            .into_iter()
            .map(|(a, b)| if a <= b { (a, b) } else { (b, a) })
            .collect();
        let vec_sql = "SELECT e.claim_id, e.vec_i8 FROM claim_embeddings e JOIN claims c ON c.id = e.claim_id WHERE c.namespace = ?1 AND c.status = 'active'";
        let vecs: BTreeMap<String, Vec<u8>> = conn
            .prepare_cached(vec_sql)?
            .query_map(params![ns], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;

        let (mut archived, mut boot_tokens, mut indexed) = (0, 0, 0);
        let (mut active, mut boot, mut unscoped, mut weak) = (vec![], vec![], vec![], vec![]);
        let (mut bloated, mut stale, mut conflicted, mut rel) = (vec![], vec![], vec![], vec![]);
        let (mut child_counts, mut parents) = (BTreeMap::<String, usize>::new(), BTreeSet::new());

        for c in &claims {
            match c.status {
                ClaimStatus::Archived => archived += 1,
                ClaimStatus::Conflicted => conflicted.push(item(c, Some(estimate_tokens(&c.body)), None)),
                ClaimStatus::Active => {
                    active.push(c);
                    if let Some((p, _)) = c.uri.rsplit_once('/') {
                        *child_counts.entry(p.to_string()).or_default() += 1;
                        parents.insert(p.to_string());
                    }
                }
                _ => {}
            }
        }
        for c in &active {
            indexed += usize::from(vecs.contains_key(&c.id));
            if c.conditions.always_boot {
                let tok = estimate_tokens(&c.title) + estimate_tokens(&c.cue) + 8;
                boot_tokens += tok;
                boot.push(item(c, Some(tok), None));
            }
            if c.scope.project.is_none() && c.uri.starts_with("core://projects/") {
                unscoped.push(item(c, Some(estimate_tokens(&c.cue)), None));
            }
            if let Some(why) = weak_cue_reason(&c.cue, &c.body, parents.contains(&c.uri)) {
                weak.push(item(c, None, Some(why.into())));
            }
            let body_tok = estimate_tokens(&c.body);
            if body_tok > bloated_lim {
                bloated.push(item(c, Some(body_tok), None));
            }
            let is_temp = c.kind == ClaimKind::Episode || c.uri.starts_with("core://temporary/");
            if c.valid_until_ms.is_some_and(|u| u <= now) {
                stale.push(item(c, None, Some("expired; verify before archiving".into())));
            } else if is_temp && c.updated_at_ms < stale_cutoff {
                let d = (now - c.updated_at_ms) / 86_400_000;
                stale.push(item(c, None, Some(format!("stale {d}d; verify before archiving"))));
            }
            let hay = format!("{}\n{}", c.cue, c.body).to_ascii_lowercase();
            let rels = ["yesterday", "last week", "last month", "earlier today", "days ago"];
            if let Some(p) = rels.into_iter().find(|p| hay.contains(p)) {
                rel.push(item(c, None, Some(format!("relative time phrase '{p}'"))));
            }
        }
        bloated.sort_by(|a, b| b.estimated_tokens.cmp(&a.estimated_tokens));
        let crowded_prefixes = child_counts.into_iter().filter(|(_, n)| *n > crowded_lim).take(cap).collect();
        let similar_pairs = find_similar_pairs(&active, &vecs, &linked, sim_thresh, cap);
        for v in [&mut unscoped, &mut weak, &mut bloated, &mut stale, &mut conflicted, &mut rel] {
            v.truncate(cap);
        }
        Ok(AuditReport {
            namespace: ns.into(),
            summary: AuditSummary {
                active_claims: active.len(),
                archived_claims: archived,
                conflicted_claims: conflicted.len(),
                always_boot_claims: boot.len(),
                boot_tokens_used: boot_tokens,
                boot_token_budget: DEFAULT_L0_TOKEN_BUDGET,
                aliases_count,
                embeddings_indexed: indexed,
                embeddings_missing: active.len().saturating_sub(indexed),
            },
            boot_claims: boot,
            unscoped_project_claims: unscoped,
            weak_or_stub_cues: weak,
            bloated_claims: bloated,
            crowded_prefixes,
            similar_pairs,
            stale_temporary_episodes: stale,
            conflicted_claims: conflicted,
            relative_date_claims: rel,
        })
    })
}

fn weak_cue_reason(cue: &str, body: &str, has_children: bool) -> Option<&'static str> {
    let (cue, lower) = (cue.trim(), cue.trim().to_ascii_lowercase());
    let stub = lower.starts_with("recall:")
        || lower.starts_with("see ")
        || ["see child", "refer to child", "contains the following"]
            .into_iter()
            .any(|p| lower.contains(p));
    if cue.chars().count() < 24 {
        Some("cue shorter than 24 characters")
    } else if stub {
        Some("routing-only stub phrasing in cue")
    } else if has_children && body.trim().is_empty() {
        Some("parent node has empty body (hollow index stub)")
    } else {
        None
    }
}

fn cosine_i8_pair(a: &[u8], b: &[u8]) -> f32 {
    if a.len() != b.len() || a.is_empty() {
        return 0.0;
    }
    let (mut dot, mut na, mut nb) = (0i64, 0i64, 0i64);
    for (&x, &y) in a.iter().zip(b) {
        let (xi, yi) = (i64::from(x as i8), i64::from(y as i8));
        (dot, na, nb) = (dot + xi * yi, na + xi * xi, nb + yi * yi);
    }
    let d = ((na as f64).sqrt() * (nb as f64).sqrt()) as f32;
    if d > f32::EPSILON {
        (dot as f32 / d).clamp(-1.0, 1.0)
    } else {
        0.0
    }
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
            let (lo, hi) = if a.id <= b.id {
                (&a.id, &b.id)
            } else {
                (&b.id, &a.id)
            };
            if linked.contains(&(lo.clone(), hi.clone())) {
                continue;
            }
            let same_lkey = a.logical_key.is_some() && a.logical_key == b.logical_key;
            let (similarity, reason) = if same_lkey {
                (1.0, "duplicate logical_key")
            } else if a.title.eq_ignore_ascii_case(&b.title) {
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
                a_uri: a.uri.clone(),
                b_id: b.id.clone(),
                b_uri: b.uri.clone(),
                similarity,
                reason: reason.into(),
            });
        }
    }
    pairs.sort_by(|x, y| {
        y.similarity
            .total_cmp(&x.similarity)
            .then_with(|| x.a_uri.cmp(&y.a_uri))
    });
    pairs.truncate(cap);
    pairs
}
