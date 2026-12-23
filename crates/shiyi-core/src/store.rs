use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

use rusqlite::{Connection, OpenFlags, TransactionBehavior, params};
use uuid::Uuid;

use crate::{
    retrieve::{
        CLAIM_SELECT_C, CLAIM_SELECT_COLS, current_change_seq, explain_query, fetch_changes_since,
        resolve_plan, resolve_project_alias, row_to_claim, scan_embedding_scores,
    },
    schema::{configure_connection, init_schema},
    text::{
        build_fts_query, build_fts_text, claim_embedding_text, now_ms, quantize_i8, redact_secrets,
        sha256_hex,
    },
    types::{
        ActorRole, BatchProposalRequest, BatchProposalResult, ChangesResponse, Claim, ClaimDetail,
        ClaimDraft, ClaimStatus, ClaimSummary, ContextPlan, CoreError, CoreExplainReport,
        DEFAULT_UNDO_RETENTION_DAYS, DirectiveLevel, Embedder, EventKind, Evidence, EvidenceInput,
        MaintainReport, ProposalInput, ProposalOp, ProposalOutcome, ProposalVerdict,
        ResolveContext, ResolveEvent, Result, Scope, SourceKind, UndoBatchResult, UndoConflict,
    },
};

const READ_POOL_SIZE: usize = 4;

struct AuditCtx<'a> {
    batch_id: &'a str,
    actor_role: ActorRole,
    actor_id: &'a str,
    reason: &'a str,
    now: i64,
}

pub struct MemoryEngine {
    writer: Mutex<Connection>,
    readers: Vec<Mutex<Connection>>,
    rr: AtomicUsize,
    embedder: Option<Arc<dyn Embedder>>,
}

impl MemoryEngine {
    pub fn open<P: AsRef<Path>>(path: P) -> Result<Self> {
        let path = path.as_ref();
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            let _ = std::fs::create_dir_all(parent);
        }
        let writer = Connection::open(path)?;
        init_schema(&writer)?;

