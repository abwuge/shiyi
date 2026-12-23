use std::collections::{BTreeMap, BTreeSet};

use rusqlite::{Connection, Params, params};

use crate::{
    text::{
        build_fts_query, cosine_i8, estimate_tokens, extract_search_tokens, glob_match, now_ms,
    },
    types::{
        Claim, ClaimKind, ClaimStatus, Conditions, ContextAction, ContextPlan, CoreExplainEntry,
        CoreExplainReport, DEFAULT_L0_TOKEN_BUDGET, DEFAULT_TOTAL_TOKEN_BUDGET, DirectiveLevel,
        EventKind, InvalidationEntry, MAX_L0_TOKEN_BUDGET, PlannedItem, ResolveContext,
        ResolveEvent, Result, Scope, SourceKind,
    },
};

pub fn resolve_project_name(
    conn: &Connection,
    namespace: &str,
    project: Option<&str>,
) -> Option<String> {
    let proj = project?;
    conn.prepare_cached(
        "SELECT project_id FROM project_aliases WHERE namespace = ?1 AND alias = ?2",
    )
    .ok()?
    .query_row(params![namespace, proj], |r| r.get(0))
    .ok()
    .or_else(|| Some(proj.to_string()))
}

pub fn resolve_project_alias(conn: &Connection, scope: &Scope) -> Result<Scope> {
    let mut resolved = scope.clone();
    resolved.project = resolve_project_name(conn, &scope.namespace, scope.project.as_deref());
    Ok(resolved)
}

pub fn row_to_claim(row: &rusqlite::Row<'_>) -> rusqlite::Result<Claim> {
    let scope_json: String = row.get(2)?;
    let cond_json: String = row.get(10)?;
    Ok(Claim {
        id: row.get(0)?,
        uri: row.get(1)?,
        scope: serde_json::from_str(&scope_json).unwrap_or_default(),
        kind: ClaimKind::parse(&row.get::<_, String>(3)?),
        status: ClaimStatus::parse(&row.get::<_, String>(4)?),
        source_kind: SourceKind::parse(&row.get::<_, String>(5)?),
        directive_level: DirectiveLevel::parse(&row.get::<_, String>(6)?),
        title: row.get(7)?,
        cue: row.get(8)?,
        body: row.get(9)?,
        conditions: serde_json::from_str(&cond_json).unwrap_or_default(),
        logical_key: row.get(11)?,
        priority: row.get(12)?,
        valid_from_ms: row.get(13)?,
        valid_until_ms: row.get(14)?,
        rev: row.get::<_, i64>(15)? as u64,
        created_at_ms: row.get(16)?,
        updated_at_ms: row.get(17)?,
        created_by: row.get(18)?,
        updated_by: row.get(19)?,
    })
}

pub fn query_claims<P: Params>(conn: &Connection, sql: &str, p: P) -> Result<Vec<Claim>> {
    Ok(conn
        .prepare_cached(sql)?
        .query_map(p, row_to_claim)?
        .collect::<rusqlite::Result<Vec<_>>>()?)
}

pub const CLAIM_SELECT_COLS: &str = "id, uri, scope_json, kind, status, source_kind, \
    directive_level, title, cue, body, conditions_json, logical_key, priority, \
    valid_from_ms, valid_until_ms, rev, created_at_ms, updated_at_ms, created_by, updated_by";

pub const CLAIM_SELECT_C: &str = "c.id, c.uri, c.scope_json, c.kind, c.status, c.source_kind, \
    c.directive_level, c.title, c.cue, c.body, c.conditions_json, c.logical_key, c.priority, \
    c.valid_from_ms, c.valid_until_ms, c.rev, c.created_at_ms, c.updated_at_ms, c.created_by, c.updated_by";

fn any_eq_ci(list: &[String], val: Option<&str>) -> bool {
    val.is_some_and(|v| list.iter().any(|x| x.eq_ignore_ascii_case(v)))
}

fn rank_score(base: f32, claim: &Claim) -> f32 {
    base + f32::from(claim.scope.specificity()) * 0.05
        + (100 - claim.priority.clamp(0, 100)) as f32 * 0.002
}

fn planned_item(
    claim: Claim,
    cue: String,
    is_boot: bool,
    is_diagnostic: bool,
    score: f32,
    estimated_tokens: usize,
    reasons: Vec<String>,
) -> PlannedItem {
    PlannedItem {
        claim_id: claim.id,
        uri: claim.uri,
        rev: claim.rev,
        kind: claim.kind,
        source_kind: claim.source_kind,
        directive_level: claim.directive_level,
        title: claim.title,
        cue,
        is_boot,
        is_diagnostic,
        score,
        estimated_tokens,
        reasons,
    }
}

