use std::collections::{BTreeMap, BTreeSet};

use rusqlite::{Connection, OptionalExtension, Params, params};

use crate::{
    Claim, ClaimKind, ClaimStatus, Conditions, ContextAction, ContextPlan, CoreExplainEntry,
    CoreExplainReport, DEFAULT_L0_TOKEN_BUDGET, DEFAULT_TOTAL_TOKEN_BUDGET, DirectiveLevel,
    EventKind, InvalidationEntry, MAX_L0_TOKEN_BUDGET, PlannedItem, ResolveContext, ResolveEvent,
    Result, Scope, SourceKind, estimate_tokens,
    text::{build_fts_query, cosine_i8, extract_search_tokens, glob_match, now_ms},
};

fn scope_fields(s: &Scope) -> [&Option<String>; 3] {
    [&s.project, &s.workspace, &s.agent]
}

fn scope_specificity(s: &Scope) -> u8 {
    scope_fields(s).into_iter().filter(|f| f.is_some()).count() as u8
}

pub(crate) fn scope_is_wider_than(next: &Scope, other: &Scope) -> bool {
    next.namespace != other.namespace
        || scope_fields(next)
            .into_iter()
            .zip(scope_fields(other))
            .any(|(n, p)| {
                matches!((n, p), (None, Some(_))) || matches!((n, p), (Some(a), Some(b)) if a != b)
            })
}

fn scope_matches_request(claim: &Scope, req: &Scope) -> bool {
    claim.namespace == req.namespace
        && scope_fields(claim)
            .into_iter()
            .zip(scope_fields(req))
            .all(|(c, r)| c.as_ref().is_none_or(|v| r.as_deref() == Some(v.as_str())))
}

macro_rules! parse_enum {
    ($fn:ident, $ty:ident, $def:ident, $( $s:literal => $var:ident ),+ $(,)?) => {
        fn $fn(s: &str) -> $ty { match s { $( $s => $ty::$var, )+ _ => $ty::$def } }
    };
}
parse_enum!(parse_claim_kind, ClaimKind, Fact,
    "rule" => Rule, "preference" => Preference, "troubleshooting" => Troubleshooting,
    "decision" => Decision, "episode" => Episode,
);
parse_enum!(parse_claim_status, ClaimStatus, Archived,
    "active" => Active, "superseded" => Superseded, "conflicted" => Conflicted,
    "revoked" => Revoked, "purged" => Purged,
);
parse_enum!(parse_source_kind, SourceKind, AutonomousExtract,
    "untrusted_repo" => UntrustedRepo, "authorized_maintainer" => AuthorizedMaintainer,
    "user_explicit" => UserExplicit,
);
parse_enum!(parse_directive_level, DirectiveLevel, Normal, "mandatory_block" => MandatoryBlock);

pub const CLAIM_SELECT_COLS: &str = "id, key, scope_json, kind, status, source_kind, \
    directive_level, title, cue, body, conditions_json, priority, \
    valid_until_ms, rev, created_at_ms, updated_at_ms, created_by, updated_by";

pub const CLAIM_SELECT_C: &str = "c.id, c.key, c.scope_json, c.kind, c.status, c.source_kind, \
    c.directive_level, c.title, c.cue, c.body, c.conditions_json, c.priority, \
    c.valid_until_ms, c.rev, c.created_at_ms, c.updated_at_ms, c.created_by, c.updated_by";

pub fn row_to_claim(row: &rusqlite::Row<'_>) -> rusqlite::Result<Claim> {
    Ok(Claim {
        id: row.get(0)?,
        key: row.get(1)?,
        scope: serde_json::from_str(&row.get::<_, String>(2)?).unwrap_or_default(),
        kind: parse_claim_kind(&row.get::<_, String>(3)?),
        status: parse_claim_status(&row.get::<_, String>(4)?),
        source_kind: parse_source_kind(&row.get::<_, String>(5)?),
        directive_level: parse_directive_level(&row.get::<_, String>(6)?),
        title: row.get(7)?,
        cue: row.get(8)?,
        body: row.get(9)?,
        conditions: serde_json::from_str(&row.get::<_, String>(10)?).unwrap_or_default(),
        priority: row.get(11)?,
        valid_until_ms: row.get(12)?,
        rev: row.get::<_, i64>(13)? as u64,
        created_at_ms: row.get(14)?,
        updated_at_ms: row.get(15)?,
        created_by: row.get(16)?,
        updated_by: row.get(17)?,
    })
}

