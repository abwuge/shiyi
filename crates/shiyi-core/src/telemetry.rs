use std::{collections::BTreeMap, path::Path, sync::Mutex};

use rusqlite::{Connection, params};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{ContextPlan, redact_secrets, text::now_ms};

const DEFAULT_MAX_ROWS: usize = 100_000;
const MAX_TEXT_CHARS: usize = 500;

#[derive(Debug, Clone, Default)]
pub struct InvocationRecord {
    pub transport: String,
    pub operation: String,
    pub caller_id: String,
    pub namespace: String,
    pub project: Option<String>,
    pub agent: Option<String>,
    pub event_kind: Option<String>,
    pub tool_name: Option<String>,
    pub query_text: Option<String>,
    pub status_code: u16,
    pub ok: bool,
    pub error_message: Option<String>,
    pub latency_ms: u64,
    pub result_count: usize,
    pub returned_keys: Vec<String>,
    pub meta: Value,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct InvocationQuery {
    pub since_ms: Option<i64>,
    pub operation: Option<String>,
    pub transport: Option<String>,
    pub project: Option<String>,
    pub event_kind: Option<String>,
    #[serde(default)]
    pub only_errors: bool,
    pub limit: Option<usize>,
}

pub struct InvocationLogger {
    conn: Mutex<Connection>,
    retention_days: u64,
}

const SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS invocation_logs (
    id INTEGER PRIMARY KEY AUTOINCREMENT, ts_ms INTEGER NOT NULL,
    transport TEXT NOT NULL, operation TEXT NOT NULL, caller_id TEXT NOT NULL,
    namespace TEXT NOT NULL, project TEXT, agent TEXT, event_kind TEXT,
    tool_name TEXT, query_text TEXT, status_code INTEGER NOT NULL, ok INTEGER NOT NULL,
    error_message TEXT, latency_ms INTEGER NOT NULL, result_count INTEGER NOT NULL DEFAULT 0,
    returned_keys TEXT NOT NULL DEFAULT '[]', meta_json TEXT NOT NULL DEFAULT '{}'
);
CREATE INDEX IF NOT EXISTS idx_inv_ts ON invocation_logs(ts_ms DESC);
CREATE INDEX IF NOT EXISTS idx_inv_op_ts ON invocation_logs(operation, ts_ms DESC);
CREATE INDEX IF NOT EXISTS idx_inv_ok_ts ON invocation_logs(ok, ts_ms DESC);
"#;

fn clean_opt(s: Option<&str>) -> Option<String> {
    let raw = s?.trim();
    (!raw.is_empty()).then(|| redact_secrets(raw).chars().take(MAX_TEXT_CHARS).collect())
}

fn round2(val: f64) -> f64 {
    (val * 100.0).round() / 100.0
}

pub fn summarize_resolve_plan(plan: &ContextPlan) -> (usize, Vec<String>, Value) {
    let (mut keys, mut items) = (Vec::new(), Vec::new());
    for (bucket, list) in [
        ("required", &plan.required),
        ("suggestion", &plan.suggestions),
    ] {
        for item in list {
            keys.push(item.key.clone());
            items.push(json!({
                "key": item.key, "bucket": bucket,
                "score": (item.score * 1000.0).round() / 1000.0, "reasons": item.reasons,
            }));
        }
    }
    let meta = json!({
        "event_id": plan.event_id, "required_count": plan.required.len(),
        "suggestion_count": plan.suggestions.len(), "action_count": plan.actions.len(), "items": items,
    });
    (keys.len(), keys, meta)
}

impl InvocationLogger {
    pub fn open<P: AsRef<Path>>(
        path: P,
        retention_days: u64,
        prune_on_open: bool,
    ) -> rusqlite::Result<Self> {
        let path = path.as_ref();
        if let Some(p) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            let _ = std::fs::create_dir_all(p);
        }
        let conn = Connection::open(path)?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL;
             PRAGMA busy_timeout = 3000; PRAGMA temp_store = MEMORY;",
        )?;
        conn.execute_batch(SCHEMA_SQL)?;
        let logger = Self {
            conn: Mutex::new(conn),
            retention_days,
        };
        if prune_on_open {
            let _ = logger.prune();
        }
        Ok(logger)
    }

    pub fn record(&self, rec: InvocationRecord) {
        let keys = serde_json::to_string(&rec.returned_keys).unwrap_or_else(|_| "[]".into());
        let meta = if rec.meta.is_null() {
            "{}".into()
        } else {
            serde_json::to_string(&rec.meta).unwrap_or_else(|_| "{}".into())
        };
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        if let Err(e) = conn.execute(
            "INSERT INTO invocation_logs (
                ts_ms, transport, operation, caller_id, namespace, project, agent, event_kind,
                tool_name, query_text, status_code, ok, error_message, latency_ms, result_count,
                returned_keys, meta_json
             ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17)",
            params![
                now_ms(),
                rec.transport,
                rec.operation,
                rec.caller_id,
                rec.namespace,
                rec.project,
                rec.agent,
                rec.event_kind,
                rec.tool_name,
                clean_opt(rec.query_text.as_deref()),
                i64::from(rec.status_code),
                i64::from(rec.ok),
                clean_opt(rec.error_message.as_deref()),
                rec.latency_ms as i64,
                rec.result_count as i64,
                keys,
                meta,
            ],
        ) {
            eprintln!("invocation log write failed: {e}");
        }
    }

    pub fn prune(&self) -> usize {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let mut deleted = 0usize;
        if self.retention_days > 0 {
            let cutoff = now_ms().saturating_sub((self.retention_days as i64) * 86_400_000);
            deleted += conn
                .execute(
                    "DELETE FROM invocation_logs WHERE ts_ms < ?1",
                    params![cutoff],
                )
                .unwrap_or(0);
        }
        deleted
            + conn
                .execute(
                    "DELETE FROM invocation_logs WHERE id NOT IN (
                        SELECT id FROM invocation_logs ORDER BY id DESC LIMIT ?1
                     )",
                    params![DEFAULT_MAX_ROWS as i64],
                )
                .unwrap_or(0)
    }

    pub fn list(&self, q: &InvocationQuery) -> Result<Vec<Value>, String> {
        let limit = q.limit.unwrap_or(50).clamp(1, 500) as i64;
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        (|| -> rusqlite::Result<Vec<Value>> {
            let mut stmt = conn.prepare_cached(
                "SELECT id, ts_ms, transport, operation, caller_id, namespace, project, agent,
                        event_kind, tool_name, query_text, status_code, ok, error_message,
                        latency_ms, result_count, returned_keys, meta_json
                 FROM invocation_logs
                 WHERE (?1 IS NULL OR ts_ms >= ?1) AND (?2 IS NULL OR operation = ?2)
                   AND (?3 IS NULL OR transport = ?3) AND (?4 IS NULL OR project = ?4)
                   AND (?5 IS NULL OR event_kind = ?5) AND (?6 = 0 OR ok = 0)
                 ORDER BY ts_ms DESC, id DESC LIMIT ?7",
            )?;
            stmt.query_map(
                params![
                    q.since_ms,
                    q.operation.as_deref(),
                    q.transport.as_deref(),
                    q.project.as_deref(),
                    q.event_kind.as_deref(),
                    i64::from(q.only_errors),
                    limit
                ],
                |r| {
                    let mut v = json!({
                        "id": r.get::<_, i64>(0)?,
                        "ts_ms": r.get::<_, i64>(1)?,
                        "transport": r.get::<_, String>(2)?,
                        "operation": r.get::<_, String>(3)?,
                        "caller_id": r.get::<_, String>(4)?,
                        "namespace": r.get::<_, String>(5)?,
                        "status_code": r.get::<_, i64>(11)? as u16,
                        "ok": r.get::<_, i64>(12)? != 0,
                        "latency_ms": r.get::<_, i64>(14)?.max(0) as u64,
                        "result_count": r.get::<_, i64>(15)?.max(0) as usize,
                        "returned_keys": serde_json::from_str::<Value>(&r.get::<_, String>(16)?).unwrap_or_else(|_| json!([])),
                        "meta": serde_json::from_str::<Value>(&r.get::<_, String>(17)?).unwrap_or_else(|_| json!({})),
                    });
                    for (k, i) in [
                        ("project", 6), ("agent", 7), ("event_kind", 8),
                        ("tool_name", 9), ("query_text", 10), ("error_message", 13),
                    ] {
                        if let Some(s) = r.get::<_, Option<String>>(i)? {
                            v[k] = s.into();
                        }
                    }
                    Ok(v)
                },
            )?
            .collect()
        })()
        .map_err(|e| e.to_string())
    }

    pub fn stats(&self, since_ms: Option<i64>, top_n: usize) -> Result<Value, String> {
        let window_since = since_ms.unwrap_or_else(|| now_ms().saturating_sub(7 * 86_400_000));
        let top_n = top_n.clamp(1, 100);
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        (|| -> rusqlite::Result<Value> {
            let (total, errors, zero_res, avg_lat): (u64, u64, u64, f64) = conn.query_row(
                "SELECT COUNT(*),
                        COALESCE(SUM(CASE WHEN ok = 0 THEN 1 ELSE 0 END), 0),
                        COALESCE(SUM(CASE WHEN operation = 'memory_resolve' AND ok = 1 AND result_count = 0 THEN 1 ELSE 0 END), 0),
                        COALESCE(AVG(latency_ms), 0.0)
                 FROM invocation_logs WHERE ts_ms >= ?1",
                params![window_since],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )?;
            let p95_offset = (((total as f64) * 0.95).ceil() as i64).saturating_sub(1).max(0);
            let p95: u64 = conn
                .query_row(
                    "SELECT latency_ms FROM invocation_logs WHERE ts_ms >= ?1
                     ORDER BY latency_ms ASC LIMIT 1 OFFSET ?2",
                    params![window_since, p95_offset],
                    |r| Ok(r.get::<_, i64>(0)?.max(0) as u64),
                )
                .unwrap_or(0);
            let by_op: Vec<Value> = conn
                .prepare_cached(
                    "SELECT transport, operation, COUNT(*) AS cnt,
                            SUM(CASE WHEN ok = 0 THEN 1 ELSE 0 END),
                            AVG(latency_ms), AVG(result_count)
                     FROM invocation_logs WHERE ts_ms >= ?1
                     GROUP BY transport, operation ORDER BY cnt DESC, operation ASC",
                )?
                .query_map(params![window_since], |r| {
                    Ok(json!({
                        "transport": r.get::<_, String>(0)?,
                        "operation": r.get::<_, String>(1)?,
                        "count": r.get::<_, u64>(2)?,
                        "errors": r.get::<_, u64>(3)?,
                        "avg_latency_ms": round2(r.get(4)?),
                        "avg_results": round2(r.get(5)?),
                    }))
                })?
                .collect::<rusqlite::Result<_>>()?;
            let by_ev: Vec<Value> = conn
                .prepare_cached(
                    "SELECT event_kind, COUNT(*) AS cnt,
                            SUM(CASE WHEN ok = 1 AND result_count = 0 THEN 1 ELSE 0 END),
                            AVG(result_count), AVG(latency_ms)
                     FROM invocation_logs
                     WHERE ts_ms >= ?1 AND operation = 'memory_resolve' AND event_kind IS NOT NULL
                     GROUP BY event_kind ORDER BY cnt DESC",
                )?
                .query_map(params![window_since], |r| {
                    Ok(json!({
                        "event_kind": r.get::<_, String>(0)?,
                        "count": r.get::<_, u64>(1)?,
                        "zero_results": r.get::<_, u64>(2)?,
                        "avg_results": round2(r.get(3)?),
                        "avg_latency_ms": round2(r.get(4)?),
                    }))
                })?
                .collect::<rusqlite::Result<_>>()?;
            let recent_errors: Vec<Value> = conn
                .prepare_cached(
                    "SELECT ts_ms, transport, operation, caller_id, status_code, error_message, query_text
                     FROM invocation_logs WHERE ts_ms >= ?1 AND ok = 0
                     ORDER BY ts_ms DESC, id DESC LIMIT 20",
                )?
                .query_map(params![window_since], |r| {
                    let mut v = json!({
                        "ts_ms": r.get::<_, i64>(0)?,
                        "transport": r.get::<_, String>(1)?,
                        "operation": r.get::<_, String>(2)?,
                        "caller_id": r.get::<_, String>(3)?,
                        "status_code": r.get::<_, i64>(4)? as u16,
                    });
                    if let Some(s) = r.get::<_, Option<String>>(5)? {
                        v["error_message"] = s.into();
                    }
                    if let Some(s) = r.get::<_, Option<String>>(6)? {
                        v["query_text"] = s.into();
                    }
                    Ok(v)
                })?
                .collect::<rusqlite::Result<_>>()?;
            let mut claim_acc: BTreeMap<String, [u64; 4]> = BTreeMap::new();
            let mut kstmt = conn.prepare_cached(
                "SELECT operation, returned_keys FROM invocation_logs
                 WHERE ts_ms >= ?1 AND returned_keys != '[]'",
            )?;
            let mut krows = kstmt.query(params![window_since])?;
            while let Some(r) = krows.next()? {
                let (op, raw): (String, String) = (r.get(0)?, r.get(1)?);
                if let Ok(keys) = serde_json::from_str::<Vec<String>>(&raw) {
                    for key in keys {
                        let c = claim_acc.entry(key).or_default();
                        c[0] += 1;
                        c[1] += u64::from(op == "memory_resolve");
                        c[2] += u64::from(op == "memory_search");
                        c[3] += u64::from(op == "memory_get");
                    }
                }
            }
            let mut claims: Vec<_> = claim_acc.into_iter().collect();
            claims.sort_by(|a, b| b.1[0].cmp(&a.1[0]).then_with(|| a.0.cmp(&b.0)));
            let top: Vec<Value> = claims
                .into_iter()
                .take(top_n)
                .map(|(k, [t, r, s, g])| {
                    json!({ "key": k, "total_hits": t, "resolve_hits": r, "search_hits": s, "get_hits": g })
                })
                .collect();
            Ok(json!({
                "window_since_ms": window_since, "total_calls": total, "error_calls": errors,
                "zero_result_resolves": zero_res, "avg_latency_ms": round2(avg_lat),
                "p95_latency_ms": p95, "by_operation": by_op, "by_event_kind": by_ev,
                "top_returned_claims": top, "recent_errors": recent_errors,
            }))
        })()
        .map_err(|e| e.to_string())
    }
}