/// Single shared condition, scope, status, and validity evaluator used by both `resolve` and `explain`.
pub fn evaluate_claim_match(
    claim: &Claim,
    ctx: &ResolveContext,
    event: &ResolveEvent,
    now: i64,
) -> (bool, Vec<String>, Vec<String>) {
    let (mut matched, mut missed) = (Vec::new(), Vec::new());
    if claim.status != ClaimStatus::Active {
        missed.push(format!("status={}", claim.status.as_str()));
    }
    if claim.valid_from_ms.is_some_and(|from| now < from) {
        missed.push("not_yet_valid".into());
    }
    if claim.valid_until_ms.is_some_and(|until| now > until) {
        missed.push("expired".into());
    }
    let mut record = |ok: bool, hit: String, miss: String| {
        if ok {
            matched.push(hit);
        } else {
            missed.push(miss);
        }
    };
    record(
        claim.scope.matches_request(&ctx.scope),
        "scope_match".into(),
        "scope_mismatch".into(),
    );

    let c: &Conditions = &claim.conditions;
    if !c.event_kinds.is_empty() {
        record(
            c.event_kinds.contains(&event.kind),
            format!("event={}", event.kind.as_str()),
            format!("event_mismatch({})", event.kind.as_str()),
        );
    }
    if !c.tools.is_empty() {
        record(
            any_eq_ci(&c.tools, event.tool_name.as_deref()),
            format!("tool={}", event.tool_name.as_deref().unwrap_or("")),
            "tool_mismatch".into(),
        );
    }
    if !c.command_families.is_empty() {
        record(
            any_eq_ci(&c.command_families, event.command_family.as_deref()),
            "command_family_match".into(),
            "command_family_mismatch".into(),
        );
    }
    if !c.error_codes.is_empty() {
        let text_hit = event.text.as_deref().is_some_and(|txt| {
            let lower = txt.to_ascii_lowercase();
            c.error_codes
                .iter()
                .any(|x| lower.contains(&x.to_ascii_lowercase()))
        });
        record(
            any_eq_ci(&c.error_codes, event.error_code.as_deref()) || text_hit,
            "error_code_match".into(),
            "error_code_mismatch".into(),
        );
    }
    if !c.environments.is_empty() {
        record(
            any_eq_ci(&c.environments, ctx.environment.as_deref()),
            "env_match".into(),
            "environment_mismatch".into(),
        );
    }
    if !c.path_globs.is_empty() {
        let hit = ctx
            .active_paths
            .iter()
            .any(|p| c.path_globs.iter().any(|g| glob_match(g, p)));
        record(hit, "path_glob_match".into(), "path_glob_mismatch".into());
    }
    if !c.keywords.is_empty() {
        let hay = event.text.as_deref().unwrap_or("").to_ascii_lowercase();
        let hit = c
            .keywords
            .iter()
            .find(|kw| !kw.is_empty() && hay.contains(&kw.to_ascii_lowercase()));
        match hit {
            Some(kw) => matched.push(format!("keyword={kw}")),
            None => missed.push("keyword_mismatch".into()),
        }
    }
    if c.always_boot && matches!(event.kind, EventKind::Boot | EventKind::PreCompact) {
        matched.push("always_boot".into());
    }
    (missed.is_empty(), matched, missed)
}

pub fn current_change_seq(conn: &Connection, namespace: &str) -> Result<u64> {
    let seq: i64 = conn.query_row(
        "SELECT COALESCE(MAX(change_seq), 0) FROM change_log WHERE namespace = ?1",
        params![namespace],
        |r| r.get(0),
    )?;
    Ok(seq as u64)
}

