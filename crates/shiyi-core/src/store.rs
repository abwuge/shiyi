use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    path::Path,
    sync::{Arc, Mutex},
};

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use uuid::Uuid;

use crate::{
    ActorRole, BatchProposalRequest, BatchProposalResult, Claim, ClaimDetail, ClaimDraft,
    ClaimStatus, ContextPlan, CoreError, CoreExplainReport, DEFAULT_NAMESPACE,
    DEFAULT_UNDO_RETENTION_DAYS, DirectiveLevel, Embedder, EventKind, MaintainReport,
    ProposalInput, ProposalOp, ProposalOutcome, ProposalVerdict, ResolveContext, ResolveEvent,
    Result, SourceKind, UndoBatchResult, UndoConflict, redact_secrets,
    retrieve::{
        CLAIM_SELECT_C, CLAIM_SELECT_COLS, current_change_seq, explain_query, load_claim_by_id,
        load_claim_relations, query_claims, resolve_plan, row_to_claim, scan_embedding_scores,
        scope_is_wider_than,
    },
    schema::init_schema,
    text::{
        build_fts_query, build_fts_text, claim_embedding_text, now_ms, quantize_i8, sha256_hex,
    },
};

struct AuditCtx<'a> {
    batch_id: &'a str,
    actor_role: ActorRole,
    actor_id: &'a str,
    reason: &'a str,
    now: i64,
}

pub struct MemoryEngine {
    conn: Mutex<Connection>,
    embedder: Option<Arc<dyn Embedder>>,
}

impl MemoryEngine {
    fn from_conn(conn: Connection) -> Result<Self> {
        init_schema(&conn)?;
        Ok(Self {
            conn: Mutex::new(conn),
            embedder: None,
        })
    }