pub fn query_claims<P: Params>(conn: &Connection, sql: &str, p: P) -> Result<Vec<Claim>> {
    Ok(conn
        .prepare_cached(sql)?
        .query_map(p, row_to_claim)?
        .collect::<rusqlite::Result<Vec<_>>>()?)
}

pub fn query_claim_opt<P: Params>(conn: &Connection, sql: &str, p: P) -> Result<Option<Claim>> {
    Ok(conn
        .prepare_cached(sql)?
        .query_row(p, row_to_claim)
        .optional()?)
}

pub fn load_claim_by_id(conn: &Connection, id: &str) -> Result<Option<Claim>> {
    let sql = format!("SELECT {CLAIM_SELECT_COLS} FROM claims WHERE id = ?1");
    query_claim_opt(conn, &sql, params![id])
}

fn any_eq_ci(list: &[String], val: Option<&str>) -> bool {
    val.is_some_and(|v| list.iter().any(|x| x.eq_ignore_ascii_case(v)))
}

fn rank_score(base: f32, c: &Claim) -> f32 {
    base + f32::from(scope_specificity(&c.scope)) * 0.05
        + (100 - c.priority.clamp(0, 100)) as f32 * 0.002
}

fn planned(
    c: Claim,
    cue: String,
    is_boot: bool,
    is_diagnostic: bool,
    score: f32,
    estimated_tokens: usize,
    reasons: Vec<String>,
) -> PlannedItem {
    PlannedItem {
        claim_id: c.id,
        key: c.key,
        rev: c.rev,
        kind: c.kind,
        source_kind: c.source_kind,
        directive_level: c.directive_level,
        title: c.title,
        cue,
        is_boot,
        is_diagnostic,
        score,
        estimated_tokens,
        reasons,
    }
}

/// Shared condition, scope, status, and validity evaluator used by both `resolve` and `explain`.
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
    if claim.valid_until_ms.is_some_and(|u| now > u) {
        missed.push("expired".into());
    }
    let mut rec = |ok: bool, hit: String, miss: String| {
        if ok {
            matched.push(hit);
        } else {
            missed.push(miss);
        }
    };
    rec(
        scope_matches_request(&claim.scope, &ctx.scope),
        "scope_match".into(),
        "scope_mismatch".into(),
    );

    let c = &claim.conditions;
    if !c.event_kinds.is_empty() {
        rec(
            c.event_kinds.contains(&event.kind),
            format!("event={}", event.kind.as_str()),
            format!("event_mismatch({})", event.kind.as_str()),
        );
    }
    for (list, actual, hit, miss) in [
        (
            &c.tools,
            event.tool_name.as_deref(),
            format!("tool={}", event.tool_name.as_deref().unwrap_or("")),
            "tool_mismatch",
        ),
        (
            &c.command_families,
            event.command_family.as_deref(),
            "command_family_match".into(),
            "command_family_mismatch",
        ),
        (
            &c.environments,
            ctx.environment.as_deref(),
            "env_match".into(),
            "environment_mismatch",
        ),
    ] {
        if !list.is_empty() {
            rec(any_eq_ci(list, actual), hit, miss.into());
        }
    }
    if !c.error_codes.is_empty() {
        let lower = event.text.as_deref().unwrap_or("").to_ascii_lowercase();
        let text_hit = c
            .error_codes
            .iter()
            .any(|x| lower.contains(&x.to_ascii_lowercase()));
        rec(
            any_eq_ci(&c.error_codes, event.error_code.as_deref()) || text_hit,
            "error_code_match".into(),
            "error_code_mismatch".into(),
        );
    }
    if !c.path_globs.is_empty() {
        let hit = ctx
            .active_paths
            .iter()
            .any(|p| c.path_globs.iter().any(|g| glob_match(g, p)));
        rec(hit, "path_glob_match".into(), "path_glob_mismatch".into());
    }
    if c.always_boot && event.kind == EventKind::Boot {
        matched.push("always_boot".into());
    } else if !c.keywords.is_empty() {
        let hay = event.text.as_deref().unwrap_or("").to_ascii_lowercase();
        match c
            .keywords
            .iter()
            .find(|kw| !kw.is_empty() && hay.contains(&kw.to_ascii_lowercase()))
        {
            Some(kw) => matched.push(format!("keyword={kw}")),
            None => missed.push("keyword_mismatch".into()),
        }
    }
    (missed.is_empty(), matched, missed)
}