pub fn fetch_changes_since(
    conn: &Connection,
    namespace: &str,
    since_seq: u64,
    limit: usize,
) -> Result<(u64, bool, Vec<InvalidationEntry>)> {
    let current = current_change_seq(conn, namespace)?;
    if since_seq == 0 || since_seq >= current {
        return Ok((current, false, Vec::new()));
    }
    let min_seq: Option<i64> = conn
        .query_row(
            "SELECT MIN(change_seq) FROM change_log WHERE namespace = ?1",
            params![namespace],
            |r| r.get(0),
        )
        .ok()
        .flatten();
    if min_seq.is_some_and(|min_s| (since_seq as i64) + 1 < min_s) {
        return Ok((current, true, Vec::new()));
    }

    let mut stmt = conn.prepare_cached(
        "SELECT change_seq, claim_id, uri, rev, kind, directive_level
         FROM change_log WHERE namespace = ?1 AND change_seq > ?2
         ORDER BY change_seq ASC LIMIT ?3",
    )?;
    let rows = stmt
        .query_map(params![namespace, since_seq as i64, limit as i64], |r| {
            Ok(InvalidationEntry {
                change_seq: r.get::<_, i64>(0)? as u64,
                claim_id: r.get(1)?,
                uri: r.get(2)?,
                rev: r.get::<_, i64>(3)? as u64,
                kind: r.get(4)?,
                directive_level: DirectiveLevel::parse(&r.get::<_, String>(5)?),
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok((current, false, rows))
}

fn load_folded_map(conn: &Connection, ids: &[String]) -> Result<BTreeMap<String, String>> {
    let mut map = BTreeMap::new();
    if ids.is_empty() {
        return Ok(map);
    }
    let mut stmt = conn.prepare_cached(
        "SELECT dst_id FROM claim_edges WHERE src_id = ?1 AND relation = 'duplicate_of' LIMIT 1",
    )?;
    for id in ids {
        if let Ok(canonical) = stmt.query_row(params![id], |r| r.get::<_, String>(0)) {
            map.insert(id.clone(), canonical);
        }
    }
    Ok(map)
}

pub fn scan_embedding_scores(
    conn: &Connection,
    model_id: &str,
    namespace: &str,
    project: Option<&str>,
    uri_prefix: Option<&str>,
    exclude_boot: bool,
    query_vec: &[f32],
) -> Result<(Vec<(String, f32)>, f32)> {
    let mut scores: Vec<(String, f32)> = Vec::new();
    let mut stmt = conn.prepare_cached(
        "SELECT e.claim_id, e.scale, e.vec_i8
         FROM claim_embeddings e JOIN claims c ON c.id = e.claim_id
         WHERE e.model_id = ?1 AND c.namespace = ?2 AND c.status = 'active'
           AND (?3 = 0 OR c.always_boot = 0)
           AND (?4 IS NULL OR c.scope_project IS NULL OR c.scope_project = ?4)
           AND (?5 IS NULL OR c.uri LIKE ?5)",
    )?;
    let mut rows = stmt.query(params![
        model_id,
        namespace,
        i64::from(exclude_boot),
        project,
        uri_prefix
    ])?;
    while let Some(r) = rows.next()? {
        scores.push((
            r.get(0)?,
            cosine_i8(
                query_vec,
                r.get::<_, f64>(1)? as f32,
                &r.get::<_, Vec<u8>>(2)?,
            ),
        ));
    }
    scores.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let median = if scores.len() >= 5 {
        scores[scores.len() / 2].1.max(0.0)
    } else {
        0.0
    };
    Ok((scores, median))
}

fn has_specific_conditions(c: &Conditions) -> bool {
    !c.event_kinds.is_empty()
        || !c.path_globs.is_empty()
        || !c.tools.is_empty()
        || !c.command_families.is_empty()
        || !c.error_codes.is_empty()
        || !c.environments.is_empty()
        || !c.keywords.is_empty()
}

pub fn resolve_plan(
    conn: &Connection,
    raw_ctx: &ResolveContext,
    event: &ResolveEvent,
) -> Result<ContextPlan> {
    let now = now_ms();
    let mut ctx = raw_ctx.clone();
    ctx.scope = resolve_project_alias(conn, &raw_ctx.scope)?;
    let ns = &ctx.scope.namespace;
    let event_id = event
        .event_id
        .clone()
        .unwrap_or_else(|| uuid::Uuid::now_v7().to_string());
    let (change_seq, full_resync, invalidations) =
        fetch_changes_since(conn, ns, event.last_change_seq.unwrap_or(0), 128)?;

    let mut actions = Vec::new();
    if invalidations.iter().any(|inv| {
        matches!(inv.kind.as_str(), "revoke" | "purge" | "supersede")
            && inv.directive_level == DirectiveLevel::MandatoryBlock
    }) {
        actions.push(ContextAction::RebuildPrefix {
            reason: "high-authority directive changed".into(),
        });
    }

    let l0_budget = ctx
        .l0_token_budget
        .unwrap_or(DEFAULT_L0_TOKEN_BUDGET)
        .min(MAX_L0_TOKEN_BUDGET);
    let total_budget = ctx.total_token_budget.unwrap_or(DEFAULT_TOTAL_TOKEN_BUDGET);
    let max_items = ctx.max_items.unwrap_or(8);

    let (mut required, mut suggestions, mut seen_ids, mut used_tokens) =
        (Vec::new(), Vec::new(), BTreeSet::new(), 0usize);

    // 1. L0 static boot invariants (bounded, deterministic order for KV-cache stability).
    if matches!(event.kind, EventKind::Boot | EventKind::PreCompact) {
        let sql = format!(
            "SELECT {CLAIM_SELECT_COLS} FROM claims
             WHERE namespace = ?1 AND status = 'active' AND always_boot = 1
             ORDER BY priority ASC, id ASC LIMIT 64"
        );
        let mut l0_used = 0usize;
        for claim in query_claims(conn, &sql, params![ns])? {
            let (ok, reasons, _) = evaluate_claim_match(&claim, &ctx, event, now);
            let est = estimate_tokens(&claim.title) + estimate_tokens(&claim.cue) + 8;
            if !ok || l0_used + est > l0_budget {
                continue;
            }
            l0_used += est;
            used_tokens += est;
            seen_ids.insert(claim.id.clone());
            let cue = claim.cue.clone();
            required.push(planned_item(claim, cue, true, false, 1.0, est, reasons));
        }
    }

    // 2. Conditional active rules (and mandatory tool blocks).
    let cond_sql = format!(
        "SELECT {CLAIM_SELECT_COLS} FROM claims
         WHERE namespace = ?1 AND status = 'active' AND always_boot = 0
           AND (scope_project IS NULL OR scope_project = ?2)
         ORDER BY priority ASC, updated_at_ms DESC LIMIT 200"
    );
    let mut scored_candidates: Vec<(Claim, f32, Vec<String>, bool)> = Vec::new();
    let mut candidate_id_set = BTreeSet::new();

    for claim in query_claims(conn, &cond_sql, params![ns, ctx.scope.project.as_deref()])? {
        let c = &claim.conditions;
        if seen_ids.contains(&claim.id) || !has_specific_conditions(c) {
            continue;
        }
        let tool_bound = !c.tools.is_empty() || !c.command_families.is_empty();
        if (event.kind == EventKind::ToolCall
            && !c.event_kinds.contains(&EventKind::ToolCall)
            && !tool_bound)
            || (event.kind == EventKind::ToolResult
                && !c.event_kinds.contains(&EventKind::ToolResult)
                && c.error_codes.is_empty()
                && !tool_bound)
        {
            continue;
        }
        let (ok, reasons, _) = evaluate_claim_match(&claim, &ctx, event, now);
        if !ok {
            continue;
        }
        if event.kind == EventKind::ToolCall
            && claim.directive_level == DirectiveLevel::MandatoryBlock
            && claim.source_kind == SourceKind::UserExplicit
        {
            actions.push(ContextAction::BlockTool {
                claim_id: claim.id.clone(),
                reason: format!("{}: {}", claim.title, claim.cue),
            });
        }
        let is_req = claim.source_kind >= SourceKind::AuthorizedMaintainer
            || claim.directive_level == DirectiveLevel::MandatoryBlock;
        let score = rank_score(0.85, &claim);
        candidate_id_set.insert(claim.id.clone());
        scored_candidates.push((claim, score, reasons, is_req));
    }

    // 3. Scope-and-status-filtered FTS5 lexical candidates (skipped on Boot/ToolCall).
    let query_text = match event.kind {
        EventKind::Boot | EventKind::ToolCall => String::new(),
        EventKind::ToolResult => [
            event.tool_name.as_deref(),
            event.command_family.as_deref(),
            event.error_code.as_deref(),
            event.text.as_deref(),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" "),
        _ => event.text.clone().unwrap_or_default(),
    };

    let push_retrieved = |claim: Claim,
                          base: f32,
                          tag: String,
                          seen_cands: &mut BTreeSet<String>,
                          out: &mut Vec<(Claim, f32, Vec<String>, bool)>| {
        if seen_ids.contains(&claim.id)
            || seen_cands.contains(&claim.id)
            || (event.kind == EventKind::ToolResult && claim.kind != ClaimKind::Troubleshooting)
        {
            return false;
        }
        let (ok, mut reasons, _) = evaluate_claim_match(&claim, &ctx, event, now);
        if !ok {
            return false;
        }
        reasons.push(tag);
        let score = rank_score(base, &claim);
        let is_req = claim.source_kind == SourceKind::UserExplicit && claim.kind == ClaimKind::Rule;
        seen_cands.insert(claim.id.clone());
        out.push((claim, score, reasons, is_req));
        true
    };

    if let Some(fts_query) = build_fts_query(&query_text, 12) {
        let fts_sql = format!(
            "SELECT {CLAIM_SELECT_C}, bm25(claims_fts) AS rank
             FROM claims_fts JOIN claims c ON c.rowid = claims_fts.rowid
             WHERE claims_fts MATCH ?1 AND c.namespace = ?2 AND c.status = 'active'
               AND c.always_boot = 0
               AND (c.scope_project IS NULL OR c.scope_project = ?3)
             ORDER BY rank ASC LIMIT 40"
        );
        let mut stmt = conn.prepare_cached(&fts_sql)?;
        let rows = stmt
            .query_map(params![&fts_query, ns, ctx.scope.project.as_deref()], |r| {
                Ok((row_to_claim(r)?, r.get::<_, f64>(20)? as f32))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        let q_tokens = extract_search_tokens(&query_text);
        for (claim, bm25_raw) in rows {
            let mag = (-bm25_raw).max(0.0);
            let lex_score = mag / (mag + 4.0);
            if matches!(event.kind, EventKind::UserMessage | EventKind::ToolResult) {
                let hay = format!("{} {}", claim.title, claim.cue).to_ascii_lowercase();
                let hits = q_tokens
                    .iter()
                    .filter(|t| t.len() >= 2 && hay.contains(t.as_str()))
                    .count();
                if !((hits >= 2 && mag >= 2.5)
                    || (hits >= 1 && (mag >= 4.0 || q_tokens.len() <= 2)))
                {
                    continue;
                }
            }
            push_retrieved(
                claim,
                0.65 * lex_score,
                format!("fts_score={lex_score:.2}"),
                &mut candidate_id_set,
                &mut scored_candidates,
            );
        }
    }

    // 4. Optional i8 embedding rerank + independent semantic recall (model-versioned).
    if !matches!(event.kind, EventKind::Boot | EventKind::ToolCall)
        && let (Some(qvec), Some(model_id)) = (&event.query_embedding, &event.embedding_model)
    {
        let (ranked, median) = scan_embedding_scores(
            conn,
            model_id,
            ns,
            ctx.scope.project.as_deref(),
            None,
            true,
            qvec,
        )?;
        let score_map: BTreeMap<&str, f32> =
            ranked.iter().map(|(id, s)| (id.as_str(), *s)).collect();
        for (claim, score, reasons, _) in &mut scored_candidates {
            if let Some(&sim) = score_map.get(claim.id.as_str())
                && sim >= 0.35
            {
                *score = *score * 0.65 + sim * 0.35;
                reasons.push(format!("vec_sim={sim:.2}"));
            }
        }
        let floor = if median > 0.0 {
            0.54f32.max(median + 0.10)
        } else {
            0.54
        };
        let get_sql = format!("SELECT {CLAIM_SELECT_COLS} FROM claims WHERE id = ?1");
        let mut get_stmt = conn.prepare_cached(&get_sql)?;
        let mut added = 0usize;
        for (id, sim) in ranked {
            if sim < floor || added >= 6 {
                break;
            }
            if let Ok(claim) = get_stmt.query_row(params![&id], row_to_claim)
                && push_retrieved(
                    claim,
                    0.70 * sim,
                    format!("vec_recall={sim:.2}"),
                    &mut candidate_id_set,
                    &mut scored_candidates,
                )
            {
                added += 1;
            }
        }
    }

    // 5. Collapse display-folded duplicates into canonical claim IDs.
    let all_cand_ids: Vec<String> = scored_candidates
        .iter()
        .map(|(c, _, _, _)| c.id.clone())
        .collect();
    let folded_map = load_folded_map(conn, &all_cand_ids)?;
    scored_candidates.sort_by(|a, b| {
        b.3.cmp(&a.3)
            .then_with(|| b.1.total_cmp(&a.1))
            .then_with(|| a.0.id.cmp(&b.0.id))
    });

    let mut canonical_seen = BTreeSet::new();
    for (claim, score, reasons, is_req) in scored_candidates {
        if required.len() + suggestions.len() >= max_items {
            break;
        }
        let canonical = folded_map
            .get(&claim.id)
            .cloned()
            .unwrap_or_else(|| claim.id.clone());
        if !canonical_seen.insert(canonical) {
            continue;
        }
        let is_diag =
            event.kind == EventKind::ToolResult && claim.kind == ClaimKind::Troubleshooting;
        let cue = if is_diag {
            format!("Hypothesis (verify root cause): {}", claim.cue)
        } else {
            claim.cue.clone()
        };
        let est = estimate_tokens(&claim.title) + estimate_tokens(&cue) + 8;
        if used_tokens + est > total_budget
            && claim.directive_level != DirectiveLevel::MandatoryBlock
        {
            continue;
        }
        used_tokens += est;
        let item = planned_item(claim, cue, false, is_diag, score, est, reasons);
        if is_req {
            required.push(item);
        } else {
            suggestions.push(item);
        }
    }

    Ok(ContextPlan {
        event_id,
        change_seq,
        full_resync,
        required,
        suggestions,
        invalidations,
        actions,
    })
}

pub fn load_claim_relations(conn: &Connection, claim_id: &str) -> Result<Vec<(String, String)>> {
    Ok(conn
        .prepare_cached(
            "SELECT relation, dst_id FROM claim_edges WHERE src_id = ?1
             UNION ALL
             SELECT ('incoming:' || relation), src_id FROM claim_edges WHERE dst_id = ?1",
        )?
        .query_map(params![claim_id], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?)
}

pub fn explain_query(
    conn: &Connection,
    query: &str,
    raw_ctx: &ResolveContext,
    event_hint: Option<&ResolveEvent>,
) -> Result<CoreExplainReport> {
    let now = now_ms();
    let mut ctx = raw_ctx.clone();
    ctx.scope = resolve_project_alias(conn, &raw_ctx.scope)?;
    let ns = &ctx.scope.namespace;
    let change_seq = current_change_seq(conn, ns)?;
    let fallback_event = ResolveEvent {
        text: Some(query.to_string()),
        ..ResolveEvent::default()
    };
    let ev = event_hint.unwrap_or(&fallback_event);

    let (mut claims, mut seen) = (Vec::new(), BTreeSet::new());
    if let Some(fts) = build_fts_query(query, 12) {
        let sql = format!(
            "SELECT {CLAIM_SELECT_C} FROM claims_fts JOIN claims c ON c.rowid = claims_fts.rowid
             WHERE claims_fts MATCH ?1 AND c.namespace = ?2
               AND (c.scope_project IS NULL OR c.scope_project = ?3) LIMIT 25"
        );
        for c in query_claims(conn, &sql, params![&fts, ns, ctx.scope.project.as_deref()])? {
            if seen.insert(c.id.clone()) {
                claims.push(c);
            }
        }
    }

    if claims.len() < 10 && !query.trim().is_empty() {
        let like = format!("%{}%", query.trim());
        let sql = format!(
            "SELECT {CLAIM_SELECT_COLS} FROM claims
             WHERE namespace = ?1 AND (scope_project IS NULL OR scope_project = ?2)
               AND (uri LIKE ?3 OR title LIKE ?3 OR cue LIKE ?3)
             ORDER BY updated_at_ms DESC LIMIT 15"
        );
        for c in query_claims(conn, &sql, params![ns, ctx.scope.project.as_deref(), &like])? {
            if seen.insert(c.id.clone()) {
                claims.push(c);
            }
        }
    }

    let mut ev_stmt = conn.prepare_cached(
        "SELECT COUNT(*), COUNT(DISTINCT origin_id) FROM evidences WHERE claim_id = ?1",
    )?;

    let mut entries = Vec::with_capacity(claims.len());
    for claim in claims {
        if (claim.scope.project.is_some() && claim.scope.project != ctx.scope.project)
            || (claim.scope.user.is_some()
                && ctx.scope.user.is_some()
                && claim.scope.user != ctx.scope.user)
        {
            continue;
        }
        let (would_select, matched_reasons, missed_reasons) =
            evaluate_claim_match(&claim, &ctx, ev, now);
        let (evidence_count, independent_origin_count): (usize, usize) = ev_stmt
            .query_row(params![&claim.id], |r| {
                Ok((r.get::<_, i64>(0)? as usize, r.get::<_, i64>(1)? as usize))
            })
            .unwrap_or((0, 0));
        let relations = load_claim_relations(conn, &claim.id)?;
        entries.push(CoreExplainEntry {
            claim,
            would_select,
            matched_reasons,
            missed_reasons,
            evidence_count,
            independent_origin_count,
            relations,
        });
    }

    Ok(CoreExplainReport {
        query: query.to_string(),
        change_seq,
        entries,
    })
}