    pub fn open<P: AsRef<Path>>(path: P) -> Result<Self> {
        let path = path.as_ref();
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            let _ = std::fs::create_dir_all(parent);
        }
        Self::from_conn(Connection::open(path)?)
    }

    pub fn open_in_memory() -> Result<Self> {
        Self::from_conn(Connection::open_in_memory()?)
    }

    pub fn with_embedder(mut self, embedder: Arc<dyn Embedder>) -> Self {
        self.embedder = Some(embedder);
        self
    }

    pub fn with_reader<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        f(&self.conn.lock().unwrap_or_else(|e| e.into_inner()))
    }

    fn with_writer_tx<T>(
        &self,
        f: impl FnOnce(&rusqlite::Transaction<'_>, i64) -> Result<T>,
    ) -> Result<T> {
        let mut conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let res = f(&tx, now_ms())?;
        tx.commit()?;
        Ok(res)
    }

    fn embed_query(&self, text: &str) -> Option<(String, Vec<f32>)> {
        let emb = self.embedder.as_ref()?;
        (!text.trim().is_empty())
            .then(|| emb.embed(text).ok().filter(|v| !v.is_empty()))
            .flatten()
            .map(|v| (emb.model_id().to_string(), v))
    }

    pub fn resolve(&self, ctx: &ResolveContext, event: &ResolveEvent) -> Result<ContextPlan> {
        let query_vec = (!matches!(event.kind, EventKind::Boot | EventKind::ToolCall))
            .then(|| event.text.as_deref().and_then(|t| self.embed_query(t)))
            .flatten();
        self.with_reader(|conn| {
            resolve_plan(
                conn,
                ctx,
                event,
                query_vec.as_ref().map(|(m, v)| (m.as_str(), v.as_slice())),
            )
        })
    }

    pub fn explain(
        &self,
        query: &str,
        ctx: &ResolveContext,
        event_hint: Option<&ResolveEvent>,
    ) -> Result<CoreExplainReport> {
        self.with_reader(|conn| explain_query(conn, query, ctx, event_hint))
    }

    pub fn search(
        &self,
        namespace: &str,
        project: Option<&str>,
        key_prefix: Option<&str>,
        query: &str,
        limit: usize,
    ) -> Result<Vec<Claim>> {
        let query_vec = self.embed_query(query);
        self.with_reader(|conn| {
            let cap = limit.clamp(1, 100);
            let fetch = (cap * 2).max(20) as i64;
            let prefix = key_prefix.filter(|p| !p.is_empty()).map(|p| format!("{p}%"));
            if query.trim().is_empty() {
                let sql = format!("SELECT {CLAIM_SELECT_COLS} FROM claims WHERE namespace = ?1 AND status = 'active' AND (?2 IS NULL OR scope_project IS NULL OR scope_project = ?2) AND (?3 IS NULL OR key LIKE ?3) ORDER BY priority ASC, updated_at_ms DESC LIMIT ?4");
                return query_claims(conn, &sql, params![namespace, project, prefix.as_deref(), cap as i64]);
            }
            let (mut by_id, mut rrf): (BTreeMap<String, Claim>, BTreeMap<String, f32>) = Default::default();
            if let Some(fts) = build_fts_query(query, 12) {
                let sql = format!("SELECT {CLAIM_SELECT_C} FROM claims_fts JOIN claims c ON c.rowid = claims_fts.rowid WHERE claims_fts MATCH ?1 AND c.namespace = ?2 AND c.status = 'active' AND (?3 IS NULL OR c.scope_project IS NULL OR c.scope_project = ?3) AND (?4 IS NULL OR c.key LIKE ?4) ORDER BY bm25(claims_fts) ASC LIMIT ?5");
                for (rank, c) in query_claims(conn, &sql, params![&fts, namespace, project, prefix.as_deref(), fetch])?.into_iter().enumerate() {
                    *rrf.entry(c.id.clone()).or_default() += 1.0 / (60.0 + rank as f32);
                    by_id.insert(c.id.clone(), c);
                }
            }
            if let Some((model_id, qvec)) = &query_vec {
                let (ranked, median) = scan_embedding_scores(conn, model_id, namespace, project, prefix.as_deref(), false, qvec)?;
                let floor = if median > 0.0 { 0.45f32.max(median + 0.06) } else { 0.45 };
                for (rank, (id, sim)) in ranked
                    .into_iter()
                    .filter(|(_, s)| *s >= floor)
                    .take(fetch as usize)
                    .enumerate()
                {
                    *rrf.entry(id.clone()).or_default() += 1.0 / (60.0 + rank as f32) + sim * 0.001;
                    if !by_id.contains_key(&id)
                        && let Some(c) = load_claim_by_id(conn, &id)?
                    {
                        by_id.insert(id, c);
                    }
                }
            }
            let mut scored: Vec<_> = rrf.into_iter().collect();
            scored.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            Ok(scored.into_iter().take(cap).filter_map(|(id, _)| by_id.remove(&id)).collect())
        })
    }

    pub fn backfill_embeddings(&self, batch_size: usize) -> Result<usize> {
        let Some(emb) = &self.embedder else {
            return Ok(0);
        };
        let (model_id, batch_cap, mut total) = (
            emb.model_id().to_string(),
            batch_size.clamp(1, 64) as i64,
            0,
        );
        loop {
            let missing: Vec<(String, String)> = self.with_reader(|conn| {
                let mut stmt = conn.prepare_cached("SELECT c.id, c.title, c.cue, c.body FROM claims c WHERE c.status = 'active' AND NOT EXISTS (SELECT 1 FROM claim_embeddings e WHERE e.claim_id = c.id AND e.model_id = ?1) ORDER BY c.updated_at_ms DESC LIMIT ?2")?;
                Ok(stmt.query_map(params![&model_id, batch_cap], |r| {
                    Ok((r.get(0)?, claim_embedding_text(&r.get::<_, String>(1)?, &r.get::<_, String>(2)?, &r.get::<_, String>(3)?)))
                })?.collect::<rusqlite::Result<Vec<_>>>()?)
            })?;
            if missing.is_empty() {
                break;
            }
            let texts: Vec<_> = missing.iter().map(|(_, t)| t.clone()).collect();
            let vecs = emb.embed_batch(&texts)?;
            if vecs.len() != missing.len() {
                return Err(CoreError::Validation(
                    "embedding batch size mismatch".into(),
                ));
            }
            let written = self.with_writer_tx(|tx, _| {
                let mut n = 0usize;
                for ((id, _), vec) in missing.iter().zip(&vecs) {
                    n += usize::from(store_embedding_row(tx, id, &model_id, vec)?);
                }
                Ok(n)
            })?;
            total += written;
            if written == 0 {
                break;
            }
        }
        Ok(total)
    }

    pub fn get_claim(&self, id_or_key: &str, namespace: &str) -> Result<ClaimDetail> {
        self.with_reader(|conn| {
            let claim = load_claim_by_id_or_key(conn, id_or_key, namespace)?
                .ok_or_else(|| CoreError::NotFound(id_or_key.into()))?;
            let relations = load_claim_relations(conn, &claim.id)?;
            Ok(ClaimDetail { claim, relations })
        })
    }

    pub fn submit_batch(&self, req: &BatchProposalRequest) -> Result<BatchProposalResult> {
        self.with_writer_tx(|tx, now| {
            let batch_id = Uuid::now_v7().to_string();
            let mut outcomes = Vec::with_capacity(req.proposals.len());
            for prop in &req.proposals {
                let actx = AuditCtx {
                    batch_id: &batch_id,
                    actor_role: req.actor_role,
                    actor_id: &req.actor_id,
                    reason: &prop.reason,
                    now,
                };
                outcomes.push(apply_proposal(
                    tx,
                    &req.namespace,
                    &actx,
                    prop,
                    self.embedder.as_deref(),
                )?);
            }
            Ok(BatchProposalResult {
                batch_id,
                change_seq: current_change_seq(tx, &req.namespace)?,
                outcomes,
            })
        })
    }

    pub fn undo_batch(
        &self,
        batch_id: &str,
        actor_id: &str,
        reason: &str,
    ) -> Result<UndoBatchResult> {
        self.with_writer_tx(|tx, now| {
            let entries: Vec<(String, Option<i64>, i64, Option<String>)> = tx
                .prepare("SELECT claim_id, before_rev, after_rev, before_json FROM audit_log WHERE batch_id = ?1 ORDER BY seq DESC")?
                .query_map(params![batch_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            if entries.is_empty() {
                return Err(CoreError::NotFound(format!("batch {batch_id}")));
            }
            let undo_batch_id = Uuid::now_v7().to_string();
            let actx = AuditCtx { batch_id: &undo_batch_id, actor_role: ActorRole::User, actor_id, reason, now };
            let (mut reverted, mut conflicts, mut namespace) =
                (Vec::new(), Vec::new(), DEFAULT_NAMESPACE.to_string());
            for (claim_id, before_rev, after_rev, before_json) in entries {
                let Some(current) = load_claim_by_id(tx, &claim_id)? else {
                    continue;
                };
                namespace = current.scope.namespace.clone();
                let mut err = None;
                let mut restored = if current.status == ClaimStatus::Purged {
                    err = Some("claim was permanently purged");
                    None
                } else if current.rev != after_rev as u64 {
                    err = Some("modified after batch; subsequent edit preserved");
                    None
                } else if let Some(prev) = before_json {
                    Some(serde_json::from_str::<Claim>(&prev)?)
                } else if before_rev.is_none() {
                    let mut archived = current.clone();
                    archived.status = ClaimStatus::Archived;
                    Some(archived)
                } else {
                    err = Some("snapshot pruned past retention window");
                    None
                };
                if let Some(reason) = err {
                    conflicts.push(UndoConflict {
                        claim_id,
                        expected_rev: after_rev as u64,
                        current_rev: current.rev,
                        reason: reason.into(),
                    });
                    continue;
                }
                let restored = restored.as_mut().unwrap();
                (restored.rev, restored.updated_at_ms, restored.updated_by) =
                    (current.rev + 1, now, actor_id.into());
                upsert_claim_row(tx, restored)?;
                record_mutation(tx, &actx, "undo", Some(&current), restored, false)?;
                reverted.push(restored.id.clone());
            }
            Ok(UndoBatchResult {
                batch_id: batch_id.into(), undo_batch_id,
                change_seq: current_change_seq(tx, &namespace)?,
                reverted_claim_ids: reverted, conflicts,
            })
        })
    }

    pub fn transition_status(
        &self,
        claim_id: &str,
        status: ClaimStatus,
        actor_role: ActorRole,
        actor_id: &str,
        reason: &str,
    ) -> Result<(Claim, u64)> {
        self.with_writer_tx(|tx, now| {
            let current = load_claim_by_id(tx, claim_id)?
                .ok_or_else(|| CoreError::NotFound(claim_id.into()))?;
            if actor_role == ActorRole::Organizer
                && (status == ClaimStatus::Purged
                    || current.source_kind == SourceKind::UserExplicit)
            {
                return Err(CoreError::PermissionDenied(
                    "organizer lacks permission for this transition".into(),
                ));
            }
            let batch_id = Uuid::now_v7().to_string();
            let actx = AuditCtx {
                batch_id: &batch_id,
                actor_role,
                actor_id,
                reason,
                now,
            };
            let updated = apply_status_transition(tx, &actx, &current, status)?;
            Ok((
                updated.clone(),
                current_change_seq(tx, &updated.scope.namespace)?,
            ))
        })
    }

    pub fn maintain(&self, undo_retention_days: Option<u64>) -> Result<MaintainReport> {
        let retention_ms =
            (undo_retention_days.unwrap_or(DEFAULT_UNDO_RETENTION_DAYS) * 86_400_000) as i64;
        self.with_writer_tx(|tx, now| {
            Ok(MaintainReport {
                archived_episodes: tx.execute("UPDATE claims SET status = 'archived', rev = rev + 1, updated_at_ms = ?1 WHERE status = 'active' AND kind = 'episode' AND source_kind = 'autonomous_extract' AND always_boot = 0 AND priority >= 50 AND updated_at_ms < ?2", params![now, now - 45 * 86_400_000])?,
                pruned_audit_snapshots: tx.execute("UPDATE audit_log SET before_json = NULL, after_json = NULL WHERE created_at_ms < ?1 AND (before_json IS NOT NULL OR after_json IS NOT NULL)", params![now - retention_ms])?,
            })
        })
    }
}

fn load_claim_by_id_or_key(
    conn: &Connection,
    id_or_key: &str,
    namespace: &str,
) -> Result<Option<Claim>> {
    if let Some(c) = load_claim_by_id(conn, id_or_key)? {
        return Ok(Some(c));
    }
    let sql = format!(
        "SELECT {CLAIM_SELECT_COLS} FROM claims WHERE namespace = ?1 AND key = ?2 ORDER BY CASE status WHEN 'active' THEN 0 ELSE 1 END, rev DESC LIMIT 1"
    );
    Ok(conn
        .prepare_cached(&sql)?
        .query_row(params![namespace, id_or_key], row_to_claim)
        .optional()?)
}

fn check_draft_governance(
    actor_role: ActorRole,
    draft: &ClaimDraft,
) -> std::result::Result<(), String> {
    if draft.title.trim().is_empty() || draft.cue.trim().is_empty() {
        return Err("title and cue must be non-empty".into());
    }
    if draft.source_kind == SourceKind::UntrustedRepo {
        if draft.scope.project.is_none() && draft.scope.workspace.is_none() {
            return Err("untrusted repository source cannot write into global scope".into());
        }
        if draft.conditions.always_boot || draft.directive_level == DirectiveLevel::MandatoryBlock {
            return Err(
                "untrusted repository source cannot set always_boot or mandatory_block".into(),
            );
        }
    }
    if draft.directive_level == DirectiveLevel::MandatoryBlock
        && (draft.source_kind != SourceKind::UserExplicit || actor_role == ActorRole::Organizer)
    {
        return Err("mandatory_block requires user_explicit provenance".into());
    }
    if actor_role == ActorRole::Organizer && draft.source_kind == SourceKind::UserExplicit {
        return Err("organizer cannot mint user_explicit claims".into());
    }
    Ok(())
}

fn apply_status_transition(
    tx: &Connection,
    actx: &AuditCtx<'_>,
    current: &Claim,
    status: ClaimStatus,
) -> Result<Claim> {
    let mut next = current.clone();
    (next.status, next.rev, next.updated_at_ms, next.updated_by) =
        (status, current.rev + 1, actx.now, actx.actor_id.into());
    if status == ClaimStatus::Superseded {
        next.valid_until_ms = Some(actx.now);
    }
    let purged = status == ClaimStatus::Purged;
    if purged {
        (next.title, next.cue, next.body, next.conditions) = (
            "[purged]".into(),
            String::new(),
            String::new(),
            Default::default(),
        );
    }
    upsert_claim_row(tx, &next)?;
    if purged {
        for sql in [
            "DELETE FROM claim_embeddings WHERE claim_id = ?1",
            "DELETE FROM claim_edges WHERE src_id = ?1 OR dst_id = ?1",
            "UPDATE audit_log SET before_json = NULL, after_json = NULL WHERE claim_id = ?1",
        ] {
            tx.execute(sql, params![&current.id])?;
        }
    }
    let op = if purged { "purge" } else { status.as_str() };
    record_mutation(tx, actx, op, Some(current), &next, purged)?;
    Ok(next)
}

fn load_editable(
    tx: &Connection,
    claim_id: &str,
    expected_rev: Option<u64>,
    role: ActorRole,
) -> Result<std::result::Result<Claim, (&'static str, Option<Claim>)>> {
    let Some(c) = load_claim_by_id(tx, claim_id)? else {
        return Ok(Err(("claim not found", None)));
    };
    if let Some(expected) = expected_rev
        && c.rev != expected
    {
        return Err(CoreError::RevConflict {
            expected,
            current: c.rev,
        });
    }
    if role == ActorRole::Organizer && c.source_kind == SourceKind::UserExplicit {
        return Ok(Err((
            "organizer cannot modify user_explicit claims",
            Some(c),
        )));
    }
    Ok(Ok(c))
}

fn persist_new_claim(
    tx: &Connection,
    actx: &AuditCtx<'_>,
    claim: &Claim,
    embedder: Option<&dyn Embedder>,
    op_kind: &str,
) -> Result<()> {
    upsert_claim_row(tx, claim)?;
    maybe_store_embedding(tx, claim, embedder)?;
    record_mutation(tx, actx, op_kind, None, claim, false)
}

fn supersede_existing(
    tx: &Connection,
    actx: &AuditCtx<'_>,
    old: &Claim,
    new_claim: &Claim,
    embedder: Option<&dyn Embedder>,
) -> Result<()> {
    apply_status_transition(tx, actx, old, ClaimStatus::Superseded)?;
    persist_new_claim(tx, actx, new_claim, embedder, "create")?;
    add_edge(tx, &new_claim.id, &old.id, "supersedes", actx.now)
}

fn apply_proposal(
    tx: &Connection,
    namespace: &str,
    actx: &AuditCtx<'_>,
    prop: &ProposalInput,
    embedder: Option<&dyn Embedder>,
) -> Result<ProposalOutcome> {
    let proposal_id = Uuid::now_v7().to_string();
    let finish = |verdict, reason: String, claim_id, rev| {
        Ok(ProposalOutcome {
            proposal_id: proposal_id.clone(),
            verdict,
            reason,
            claim_id,
            rev,
        })
    };
    let accept = |reason: String, c: &Claim| {
        finish(
            ProposalVerdict::Accepted,
            reason,
            Some(c.id.clone()),
            Some(c.rev),
        )
    };
    let reject = |msg: &str, c: Option<&Claim>| {
        finish(
            ProposalVerdict::Rejected,
            msg.into(),
            c.map(|x| x.id.clone()),
            c.map(|x| x.rev),
        )
    };

    match &prop.op {
        ProposalOp::Create { draft } => {
            if let Err(msg) = check_draft_governance(actx.actor_role, draft) {
                return reject(&msg, None);
            }
            let claim = build_claim_from_draft(namespace, draft, actx.actor_id, actx.now);
            let hash = compute_content_hash(&claim);
            if let Ok((existing_id, rev)) = tx.query_row(
                "SELECT id, rev FROM claims WHERE namespace = ?1 AND content_hash = ?2
                   AND status = 'active' AND COALESCE(scope_project, '') = COALESCE(?3, '') LIMIT 1",
                params![&claim.scope.namespace, &hash, claim.scope.project.as_deref()],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)),
            ) {
                return finish(ProposalVerdict::Accepted, "merged into identical active claim".into(), Some(existing_id), Some(rev as u64));
            }
            if let Some(existing) = find_active_conflict(tx, &claim)? {
                if claim.source_kind < existing.source_kind {
                    let mut conflicted = claim;
                    conflicted.status = ClaimStatus::Conflicted;
                    persist_new_claim(tx, actx, &conflicted, None, "conflict")?;
                    add_edge(tx, &conflicted.id, &existing.id, "conflicts_with", actx.now)?;
                    return finish(
                        ProposalVerdict::Deferred,
                        format!("conflicts with higher-authority claim {}", existing.id),
                        Some(conflicted.id),
                        Some(conflicted.rev),
                    );
                }
                supersede_existing(tx, actx, &existing, &claim, embedder)?;
                return accept(format!("superseded claim {}", existing.id), &claim);
            }
            persist_new_claim(tx, actx, &claim, embedder, "create")?;
            accept("created".into(), &claim)
        }
        ProposalOp::Update {
            claim_id,
            expected_rev,
            title,
            cue,
            body,
            scope,
            conditions,
            directive_level,
            priority,
            valid_until_ms,
        } => {
            let current = match load_editable(tx, claim_id, *expected_rev, actx.actor_role)? {
                Ok(c) => c,
                Err((msg, c)) => return reject(msg, c.as_ref()),
            };
            if actx.actor_role == ActorRole::Organizer {
                if scope
                    .as_ref()
                    .is_some_and(|s| scope_is_wider_than(s, &current.scope))
                {
                    return reject("organizer cannot widen claim scope", Some(&current));
                }
                if directive_level.is_some_and(|d| d > current.directive_level) {
                    return reject("organizer cannot elevate directive_level", Some(&current));
                }
            }
            if *directive_level == Some(DirectiveLevel::MandatoryBlock)
                && current.source_kind != SourceKind::UserExplicit
            {
                return reject(
                    "mandatory_block requires user_explicit provenance",
                    Some(&current),
                );
            }
            let mut next = current.clone();
            if let Some(t) = title {
                next.title = redact_secrets(t);
            }
            if let Some(c) = cue {
                next.cue = redact_secrets(c);
            }
            if let Some(b) = body {
                next.body = redact_secrets(b);
            }
            if let Some(s) = scope {
                next.scope = s.clone();
            }
            if let Some(cond) = conditions {
                next.conditions = cond.clone();
            }
            if let Some(dl) = directive_level {
                next.directive_level = *dl;
            }
            if let Some(p) = priority {
                next.priority = *p;
            }
            if let Some(vu) = valid_until_ms {
                next.valid_until_ms = Some(*vu);
            }
            (next.rev, next.updated_at_ms, next.updated_by) =
                (current.rev + 1, actx.now, actx.actor_id.into());
            upsert_claim_row(tx, &next)?;
            maybe_store_embedding(tx, &next, embedder)?;
            record_mutation(tx, actx, "update", Some(&current), &next, false)?;
            accept("updated".into(), &next)
        }
        ProposalOp::Supersede {
            old_claim_id,
            expected_rev,
            draft,
        } => {
            let old = match load_editable(tx, old_claim_id, *expected_rev, actx.actor_role)? {
                Ok(c) => c,
                Err((msg, c)) => return reject(msg, c.as_ref()),
            };
            if let Err(msg) = check_draft_governance(actx.actor_role, draft) {
                return reject(&msg, None);
            }
            if draft.source_kind < old.source_kind {
                return reject("cannot supersede higher-authority claim", Some(&old));
            }
            let claim = build_claim_from_draft(namespace, draft, actx.actor_id, actx.now);
            supersede_existing(tx, actx, &old, &claim, embedder)?;
            accept("superseded".into(), &claim)
        }
        ProposalOp::Archive {
            claim_id,
            expected_rev,
        }
        | ProposalOp::Revoke {
            claim_id,
            expected_rev,
        } => {
            let status = if matches!(prop.op, ProposalOp::Archive { .. }) {
                ClaimStatus::Archived
            } else {
                ClaimStatus::Revoked
            };
            let current = match load_editable(tx, claim_id, *expected_rev, actx.actor_role)? {
                Ok(c) => c,
                Err((msg, c)) => return reject(msg, c.as_ref()),
            };
            let next = apply_status_transition(tx, actx, &current, status)?;
            accept(status.as_str().into(), &next)
        }
        ProposalOp::Link {
            src_claim_id,
            dst_claim_id,
            relation,
        } => {
            if relation == "supersedes" && reaches_supersedes(tx, dst_claim_id, src_claim_id)? {
                return Err(CoreError::CycleDetected);
            }
            add_edge(tx, src_claim_id, dst_claim_id, relation, actx.now)?;
            finish(
                ProposalVerdict::Accepted,
                "linked".into(),
                Some(src_claim_id.clone()),
                None,
            )
        }
    }
}