pub fn current_change_seq(conn: &Connection, namespace: &str) -> Result<u64> {
    Ok(conn.query_row(
        "SELECT COALESCE(MAX(change_seq), 0) FROM change_log WHERE namespace = ?1",
        params![namespace],
        |r| r.get::<_, i64>(0),
    )? as u64)
}

pub fn fetch_changes_since(
    conn: &Connection,
    namespace: &str,
    since_seq: u64,
    limit: usize,
) -> Result<(u64, Vec<InvalidationEntry>)> {
    let current = current_change_seq(conn, namespace)?;
    if since_seq == 0 || since_seq >= current {
        return Ok((current, Vec::new()));
    }
    let rows = conn
        .prepare_cached("SELECT change_seq, claim_id, key, rev, kind, directive_level FROM change_log WHERE namespace = ?1 AND change_seq > ?2 ORDER BY change_seq ASC LIMIT ?3")?
        .query_map(params![namespace, since_seq as i64, limit as i64], |r| {
            Ok(InvalidationEntry {
                change_seq: r.get::<_, i64>(0)? as u64,
                claim_id: r.get(1)?,
                key: r.get(2)?,
                rev: r.get::<_, i64>(3)? as u64,
                kind: r.get(4)?,
                directive_level: parse_directive_level(&r.get::<_, String>(5)?),
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok((current, rows))
}

pub fn scan_embedding_scores(
    conn: &Connection,
    model_id: &str,
    namespace: &str,
    project: Option<&str>,
    key_prefix: Option<&str>,
    exclude_boot: bool,
    query_vec: &[f32],
) -> Result<(Vec<(String, f32)>, f32)> {
    let mut scores: Vec<(String, f32)> = Vec::new();
    let mut stmt = conn.prepare_cached(
        "SELECT e.claim_id, e.scale, e.vec_i8 FROM claim_embeddings e JOIN claims c ON c.id = e.claim_id
         WHERE e.model_id = ?1 AND c.namespace = ?2 AND c.status = 'active' AND (?3 = 0 OR c.always_boot = 0)
           AND (?4 IS NULL OR c.scope_project IS NULL OR c.scope_project = ?4) AND (?5 IS NULL OR c.key LIKE ?5)",
    )?;
    let mut rows = stmt.query(params![
        model_id,
        namespace,
        i64::from(exclude_boot),
        project,
        key_prefix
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

fn conditional_claims(
    conn: &Connection,
    namespace: &str,
    project: Option<&str>,
) -> Result<Vec<Claim>> {
    let sql = format!(
        "SELECT {CLAIM_SELECT_COLS} FROM claims WHERE namespace = ?1 AND status = 'active' AND (?2 IS NULL OR scope_project IS NULL OR scope_project = ?2)
         AND (always_boot = 0 OR json_array_length(conditions_json, '$.keywords') > 0)
         ORDER BY priority ASC, updated_at_ms DESC LIMIT 200"
    );
    query_claims(conn, &sql, params![namespace, project])
}

pub fn is_tool_call_claim(c: &Conditions) -> bool {
    (c.event_kinds.contains(&EventKind::ToolCall)
        || !c.tools.is_empty()
        || !c.command_families.is_empty())
        && (c.event_kinds.is_empty() || c.event_kinds.contains(&EventKind::ToolCall))
}

pub fn active_tool_call_claims(conn: &Connection, namespace: &str) -> Result<Vec<Claim>> {
    let mut rules: Vec<Claim> = conditional_claims(conn, namespace, None)?
        .into_iter()
        .filter(|c| is_tool_call_claim(&c.conditions))
        .collect();
    rules.iter_mut().for_each(|c| c.body.clear());
    Ok(rules)
}

pub fn resolve_plan(
    conn: &Connection,
    ctx: &ResolveContext,
    event: &ResolveEvent,
    query_vec: Option<(&str, &[f32])>,
) -> Result<ContextPlan> {
    let (now, ns) = (now_ms(), &ctx.scope.namespace);
    let event_id = event
        .event_id
        .clone()
        .unwrap_or_else(|| uuid::Uuid::now_v7().to_string());
    let (change_seq, invalidations) =
        fetch_changes_since(conn, ns, event.last_change_seq.unwrap_or(0), 128)?;
    let l0_budget = ctx
        .l0_token_budget
        .unwrap_or(DEFAULT_L0_TOKEN_BUDGET)
        .min(MAX_L0_TOKEN_BUDGET);
    let total_budget = ctx.total_token_budget.unwrap_or(DEFAULT_TOTAL_TOKEN_BUDGET);
    let max_items = ctx.max_items.unwrap_or(8);
    let (mut actions, mut required, mut suggestions, mut used_tokens) =
        (Vec::new(), Vec::new(), Vec::new(), 0usize);

    if event.kind == EventKind::Boot {
        let sql = format!(
            "SELECT {CLAIM_SELECT_COLS} FROM claims WHERE namespace = ?1 AND status = 'active' AND always_boot = 1 ORDER BY priority ASC, id ASC LIMIT 64"
        );
        for claim in query_claims(conn, &sql, params![ns])? {
            let (ok, reasons, _) = evaluate_claim_match(&claim, ctx, event, now);
            let est = estimate_tokens(&claim.title) + estimate_tokens(&claim.cue) + 8;
            if ok && used_tokens + est <= l0_budget {
                used_tokens += est;
                let cue = claim.cue.clone();
                required.push(planned(claim, cue, true, false, 1.0, est, reasons));
            }
        }
    }

    let (mut cands, mut cand_ids) = (Vec::new(), BTreeSet::new());
    for claim in conditional_claims(conn, ns, ctx.scope.project.as_deref())? {
        let c = &claim.conditions;
        let tool_bound = !c.tools.is_empty() || !c.command_families.is_empty();
        if *c == Conditions::default()
            || (event.kind == EventKind::Boot && c.always_boot)
            || (event.kind == EventKind::ToolCall && !is_tool_call_claim(c))
            || (event.kind == EventKind::ToolResult
                && !c.event_kinds.contains(&EventKind::ToolResult)
                && c.error_codes.is_empty()
                && !tool_bound)
        {
            continue;
        }
        let (ok, reasons, _) = evaluate_claim_match(&claim, ctx, event, now);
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
        cand_ids.insert(claim.id.clone());
        cands.push((claim, score, reasons, is_req));
    }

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
    let push_cand = |claim: Claim,
                     base: f32,
                     tag: String,
                     ids: &mut BTreeSet<String>,
                     out: &mut Vec<(Claim, f32, Vec<String>, bool)>| {
        if ids.contains(&claim.id)
            || (event.kind == EventKind::ToolResult && claim.kind != ClaimKind::Troubleshooting)
        {
            return false;
        }
        let (ok, mut reasons, _) = evaluate_claim_match(&claim, ctx, event, now);
        if !ok {
            return false;
        }
        reasons.push(tag);
        let score = rank_score(base, &claim);
        let is_req = claim.source_kind == SourceKind::UserExplicit && claim.kind == ClaimKind::Rule;
        ids.insert(claim.id.clone());
        out.push((claim, score, reasons, is_req));
        true
    };

    if let Some(fts_query) = build_fts_query(&query_text, 12) {
        let fts_sql = format!(
            "SELECT {CLAIM_SELECT_C}, bm25(claims_fts) AS rank FROM claims_fts JOIN claims c ON c.rowid = claims_fts.rowid WHERE claims_fts MATCH ?1 AND c.namespace = ?2 AND c.status = 'active' AND c.always_boot = 0 AND (c.scope_project IS NULL OR c.scope_project = ?3) ORDER BY rank ASC LIMIT 40"
        );
        let rows = conn
            .prepare_cached(&fts_sql)?
            .query_map(params![&fts_query, ns, ctx.scope.project.as_deref()], |r| {
                Ok((row_to_claim(r)?, r.get::<_, f64>(18)? as f32))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let q_tokens = extract_search_tokens(&query_text);
        for (claim, bm25_raw) in rows {
            let mag = (-bm25_raw).max(0.0);
            let lex = mag / (mag + 4.0);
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
            push_cand(
                claim,
                0.65 * lex,
                format!("fts_score={lex:.2}"),
                &mut cand_ids,
                &mut cands,
            );
        }
    }

    if !matches!(event.kind, EventKind::Boot | EventKind::ToolCall)
        && let Some((model_id, qvec)) = query_vec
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
        for (claim, score, reasons, _) in &mut cands {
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
        let mut added = 0usize;
        for (id, sim) in ranked {
            if sim < floor || added >= 6 {
                break;
            }
            if let Some(claim) = load_claim_by_id(conn, &id)?
                && push_cand(
                    claim,
                    0.70 * sim,
                    format!("vec_recall={sim:.2}"),
                    &mut cand_ids,
                    &mut cands,
                )
            {
                added += 1;
            }
        }
    }

    cands.sort_by(|a, b| {
        b.3.cmp(&a.3)
            .then_with(|| b.1.total_cmp(&a.1))
            .then_with(|| a.0.id.cmp(&b.0.id))
    });
    for (claim, score, reasons, is_req) in cands {
        if required.len() + suggestions.len() >= max_items {
            break;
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
        let item = planned(claim, cue, false, is_diag, score, est, reasons);
        if is_req {
            required.push(item);
        } else {
            suggestions.push(item);
        }
    }
    let tool_rules = (event.last_change_seq != Some(change_seq))
        .then(|| active_tool_call_claims(conn, ns))
        .transpose()?;
    Ok(ContextPlan {
        event_id,
        change_seq,
        required,
        suggestions,
        invalidations,
        actions,
        tool_rules,
    })
}

pub fn load_claim_relations(conn: &Connection, claim_id: &str) -> Result<Vec<(String, String)>> {
    Ok(conn
        .prepare_cached("SELECT relation, dst_id FROM claim_edges WHERE src_id = ?1 UNION ALL SELECT ('incoming:' || relation), src_id FROM claim_edges WHERE dst_id = ?1")?
        .query_map(params![claim_id], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?)
}

pub fn explain_query(
    conn: &Connection,
    query: &str,
    ctx: &ResolveContext,
    query_vec: Option<(&str, &[f32])>,
) -> Result<CoreExplainReport> {
    let (now, ns) = (now_ms(), &ctx.scope.namespace);
    let ev = ResolveEvent {
        text: Some(query.into()),
        ..ResolveEvent::default()
    };
    let mut claims = Vec::new();
    if let Some(fts) = build_fts_query(query, 12) {
        let sql = format!(
            "SELECT {CLAIM_SELECT_C} FROM claims_fts JOIN claims c ON c.rowid = claims_fts.rowid WHERE claims_fts MATCH ?1 AND c.namespace = ?2 AND (c.scope_project IS NULL OR c.scope_project = ?3) LIMIT 25"
        );
        claims.extend(query_claims(
            conn,
            &sql,
            params![&fts, ns, ctx.scope.project.as_deref()],
        )?);
    }
    if claims.len() < 10 && !query.trim().is_empty() {
        let like = format!("%{}%", query.trim());
        let sql = format!(
            "SELECT {CLAIM_SELECT_COLS} FROM claims WHERE namespace = ?1 AND (scope_project IS NULL OR scope_project = ?2) AND (key LIKE ?3 OR title LIKE ?3 OR cue LIKE ?3) ORDER BY updated_at_ms DESC LIMIT 15"
        );
        claims.extend(query_claims(
            conn,
            &sql,
            params![ns, ctx.scope.project.as_deref(), &like],
        )?);
    }
    let plan = resolve_plan(conn, ctx, &ev, query_vec)?;
    let selected: BTreeSet<_> = plan
        .required
        .iter()
        .chain(&plan.suggestions)
        .map(|item| &item.claim_id)
        .collect();
    for id in &selected {
        if !claims.iter().any(|c| &c.id == *id)
            && let Some(claim) = load_claim_by_id(conn, id)?
        {
            claims.push(claim);
        }
    }
    let mut entries = Vec::with_capacity(claims.len());
    let mut seen = BTreeSet::new();
    for claim in claims.into_iter().filter(|c| seen.insert(c.id.clone())) {
        let (eligible, matched_reasons, mut missed_reasons) =
            evaluate_claim_match(&claim, ctx, &ev, now);
        let would_select = selected.contains(&claim.id);
        if eligible && !would_select {
            missed_reasons.push("not_in_resolve_plan".into());
        }
        let relations = load_claim_relations(conn, &claim.id)?;
        entries.push(CoreExplainEntry {
            claim,
            would_select,
            matched_reasons,
            missed_reasons,
            relations,
        });
    }
    Ok(CoreExplainReport {
        query: query.into(),
        change_seq: plan.change_seq,
        entries,
    })
}