        let mut readers = Vec::with_capacity(READ_POOL_SIZE);
        for _ in 0..READ_POOL_SIZE {
            let conn = Connection::open_with_flags(
                path,
                OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )?;
            configure_connection(&conn, true)?;
            readers.push(Mutex::new(conn));
        }
        Ok(Self {
            writer: Mutex::new(writer),
            readers,
            rr: AtomicUsize::new(0),
            embedder: None,
        })
    }

    pub fn open_in_memory() -> Result<Self> {
        let writer = Connection::open_in_memory()?;
        init_schema(&writer)?;
        Ok(Self {
            writer: Mutex::new(writer),
            readers: Vec::new(),
            rr: AtomicUsize::new(0),
            embedder: None,
        })
    }

    pub fn with_embedder(mut self, embedder: Arc<dyn Embedder>) -> Self {
        self.embedder = Some(embedder);
        self
    }

    fn with_reader<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        if self.readers.is_empty() {
            f(&self.writer.lock().unwrap_or_else(|e| e.into_inner()))
        } else {
            let idx = self.rr.fetch_add(1, Ordering::Relaxed) % self.readers.len();
            f(&self.readers[idx].lock().unwrap_or_else(|e| e.into_inner()))
        }
    }

    pub fn resolve(&self, ctx: &ResolveContext, event: &ResolveEvent) -> Result<ContextPlan> {
        let mut ev = event.clone();
        if ev.query_embedding.is_none()
            && !matches!(ev.kind, EventKind::Boot | EventKind::ToolCall)
            && let (Some(emb), Some(text)) = (&self.embedder, &ev.text)
            && !text.trim().is_empty()
            && let Ok(vec) = emb.embed(text)
        {
            ev.query_embedding = Some(vec);
            ev.embedding_model = Some(emb.model_id().to_string());
        }
        self.with_reader(|conn| resolve_plan(conn, ctx, &ev))
    }

    pub fn explain(
        &self,
        query: &str,
        ctx: &ResolveContext,
        event_hint: Option<&ResolveEvent>,
    ) -> Result<CoreExplainReport> {
        self.with_reader(|conn| explain_query(conn, query, ctx, event_hint))
    }

    pub fn changes_since(
        &self,
        namespace: &str,
        since_seq: u64,
        limit: usize,
    ) -> Result<ChangesResponse> {
        self.with_reader(|conn| {
            let (current_seq, full_resync, entries) =
                fetch_changes_since(conn, namespace, since_seq, limit)?;
            Ok(ChangesResponse {
                current_seq,
                full_resync,
                entries,
            })
        })
    }

    pub fn search(
        &self,
        namespace: &str,
        project: Option<&str>,
        uri_prefix: Option<&str>,
        query: &str,
        limit: usize,
    ) -> Result<Vec<Claim>> {
        let query_vec = if !query.trim().is_empty() {
            self.embedder.as_ref().and_then(|e| {
                e.embed(query)
                    .ok()
                    .filter(|v| !v.is_empty())
                    .map(|v| (e.model_id().to_string(), v))
            })
        } else {
            None
        };
        self.with_reader(|conn| {
            let cap = limit.clamp(1, 100);
            let fetch_cap = (cap * 2).max(20) as i64;
            let prefix_like = uri_prefix
                .filter(|p| !p.is_empty())
                .map(|p| format!("{p}%"));
            let resolved_proj = project
                .map(|p| {
                    resolve_project_alias(
                        conn,
                        &Scope {
                            namespace: namespace.to_string(),
                            project: Some(p.to_string()),
                            ..Scope::default()
                        },
                    )
                })
                .transpose()?
                .and_then(|s| s.project);
            if query.trim().is_empty() {
                let sql = format!(
                    "SELECT {CLAIM_SELECT_COLS} FROM claims
                     WHERE namespace = ?1 AND status = 'active'
                       AND (?2 IS NULL OR scope_project IS NULL OR scope_project = ?2)
                       AND (?3 IS NULL OR uri LIKE ?3)
                     ORDER BY priority ASC, updated_at_ms DESC LIMIT ?4"
                );
                let mut stmt = conn.prepare_cached(&sql)?;
                return Ok(stmt
                    .query_map(
                        params![
                            namespace,
                            resolved_proj.as_deref(),
                            prefix_like.as_deref(),
                            cap as i64
                        ],
                        row_to_claim,
                    )?
                    .collect::<rusqlite::Result<Vec<_>>>()?);
            }

            let mut by_id: BTreeMap<String, Claim> = BTreeMap::new();
            let mut rrf: BTreeMap<String, f32> = BTreeMap::new();
            if let Some(fts) = build_fts_query(query, 12) {
                let sql = format!(
                    "SELECT {CLAIM_SELECT_C} FROM claims_fts JOIN claims c ON c.rowid = claims_fts.rowid
                     WHERE claims_fts MATCH ?1 AND c.namespace = ?2 AND c.status = 'active'
                       AND (?3 IS NULL OR c.scope_project IS NULL OR c.scope_project = ?3)
                       AND (?4 IS NULL OR c.uri LIKE ?4)
                     ORDER BY bm25(claims_fts) ASC LIMIT ?5"
                );
                let mut stmt = conn.prepare_cached(&sql)?;
                let rows = stmt
                    .query_map(
                        params![
                            &fts,
                            namespace,
                            resolved_proj.as_deref(),
                            prefix_like.as_deref(),
                            fetch_cap
                        ],
                        row_to_claim,
                    )?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                for (rank, c) in rows.into_iter().enumerate() {
                    *rrf.entry(c.id.clone()).or_default() += 1.0 / (60.0 + rank as f32);
                    by_id.insert(c.id.clone(), c);
                }
            }
            if let Some((model_id, qvec)) = &query_vec {
                let (ranked, median) = scan_embedding_scores(
                    conn,
                    model_id,
                    namespace,
                    resolved_proj.as_deref(),
                    prefix_like.as_deref(),
                    false,
                    qvec,
                )?;
                let floor = if median > 0.0 {
                    0.45f32.max(median + 0.06)
                } else {
                    0.45
                };
                let get_sql = format!("SELECT {CLAIM_SELECT_COLS} FROM claims WHERE id = ?1");
                let mut get_stmt = conn.prepare_cached(&get_sql)?;
                for (rank, (id, sim)) in ranked
                    .into_iter()
                    .filter(|(_, s)| *s >= floor)
                    .take(fetch_cap as usize)
                    .enumerate()
                {
                    *rrf.entry(id.clone()).or_default() +=
                        1.0 / (60.0 + rank as f32) + sim * 0.001;
                    if !by_id.contains_key(&id)
                        && let Ok(c) = get_stmt.query_row(params![&id], row_to_claim)
                    {
                        by_id.insert(id, c);
                    }
                }
            }
            let mut scored: Vec<(String, f32)> = rrf.into_iter().collect();
            scored.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            Ok(scored
                .into_iter()
                .take(cap)
                .filter_map(|(id, _)| by_id.remove(&id))
                .collect())
        })
    }

    pub fn backfill_embeddings(&self, batch_size: usize) -> Result<usize> {
        let Some(emb) = &self.embedder else {
            return Ok(0);
        };
        let model_id = emb.model_id().to_string();
        let batch_cap = batch_size.clamp(1, 64) as i64;
        let mut total = 0usize;
        loop {
            let missing: Vec<(String, String)> = self.with_reader(|conn| {
                let mut stmt = conn.prepare_cached(
                    "SELECT c.id, c.title, c.cue, c.body FROM claims c
                     WHERE c.status = 'active'
                       AND NOT EXISTS (
                           SELECT 1 FROM claim_embeddings e
                           WHERE e.claim_id = c.id AND e.model_id = ?1
                       )
                     ORDER BY c.updated_at_ms DESC LIMIT ?2",
                )?;
                let rows = stmt
                    .query_map(params![&model_id, batch_cap], |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            claim_embedding_text(
                                &r.get::<_, String>(1)?,
                                &r.get::<_, String>(2)?,
                                &r.get::<_, String>(3)?,
                            ),
                        ))
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok(rows)
            })?;
            if missing.is_empty() {
                break;
            }
            let texts: Vec<String> = missing.iter().map(|(_, t)| t.clone()).collect();
            let vecs = emb.embed_batch(&texts)?;
            if vecs.len() != missing.len() {
                return Err(CoreError::Validation(
                    "embedding batch size mismatch".into(),
                ));
            }
            let mut conn = self.writer.lock().unwrap_or_else(|e| e.into_inner());
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let mut written = 0usize;
            for ((id, _), vec) in missing.iter().zip(vecs.iter()) {
                if store_embedding_row(&tx, id, &model_id, vec)? {
                    written += 1;
                }
            }
            tx.commit()?;
            total += written;
            if written == 0 {
                break;
            }
        }
        Ok(total)
    }

    pub fn get_claim(&self, id_or_uri: &str, namespace: &str) -> Result<ClaimDetail> {
        self.with_reader(|conn| {
            let claim = load_claim_by_id_or_uri(conn, id_or_uri, namespace)?
                .ok_or_else(|| CoreError::NotFound(id_or_uri.to_string()))?;
            let aliases = conn
                .prepare_cached(
                    "SELECT alias_uri FROM claim_aliases WHERE claim_id = ?1 ORDER BY alias_uri",
                )?
                .query_map(params![&claim.id], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let child_prefix = format!("{}/%", claim.uri.trim_end_matches('/'));
            let children = conn
                .prepare_cached(
                    "SELECT id, uri, title, cue, priority FROM claims
                     WHERE namespace = ?1 AND status = 'active' AND uri LIKE ?2
                     ORDER BY priority ASC, uri ASC LIMIT 50",
                )?
                .query_map(params![&claim.scope.namespace, &child_prefix], |r| {
                    Ok(ClaimSummary {
                        id: r.get(0)?,
                        uri: r.get(1)?,
                        title: r.get(2)?,
                        cue: r.get(3)?,
                        priority: r.get(4)?,
                    })
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let mut ev_stmt = conn.prepare_cached(
                "SELECT id, namespace, claim_id, source_kind, origin_id, derived_from_id, summary, observed_at_ms, created_by
                 FROM evidences WHERE claim_id = ?1 ORDER BY observed_at_ms DESC",
            )?;
            let evidences = ev_stmt
                .query_map(params![&claim.id], |r| {
                    Ok(Evidence {
                        id: r.get(0)?, namespace: r.get(1)?, claim_id: r.get(2)?,
                        source_kind: SourceKind::parse(&r.get::<_, String>(3)?),
                        origin_id: r.get(4)?, derived_from_id: r.get(5)?,
                        summary: r.get(6)?, observed_at_ms: r.get(7)?, created_by: r.get(8)?,
                    })
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let relations = conn
                .prepare_cached(
                    "SELECT relation, dst_id FROM claim_edges WHERE src_id = ?1
                     UNION ALL
                     SELECT ('incoming:' || relation), src_id FROM claim_edges WHERE dst_id = ?1",
                )?
                .query_map(params![&claim.id], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(ClaimDetail {
                claim,
                aliases,
                children,
                evidences,
                relations,
            })
        })
    }

    pub fn register_project_alias(
        &self,
        namespace: &str,
        alias: &str,
        project_id: &str,
    ) -> Result<()> {
        let conn = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        conn.execute(
            "INSERT INTO project_aliases(namespace, alias, project_id) VALUES (?1, ?2, ?3)
             ON CONFLICT(namespace, alias) DO UPDATE SET project_id = excluded.project_id",
            params![namespace, alias, project_id],
        )?;
        Ok(())
    }

    pub fn submit_batch(&self, req: &BatchProposalRequest) -> Result<BatchProposalResult> {
        let mut conn = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        let now = now_ms();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

        if let Some(key) = &req.idempotency_key
            && let Ok(json) = tx.query_row(
                "SELECT response_json FROM idempotency_keys WHERE idem_key = ?1 AND expires_at_ms > ?2",
                params![key, now],
                |r| r.get::<_, String>(0),
            )
        {
            return Ok(serde_json::from_str(&json)?);
        }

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
                &tx,
                &req.namespace,
                &actx,
                prop,
                self.embedder.as_deref(),
            )?);
        }

        let change_seq = current_change_seq(&tx, &req.namespace)?;
        let result = BatchProposalResult {
            batch_id,
            change_seq,
            outcomes,
        };
        if let Some(key) = &req.idempotency_key {
            let payload = serde_json::to_string(&result)?;
            tx.execute(
                "INSERT OR REPLACE INTO idempotency_keys(idem_key, response_json, expires_at_ms)
                 VALUES (?1, ?2, ?3)",
                params![key, payload, now + 24 * 3600 * 1000],
            )?;
        }
        tx.commit()?;
        Ok(result)
    }

    pub fn undo_batch(
        &self,
        batch_id: &str,
        actor_id: &str,
        reason: &str,
    ) -> Result<UndoBatchResult> {
        let mut conn = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        let now = now_ms();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let entries: Vec<(String, Option<i64>, i64, Option<String>)> = {
            let mut stmt = tx.prepare(
                "SELECT claim_id, before_rev, after_rev, before_json
                 FROM audit_log WHERE batch_id = ?1 ORDER BY seq DESC",
            )?;
            stmt.query_map(params![batch_id], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?
        };
        if entries.is_empty() {
            return Err(CoreError::NotFound(format!("batch {batch_id}")));
        }

        let undo_batch_id = Uuid::now_v7().to_string();
        let actx = AuditCtx {
            batch_id: &undo_batch_id,
            actor_role: ActorRole::User,
            actor_id,
            reason,
            now,
        };
        let mut reverted = Vec::new();
        let mut conflicts = Vec::new();
        let mut namespace = crate::types::DEFAULT_NAMESPACE.to_string();

        for (claim_id, before_rev, after_rev, before_json) in entries {
            let Some(current) = load_claim_by_id(&tx, &claim_id)? else {
                continue;
            };
            namespace = current.scope.namespace.clone();
            if current.status == ClaimStatus::Purged {
                conflicts.push(UndoConflict {
                    claim_id,
                    expected_rev: after_rev as u64,
                    current_rev: current.rev,
                    reason: "claim was permanently purged".to_string(),
                });
                continue;
            }
            if current.rev != after_rev as u64 {
                conflicts.push(UndoConflict {
                    claim_id,
                    expected_rev: after_rev as u64,
                    current_rev: current.rev,
                    reason: "modified after batch; subsequent edit preserved".to_string(),
                });
                continue;
            }
            let restored = match before_json {
                Some(prev_json) => {
                    let mut prev: Claim = serde_json::from_str(&prev_json)?;
                    prev.rev = current.rev + 1;
                    prev.updated_at_ms = now;
                    prev.updated_by = actor_id.to_string();
                    prev
                }
                None if before_rev.is_none() => {
                    let mut archived = current.clone();
                    archived.status = ClaimStatus::Archived;
                    archived.rev = current.rev + 1;
                    archived.updated_at_ms = now;
                    archived.updated_by = actor_id.to_string();
                    archived
                }
                None => {
                    conflicts.push(UndoConflict {
                        claim_id,
                        expected_rev: after_rev as u64,
                        current_rev: current.rev,
                        reason: "snapshot pruned past retention window".to_string(),
                    });
                    continue;
                }
            };
            upsert_claim_row(&tx, &restored)?;
            record_audit(&tx, &actx, "undo", Some(&current), &restored)?;
            record_change(&tx, &restored, "undo", now)?;
            reverted.push(restored.id);
        }

        let change_seq = current_change_seq(&tx, &namespace)?;
        tx.commit()?;
        Ok(UndoBatchResult {
            batch_id: batch_id.to_string(),
            undo_batch_id,
            change_seq,
            reverted_claim_ids: reverted,
            conflicts,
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
        let mut conn = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        let now = now_ms();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let current = load_claim_by_id(&tx, claim_id)?
            .ok_or_else(|| CoreError::NotFound(claim_id.to_string()))?;

        if actor_role == ActorRole::Organizer
            && (status == ClaimStatus::Purged || current.source_kind == SourceKind::UserExplicit)
        {
            return Err(CoreError::PermissionDenied(
                "organizer lacks permission for this transition".to_string(),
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
        let updated = apply_status_transition(&tx, &actx, &current, status)?;
        let seq = current_change_seq(&tx, &updated.scope.namespace)?;
        tx.commit()?;
        Ok((updated, seq))
    }

    pub fn maintain(&self, undo_retention_days: Option<u64>) -> Result<MaintainReport> {
        let mut conn = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        let now = now_ms();
        let retention_ms =
            (undo_retention_days.unwrap_or(DEFAULT_UNDO_RETENTION_DAYS) * 86_400 * 1000) as i64;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

        let expired_proposals = tx.execute(
            "UPDATE proposals SET verdict = 'expired'
             WHERE verdict = 'deferred' AND expires_at_ms IS NOT NULL AND expires_at_ms <= ?1",
            params![now],
        )?;
        let archived_episodes = tx.execute(
            "UPDATE claims SET status = 'archived', rev = rev + 1, updated_at_ms = ?1
             WHERE status = 'active' AND kind = 'episode' AND source_kind = 'autonomous_extract'
               AND always_boot = 0 AND priority >= 50 AND updated_at_ms < ?2",
            params![now, now - 45 * 86_400 * 1000],
        )?;
        let pruned_audit_snapshots = tx.execute(
            "UPDATE audit_log SET before_json = NULL, after_json = NULL
             WHERE created_at_ms < ?1 AND (before_json IS NOT NULL OR after_json IS NOT NULL)",
            params![now - retention_ms],
        )?;
        let pruned_idempotency_keys = tx.execute(
            "DELETE FROM idempotency_keys WHERE expires_at_ms <= ?1",
            params![now],
        )?;
        tx.commit()?;
        Ok(MaintainReport {
            expired_proposals,
            archived_episodes,
            pruned_audit_snapshots,
            pruned_idempotency_keys,
        })
    }

    pub fn export_snapshot<P: AsRef<Path>>(&self, dest: P) -> Result<()> {
        let conn = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        let path_str = dest
            .as_ref()
            .to_str()
            .ok_or_else(|| CoreError::Validation("invalid snapshot path".to_string()))?;
        conn.execute_batch(&format!("VACUUM INTO '{}';", path_str.replace('\'', "''")))?;
        Ok(())
    }
}

fn load_claim_by_id(conn: &Connection, id: &str) -> Result<Option<Claim>> {
    let sql = format!("SELECT {CLAIM_SELECT_COLS} FROM claims WHERE id = ?1");
    let mut stmt = conn.prepare_cached(&sql)?;
    match stmt.query_row(params![id], row_to_claim) {
        Ok(c) => Ok(Some(c)),
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn load_claim_by_id_or_uri(
    conn: &Connection,
    id_or_uri: &str,
    namespace: &str,
) -> Result<Option<Claim>> {
    if let Some(c) = load_claim_by_id(conn, id_or_uri)? {
        return Ok(Some(c));
    }
    let sql = format!(
        "SELECT {CLAIM_SELECT_COLS} FROM claims WHERE namespace = ?1 AND uri = ?2
         ORDER BY CASE status WHEN 'active' THEN 0 ELSE 1 END, rev DESC LIMIT 1"
    );
    let mut stmt = conn.prepare_cached(&sql)?;
    match stmt.query_row(params![namespace, id_or_uri], row_to_claim) {
        Ok(c) => Ok(Some(c)),
        Err(rusqlite::Error::QueryReturnedNoRows) => {
            let aliased: Option<String> = conn
                .query_row(
                    "SELECT claim_id FROM claim_aliases WHERE namespace = ?1 AND alias_uri = ?2",
                    params![namespace, id_or_uri],
                    |r| r.get(0),
                )
                .ok();
            match aliased {
                Some(cid) => load_claim_by_id(conn, &cid),
                None => Ok(None),
            }
        }
        Err(e) => Err(e.into()),
    }
}

fn check_draft_governance(
    actor_role: ActorRole,
    draft: &ClaimDraft,
) -> std::result::Result<(), String> {
    if draft.title.trim().is_empty() || draft.cue.trim().is_empty() {
        return Err("title and cue must be non-empty".to_string());
    }
    if draft.source_kind == SourceKind::UntrustedRepo {
        if draft.scope.project.is_none() && draft.scope.workspace.is_none() {
            return Err("untrusted repository source cannot write into global/user scope".into());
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
    next.status = status;
    next.rev = current.rev + 1;
    next.updated_at_ms = actx.now;
    next.updated_by = actx.actor_id.to_string();
    if status == ClaimStatus::Superseded {
        next.valid_until_ms = Some(actx.now);
    }
    if status == ClaimStatus::Purged {
        next.title = "[purged]".to_string();
        next.cue.clear();
        next.body.clear();
        next.conditions = Default::default();
        next.logical_key = None;
        upsert_claim_row(tx, &next)?;
        for sql in [
            "DELETE FROM evidences WHERE claim_id = ?1",
            "DELETE FROM claim_aliases WHERE claim_id = ?1",
            "DELETE FROM claim_embeddings WHERE claim_id = ?1",
            "DELETE FROM claim_edges WHERE src_id = ?1 OR dst_id = ?1",
            "UPDATE audit_log SET before_json = NULL, after_json = NULL WHERE claim_id = ?1",
        ] {
            tx.execute(sql, params![&current.id])?;
        }
        tx.execute(
            "INSERT INTO audit_log(batch_id, op_kind, claim_id, actor_role, actor_id, reason,
                                   before_rev, after_rev, before_json, after_json, created_at_ms)
             VALUES (?1, 'purge', ?2, ?3, ?4, ?5, ?6, ?7, NULL, NULL, ?8)",
            params![
                actx.batch_id,
                &current.id,
                actx.actor_role.as_str(),
                actx.actor_id,
                actx.reason,
                current.rev as i64,
                next.rev as i64,
                actx.now
            ],
        )?;
    } else {
        upsert_claim_row(tx, &next)?;
        record_audit(tx, actx, status.as_str(), Some(current), &next)?;
    }
    record_change(tx, &next, status.as_str(), actx.now)?;
    Ok(next)
}

fn persist_new_claim(
    tx: &Connection,
    actx: &AuditCtx<'_>,
    claim: &Claim,
    evidences: &[EvidenceInput],
    embedder: Option<&dyn Embedder>,
    op_kind: &str,
) -> Result<()> {
    upsert_claim_row(tx, claim)?;
    maybe_store_embedding(tx, claim, embedder)?;
    insert_evidences(tx, &claim.scope.namespace, Some(&claim.id), evidences, actx)?;
    record_audit(tx, actx, op_kind, None, claim)?;
    record_change(tx, claim, op_kind, actx.now)?;
    Ok(())
}

fn apply_proposal(
    tx: &Connection,
    namespace: &str,
    actx: &AuditCtx<'_>,
    prop: &ProposalInput,
    embedder: Option<&dyn Embedder>,
) -> Result<ProposalOutcome> {
    let proposal_id = Uuid::now_v7().to_string();
    let op_json = serde_json::to_string(&prop.op)?;
    let finish = |verdict: ProposalVerdict,
                  reason: String,
                  claim_id: Option<String>,
                  rev: Option<u64>|
     -> Result<ProposalOutcome> {
        tx.execute(
            "INSERT INTO proposals(id, batch_id, namespace, actor_role, actor_id, op_json,
                                   verdict, reason, claim_id, expires_at_ms, created_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                &proposal_id,
                actx.batch_id,
                namespace,
                actx.actor_role.as_str(),
                actx.actor_id,
                &op_json,
                verdict.as_str(),
                &reason,
                claim_id.as_deref(),
                prop.expires_at_ms,
                actx.now
            ],
        )?;
        Ok(ProposalOutcome {
            proposal_id: proposal_id.clone(),
            verdict,
            reason,
            claim_id,
            rev,
        })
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
            let claim = build_claim_from_draft(tx, namespace, draft, actx.actor_id, actx.now)?;
            let hash = compute_content_hash(&claim);
            if let Ok((existing_id, rev)) = tx.query_row(
                "SELECT id, rev FROM claims WHERE namespace = ?1 AND content_hash = ?2
                   AND status = 'active' AND COALESCE(scope_project, '') = COALESCE(?3, '') LIMIT 1",
                params![&claim.scope.namespace, &hash, claim.scope.project.as_deref()],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)),
            ) {
                insert_evidences(tx, &claim.scope.namespace, Some(&existing_id), &prop.evidences, actx)?;
                return finish(ProposalVerdict::Accepted, "merged into identical active claim".into(), Some(existing_id), Some(rev as u64));
            }
            if let Some(existing) = find_active_conflict(tx, &claim)? {
                if claim.source_kind < existing.source_kind {
                    let mut conflicted = claim;
                    conflicted.status = ClaimStatus::Conflicted;
                    persist_new_claim(tx, actx, &conflicted, &prop.evidences, None, "conflict")?;
                    add_edge(tx, &conflicted.id, &existing.id, "conflicts_with", actx.now)?;
                    return finish(
                        ProposalVerdict::Deferred,
                        format!("conflicts with higher-authority claim {}", existing.id),
                        Some(conflicted.id),
                        Some(conflicted.rev),
                    );
                }
                apply_status_transition(tx, actx, &existing, ClaimStatus::Superseded)?;
                persist_new_claim(tx, actx, &claim, &prop.evidences, embedder, "create")?;
                add_edge(tx, &claim.id, &existing.id, "supersedes", actx.now)?;
                return finish(
                    ProposalVerdict::Accepted,
                    format!("superseded claim {}", existing.id),
                    Some(claim.id),
                    Some(claim.rev),
                );
            }
            persist_new_claim(tx, actx, &claim, &prop.evidences, embedder, "create")?;
            finish(
                ProposalVerdict::Accepted,
                "created".into(),
                Some(claim.id),
                Some(claim.rev),
            )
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
            let Some(current) = load_claim_by_id(tx, claim_id)? else {
                return reject("claim not found", None);
            };
            check_expected_rev(&current, *expected_rev)?;
            if actx.actor_role == ActorRole::Organizer {
                if current.source_kind == SourceKind::UserExplicit {
                    return reject(
                        "organizer cannot rewrite user_explicit claims",
                        Some(&current),
                    );
                }
                if scope
                    .as_ref()
                    .is_some_and(|s| s.is_wider_than(&current.scope))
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
                next.scope = resolve_project_alias(tx, s)?;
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
            next.rev = current.rev + 1;
            next.updated_at_ms = actx.now;
            next.updated_by = actx.actor_id.to_string();
            upsert_claim_row(tx, &next)?;
            maybe_store_embedding(tx, &next, embedder)?;
            insert_evidences(
                tx,
                &next.scope.namespace,
                Some(&next.id),
                &prop.evidences,
                actx,
            )?;
            record_audit(tx, actx, "update", Some(&current), &next)?;
            record_change(tx, &next, "update", actx.now)?;
            finish(
                ProposalVerdict::Accepted,
                "updated".into(),
                Some(next.id),
                Some(next.rev),
            )
        }
        ProposalOp::Supersede {
            old_claim_id,
            expected_rev,
            draft,
        } => {
            let Some(old) = load_claim_by_id(tx, old_claim_id)? else {
                return reject("old claim not found", None);
            };
            check_expected_rev(&old, *expected_rev)?;
            if let Err(msg) = check_draft_governance(actx.actor_role, draft) {
                return reject(&msg, None);
            }
            if (actx.actor_role == ActorRole::Organizer
                && old.source_kind == SourceKind::UserExplicit)
                || draft.source_kind < old.source_kind
            {
                return reject(
                    "cannot supersede higher-authority or user_explicit claim",
                    Some(&old),
                );
            }
            let claim = build_claim_from_draft(tx, namespace, draft, actx.actor_id, actx.now)?;
            if reaches_supersedes(tx, &old.id, &claim.id)? {
                return Err(CoreError::CycleDetected);
            }
            apply_status_transition(tx, actx, &old, ClaimStatus::Superseded)?;
            persist_new_claim(tx, actx, &claim, &prop.evidences, embedder, "create")?;
            add_edge(tx, &claim.id, &old.id, "supersedes", actx.now)?;
            finish(
                ProposalVerdict::Accepted,
                "superseded".into(),
                Some(claim.id),
                Some(claim.rev),
            )
        }
        ProposalOp::FoldDuplicate {
            duplicate_claim_id,
            canonical_claim_id,
        } => {
            if duplicate_claim_id == canonical_claim_id {
                return reject("cannot fold claim into itself", None);
            }
            let (Some(dup), Some(_)) = (
                load_claim_by_id(tx, duplicate_claim_id)?,
                load_claim_by_id(tx, canonical_claim_id)?,
            ) else {
                return reject("claim not found", None);
            };
            add_edge(
                tx,
                duplicate_claim_id,
                canonical_claim_id,
                "duplicate_of",
                actx.now,
            )?;
            record_change(tx, &dup, "fold_duplicate", actx.now)?;
            finish(
                ProposalVerdict::Accepted,
                format!("folded display into {canonical_claim_id}"),
                Some(dup.id),
                Some(dup.rev),
            )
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
            let Some(current) = load_claim_by_id(tx, claim_id)? else {
                return reject("claim not found", None);
            };
            check_expected_rev(&current, *expected_rev)?;
            if actx.actor_role == ActorRole::Organizer
                && current.source_kind == SourceKind::UserExplicit
            {
                return reject(
                    "organizer cannot modify user_explicit claims",
                    Some(&current),
                );
            }
            let next = apply_status_transition(tx, actx, &current, status)?;
            finish(
                ProposalVerdict::Accepted,
                status.as_str().into(),
                Some(next.id),
                Some(next.rev),
            )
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
        ProposalOp::AddAlias {
            claim_id,
            alias_uri,
        } => {
            let Some(c) = load_claim_by_id(tx, claim_id)? else {
                return reject("claim not found", None);
            };
            tx.execute(
                "INSERT OR REPLACE INTO claim_aliases(namespace, alias_uri, claim_id) VALUES (?1, ?2, ?3)",
                params![&c.scope.namespace, alias_uri.trim(), &c.id],
            )?;
            finish(
                ProposalVerdict::Accepted,
                "aliased".into(),
                Some(c.id),
                Some(c.rev),
            )
        }
    }
}

fn check_expected_rev(claim: &Claim, expected: Option<u64>) -> Result<()> {
    if let Some(exp) = expected
        && claim.rev != exp
    {
        return Err(CoreError::RevConflict {
            expected: exp,
            current: claim.rev,
        });
    }
    Ok(())
}

fn add_edge(tx: &Connection, src: &str, dst: &str, rel: &str, now: i64) -> Result<()> {
    tx.execute(
        "INSERT OR IGNORE INTO claim_edges(src_id, dst_id, relation, created_at_ms)
         VALUES (?1, ?2, ?3, ?4)",
        params![src, dst, rel, now],
    )?;
    Ok(())
}

fn build_claim_from_draft(
    tx: &Connection,
    namespace: &str,
    draft: &ClaimDraft,
    actor_id: &str,
    now: i64,
) -> Result<Claim> {
    let id = Uuid::now_v7().to_string();
    let mut scope = draft.scope.clone();
    if scope.namespace.is_empty() {
        scope.namespace = namespace.to_string();
    }
    scope = resolve_project_alias(tx, &scope)?;
    let uri = draft
        .uri
        .clone()
        .filter(|u| !u.trim().is_empty())
        .unwrap_or_else(|| format!("shiyi://{}/{}/{}", scope.namespace, draft.kind.as_str(), id));
    Ok(Claim {
        id,
        uri,
        scope,
        kind: draft.kind,
        status: ClaimStatus::Active,
        source_kind: draft.source_kind,
        directive_level: draft.directive_level,
        title: redact_secrets(draft.title.trim()),
        cue: redact_secrets(draft.cue.trim()),
        body: redact_secrets(&draft.body),
        conditions: draft.conditions.clone(),
        logical_key: draft.logical_key.clone(),
        priority: draft.priority,
        valid_from_ms: draft.valid_from_ms,
        valid_until_ms: draft.valid_until_ms,
        rev: 1,
        created_at_ms: now,
        updated_at_ms: now,
        created_by: actor_id.to_string(),
        updated_by: actor_id.to_string(),
    })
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
    if let Some(lkey) = &claim.logical_key {
        let sql = format!(
            "SELECT {CLAIM_SELECT_COLS} FROM claims
             WHERE namespace = ?1 AND status = 'active' AND logical_key = ?2
               AND COALESCE(scope_project, '') = COALESCE(?3, '') LIMIT 1"
        );
        if let Ok(existing) = tx.prepare_cached(&sql)?.query_row(
            params![&claim.scope.namespace, lkey, claim.scope.project.as_deref()],
            row_to_claim,
        ) {
            return Ok(Some(existing));
        }
    }
    let sql = format!(
        "SELECT {CLAIM_SELECT_COLS} FROM claims
         WHERE namespace = ?1 AND uri = ?2 AND status = 'active' LIMIT 1"
    );
    match tx
        .prepare_cached(&sql)?
        .query_row(params![&claim.scope.namespace, &claim.uri], row_to_claim)
    {
        Ok(existing) => Ok(Some(existing)),
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn upsert_claim_row(tx: &Connection, c: &Claim) -> Result<()> {
    let scope_json = serde_json::to_string(&c.scope)?;
    let cond_json = serde_json::to_string(&c.conditions)?;
    let content_hash = compute_content_hash(c);
    let fts_text = if c.status == ClaimStatus::Purged {
        String::new()
    } else {
        build_fts_text(&c.title, &c.cue, &c.body, &c.conditions.keywords)
    };
    tx.execute(
        "INSERT INTO claims(
            id, namespace, uri, scope_json, scope_user, scope_project, scope_workspace,
            scope_agent, scope_task, kind, status, source_kind, directive_level,
            title, cue, body, conditions_json, always_boot, logical_key, content_hash,
            priority, valid_from_ms, valid_until_ms, rev, created_at_ms, updated_at_ms,
            created_by, updated_by, fts_text
        ) VALUES (
            ?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22,?23,?24,?25,?26,?27,?28,?29
        ) ON CONFLICT(id) DO UPDATE SET
            scope_json=excluded.scope_json, scope_user=excluded.scope_user,
            scope_project=excluded.scope_project, scope_workspace=excluded.scope_workspace,
            scope_agent=excluded.scope_agent, scope_task=excluded.scope_task,
            status=excluded.status, directive_level=excluded.directive_level,
            title=excluded.title, cue=excluded.cue, body=excluded.body,
            conditions_json=excluded.conditions_json, always_boot=excluded.always_boot,
            logical_key=excluded.logical_key, content_hash=excluded.content_hash,
            priority=excluded.priority, valid_from_ms=excluded.valid_from_ms,
            valid_until_ms=excluded.valid_until_ms, rev=excluded.rev,
            updated_at_ms=excluded.updated_at_ms, updated_by=excluded.updated_by,
            fts_text=excluded.fts_text",
        params![
            &c.id, &c.scope.namespace, &c.uri, &scope_json,
            c.scope.user.as_deref(), c.scope.project.as_deref(), c.scope.workspace.as_deref(),
            c.scope.agent.as_deref(), c.scope.task.as_deref(), c.kind.as_str(),
            c.status.as_str(), c.source_kind.as_str(), c.directive_level.as_str(),
            &c.title, &c.cue, &c.body, &cond_json, i64::from(c.conditions.always_boot),
            c.logical_key.as_deref(), &content_hash, c.priority, c.valid_from_ms,
            c.valid_until_ms, c.rev as i64, c.created_at_ms, c.updated_at_ms,
            &c.created_by, &c.updated_by, &fts_text
        ],
    )?;
    Ok(())
}

fn insert_evidences(
    tx: &Connection,
    namespace: &str,
    claim_id: Option<&str>,
    evidences: &[EvidenceInput],
    actx: &AuditCtx<'_>,
) -> Result<()> {
    for ev in evidences {
        let id = Uuid::now_v7().to_string();
        let inherited = ev.derived_from_id.as_deref().and_then(|pid| {
            tx.query_row(
                "SELECT origin_id FROM evidences WHERE id = ?1",
                params![pid],
                |r| r.get::<_, String>(0),
            )
            .ok()
        });
        let origin_id = inherited
            .or_else(|| ev.origin_id.clone())
            .unwrap_or_else(|| {
                if actx.actor_role == ActorRole::Organizer {
                    format!("organizer:{}", actx.actor_id)
                } else {
                    id.clone()
                }
            });
        tx.execute(
            "INSERT INTO evidences(id, namespace, claim_id, source_kind, origin_id,
                                   derived_from_id, summary, observed_at_ms, created_by)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                &id,
                namespace,
                claim_id,
                ev.source_kind.as_str(),
                &origin_id,
                ev.derived_from_id.as_deref(),
                redact_secrets(&ev.summary),
                ev.observed_at_ms.unwrap_or(actx.now),
                actx.actor_id
            ],
        )?;
    }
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

fn maybe_store_embedding(
    tx: &Connection,
    claim: &Claim,
    embedder: Option<&dyn Embedder>,
) -> Result<()> {
    let Some(emb) = embedder else { return Ok(()) };
    let text = claim_embedding_text(&claim.title, &claim.cue, &claim.body);
    if let Ok(vec) = emb.embed(&text) {
        let _ = store_embedding_row(tx, &claim.id, emb.model_id(), &vec)?;
    }
    Ok(())
}

fn reaches_supersedes(tx: &Connection, start: &str, target: &str) -> Result<bool> {
    let mut visited = BTreeSet::new();
    let mut queue = VecDeque::from([start.to_string()]);
    let mut stmt = tx.prepare_cached(
        "SELECT dst_id FROM claim_edges WHERE src_id = ?1 AND relation = 'supersedes'",
    )?;
    while let Some(cur) = queue.pop_front() {
        if cur == target {
            return Ok(true);
        }
        if visited.insert(cur.clone()) {
            for n in stmt
                .query_map(params![cur], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?
            {
                queue.push_back(n);
            }
        }
    }
    Ok(false)
}

fn record_audit(
    tx: &Connection,
    actx: &AuditCtx<'_>,
    op_kind: &str,
    before: Option<&Claim>,
    after: &Claim,
) -> Result<()> {
    let before_json = before.map(serde_json::to_string).transpose()?;
    let after_json = serde_json::to_string(after)?;
    tx.execute(
        "INSERT INTO audit_log(batch_id, op_kind, claim_id, actor_role, actor_id, reason,
                               before_rev, after_rev, before_json, after_json, created_at_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        params![
            actx.batch_id,
            op_kind,
            &after.id,
            actx.actor_role.as_str(),
            actx.actor_id,
            actx.reason,
            before.map(|c| c.rev as i64),
            after.rev as i64,
            before_json.as_deref(),
            &after_json,
            actx.now
        ],
    )?;
    Ok(())
}

fn record_change(tx: &Connection, claim: &Claim, kind: &str, now: i64) -> Result<()> {
    tx.execute(
        "INSERT INTO change_log(namespace, claim_id, uri, rev, kind, directive_level, created_at_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            &claim.scope.namespace, &claim.id, &claim.uri, claim.rev as i64,
            kind, claim.directive_level.as_str(), now
        ],
    )?;
    Ok(())
}