fn add_edge(tx: &Connection, src: &str, dst: &str, rel: &str, now: i64) -> Result<()> {
    tx.execute(
        "INSERT OR IGNORE INTO claim_edges(src_id, dst_id, relation, created_at_ms) VALUES (?1, ?2, ?3, ?4)",
        params![src, dst, rel, now],
    )?;
    Ok(())
}

fn slugify_title(title: &str) -> String {
    let (mut out, mut dash) = (String::new(), false);
    for ch in title.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            dash = false;
        } else if !out.is_empty() && !dash {
            out.push('-');
            dash = true;
        }
        if out.len() >= 48 {
            break;
        }
    }
    out.trim_end_matches('-').into()
}

fn build_claim_from_draft(namespace: &str, draft: &ClaimDraft, actor_id: &str, now: i64) -> Claim {
    let id = Uuid::now_v7().to_string();
    let mut scope = draft.scope.clone();
    if scope.namespace.is_empty() {
        scope.namespace = namespace.into();
    }
    let key = draft
        .key
        .as_deref()
        .map(|k| k.trim().trim_matches('/').to_string())
        .filter(|k| !k.is_empty())
        .unwrap_or_else(|| {
            let slug = slugify_title(&draft.title);
            format!(
                "{}/{}",
                draft.kind.as_str(),
                if slug.is_empty() { &id[..8] } else { &slug }
            )
        });
    Claim {
        id,
        key,
        scope,
        kind: draft.kind,
        status: ClaimStatus::Active,
        source_kind: draft.source_kind,
        directive_level: draft.directive_level,
        title: redact_secrets(draft.title.trim()),
        cue: redact_secrets(draft.cue.trim()),
        body: redact_secrets(&draft.body),
        conditions: draft.conditions.clone(),
        priority: draft.priority,
        valid_until_ms: draft.valid_until_ms,
        rev: 1,
        created_at_ms: now,
        updated_at_ms: now,
        created_by: actor_id.into(),
        updated_by: actor_id.into(),
    }
}

fn compute_content_hash(c: &Claim) -> String {
    sha256_hex(&format!(
        "{}|{}|{}|{}|{}",
        c.scope.namespace,
        c.kind.as_str(),
        c.title.to_ascii_lowercase(),
        c.cue.to_ascii_lowercase(),
        c.body.to_ascii_lowercase()
    ))
}

fn find_active_conflict(tx: &Connection, claim: &Claim) -> Result<Option<Claim>> {
    let sql = format!(
        "SELECT {CLAIM_SELECT_COLS} FROM claims WHERE namespace = ?1 AND key = ?2 AND status = 'active' AND COALESCE(scope_project, '') = COALESCE(?3, '') LIMIT 1"
    );
    Ok(tx
        .prepare_cached(&sql)?
        .query_row(
            params![
                &claim.scope.namespace,
                &claim.key,
                claim.scope.project.as_deref()
            ],
            row_to_claim,
        )
        .optional()?)
}

fn upsert_claim_row(tx: &Connection, c: &Claim) -> Result<()> {
    let (scope_json, cond_json, content_hash) = (
        serde_json::to_string(&c.scope)?,
        serde_json::to_string(&c.conditions)?,
        compute_content_hash(c),
    );
    let fts_text = if c.status == ClaimStatus::Purged {
        String::new()
    } else {
        build_fts_text(&c.title, &c.cue, &c.body, &c.conditions.keywords)
    };
    tx.execute(
        "INSERT INTO claims(
            id, namespace, key, scope_json, scope_project, scope_workspace, scope_agent,
            kind, status, source_kind, directive_level, title, cue, body, conditions_json,
            always_boot, content_hash, priority, valid_until_ms, rev,
            created_at_ms, updated_at_ms, created_by, updated_by, fts_text
        ) VALUES (
            ?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22,?23,?24,?25
        ) ON CONFLICT(id) DO UPDATE SET
            scope_json=excluded.scope_json, scope_project=excluded.scope_project,
            scope_workspace=excluded.scope_workspace, scope_agent=excluded.scope_agent,
            status=excluded.status, directive_level=excluded.directive_level,
            title=excluded.title, cue=excluded.cue, body=excluded.body,
            conditions_json=excluded.conditions_json, always_boot=excluded.always_boot,
            content_hash=excluded.content_hash, priority=excluded.priority,
            valid_until_ms=excluded.valid_until_ms, rev=excluded.rev,
            updated_at_ms=excluded.updated_at_ms, updated_by=excluded.updated_by,
            fts_text=excluded.fts_text",
        params![
            &c.id,
            &c.scope.namespace,
            &c.key,
            &scope_json,
            c.scope.project.as_deref(),
            c.scope.workspace.as_deref(),
            c.scope.agent.as_deref(),
            c.kind.as_str(),
            c.status.as_str(),
            c.source_kind.as_str(),
            c.directive_level.as_str(),
            &c.title,
            &c.cue,
            &c.body,
            &cond_json,
            i64::from(c.conditions.always_boot),
            &content_hash,
            c.priority,
            c.valid_until_ms,
            c.rev as i64,
            c.created_at_ms,
            c.updated_at_ms,
            &c.created_by,
            &c.updated_by,
            &fts_text
        ],
    )?;
    Ok(())
}

fn store_embedding_row(
    tx: &Connection,
    claim_id: &str,
    model_id: &str,
    vec: &[f32],
) -> Result<bool> {
    if vec.is_empty() {
        return Ok(false);
    }
    let (scale, bytes) = quantize_i8(vec);
    tx.execute(
        "INSERT OR REPLACE INTO claim_embeddings(claim_id, model_id, dims, scale, vec_i8) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![claim_id, model_id, vec.len() as i64, f64::from(scale), bytes],
    )?;
    Ok(true)
}

fn maybe_store_embedding(tx: &Connection, claim: &Claim, emb: Option<&dyn Embedder>) -> Result<()> {
    if let Some(e) = emb
        && let Ok(vec) = e.embed(&claim_embedding_text(&claim.title, &claim.cue, &claim.body))
    {
        let _ = store_embedding_row(tx, &claim.id, e.model_id(), &vec)?;
    }
    Ok(())
}

fn reaches_supersedes(tx: &Connection, start: &str, target: &str) -> Result<bool> {
    let (mut visited, mut queue) = (BTreeSet::new(), VecDeque::from([start.to_string()]));
    let mut stmt = tx.prepare_cached(
        "SELECT dst_id FROM claim_edges WHERE src_id = ?1 AND relation = 'supersedes'",
    )?;
    while let Some(cur) = queue.pop_front() {
        if cur == target {
            return Ok(true);
        }
        if visited.insert(cur.clone()) {
            queue.extend(
                stmt.query_map(params![cur], |r| r.get::<_, String>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?,
            );
        }
    }
    Ok(false)
}

fn record_mutation(
    tx: &Connection,
    actx: &AuditCtx<'_>,
    op_kind: &str,
    before: Option<&Claim>,
    after: &Claim,
    redact_snapshots: bool,
) -> Result<()> {
    let before_json = (!redact_snapshots)
        .then(|| before.map(serde_json::to_string).transpose())
        .transpose()?
        .flatten();
    let after_json = (!redact_snapshots)
        .then(|| serde_json::to_string(after))
        .transpose()?;
    tx.execute(
        "INSERT INTO audit_log(batch_id, op_kind, claim_id, actor_role, actor_id, reason, before_rev, after_rev, before_json, after_json, created_at_ms) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)",
        params![
            actx.batch_id, op_kind, &after.id, actx.actor_role.as_str(), actx.actor_id, actx.reason,
            before.map(|c| c.rev as i64), after.rev as i64, before_json.as_deref(), after_json.as_deref(), actx.now
        ],
    )?;
    let ch_kind = if redact_snapshots { "purged" } else { op_kind };
    tx.execute(
        "INSERT INTO change_log(namespace, claim_id, key, rev, kind, directive_level, created_at_ms) VALUES (?1,?2,?3,?4,?5,?6,?7)",
        params![&after.scope.namespace, &after.id, &after.key, after.rev as i64, ch_kind, after.directive_level.as_str(), actx.now],
    )?;
    Ok(())
}
