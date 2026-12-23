use std::{collections::BTreeMap, path::Path, sync::Mutex};

use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use shiyi_core::{ContextPlan, redact_secrets, text::now_ms};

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
    pub returned_uris: Vec<String>,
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

#[derive(Debug, Clone, Serialize)]
pub struct InvocationEntry {
    pub id: i64,
    pub ts_ms: i64,
    pub transport: String,
    pub operation: String,
    pub caller_id: String,
    pub namespace: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub event_kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub query_text: Option<String>,
    pub status_code: u16,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
    pub latency_ms: u64,
    pub result_count: usize,
    pub returned_uris: Vec<String>,
    pub meta: Value,
}

#[derive(Debug, Clone, Serialize)]
pub struct OperationStat {
    pub transport: String,
    pub operation: String,
    pub count: u64,
    pub errors: u64,
    pub avg_latency_ms: f64,
    pub avg_results: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct EventKindStat {
    pub event_kind: String,
    pub count: u64,
    pub zero_results: u64,
    pub avg_results: f64,
    pub avg_latency_ms: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct ClaimHitStat {
    pub uri: String,
    pub total_hits: u64,
    pub resolve_hits: u64,
    pub search_hits: u64,
    pub get_hits: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct ErrorSample {
    pub ts_ms: i64,
    pub transport: String,
    pub operation: String,
    pub caller_id: String,
    pub status_code: u16,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub query_text: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct InvocationStats {
    pub window_since_ms: i64,
    pub total_calls: u64,
    pub error_calls: u64,
    pub zero_result_resolves: u64,
    pub avg_latency_ms: f64,
    pub p95_latency_ms: u64,
    pub by_operation: Vec<OperationStat>,
    pub by_event_kind: Vec<EventKindStat>,
    pub top_returned_claims: Vec<ClaimHitStat>,
    pub recent_errors: Vec<ErrorSample>,
}

pub struct InvocationLogger {
    conn: Mutex<Connection>,
    retention_days: u64,
    max_rows: usize,
}

const SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS invocation_logs (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    ts_ms         INTEGER NOT NULL,
    transport     TEXT NOT NULL,
    operation     TEXT NOT NULL,
    caller_id     TEXT NOT NULL,
    namespace     TEXT NOT NULL,
    project       TEXT,
    agent         TEXT,
    event_kind    TEXT,
    tool_name     TEXT,
    query_text    TEXT,
    status_code   INTEGER NOT NULL,
    ok            INTEGER NOT NULL,
    error_message TEXT,
    latency_ms    INTEGER NOT NULL,
    result_count  INTEGER NOT NULL DEFAULT 0,
    returned_uris TEXT NOT NULL DEFAULT '[]',
    meta_json     TEXT NOT NULL DEFAULT '{}'
);
CREATE INDEX IF NOT EXISTS idx_inv_ts ON invocation_logs(ts_ms DESC);
CREATE INDEX IF NOT EXISTS idx_inv_op_ts ON invocation_logs(operation, ts_ms DESC);
CREATE INDEX IF NOT EXISTS idx_inv_ok_ts ON invocation_logs(ok, ts_ms DESC);
"#;

fn clean_opt(s: Option<&str>) -> Option<String> {
    let raw = s?.trim();
    if raw.is_empty() {
        return None;
    }
    let scrubbed = redact_secrets(raw);
    Some(scrubbed.chars().take(MAX_TEXT_CHARS).collect())
}

pub fn summarize_resolve_plan(plan: &ContextPlan) -> (usize, Vec<String>, Value) {
    let mut uris = Vec::with_capacity(plan.required.len() + plan.suggestions.len());
    let mut items = Vec::with_capacity(plan.required.len() + plan.suggestions.len());
    for (bucket, list) in [
        ("required", &plan.required),
        ("suggestion", &plan.suggestions),
    ] {
        for item in list {
            uris.push(item.uri.clone());
            items.push(json!({
                "uri": item.uri,
                "bucket": bucket,
                "score": (item.score * 1000.0).round() / 1000.0,
                "reasons": item.reasons,
            }));
        }
    }
    let meta = json!({
        "event_id": plan.event_id,
        "required_count": plan.required.len(),
        "suggestion_count": plan.suggestions.len(),
        "action_count": plan.actions.len(),
        "items": items,
    });
    (uris.len(), uris, meta)
}

impl InvocationLogger {
    pub fn open<P: AsRef<Path>>(path: P, retention_days: u64) -> rusqlite::Result<Self> {
        let path = path.as_ref();
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            let _ = std::fs::create_dir_all(parent);
        }
        let conn = Connection::open(path)?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA busy_timeout = 3000;
             PRAGMA temp_store = MEMORY;",
        )?;
        conn.execute_batch(SCHEMA_SQL)?;
        let logger = Self {
            conn: Mutex::new(conn),
            retention_days,
            max_rows: DEFAULT_MAX_ROWS,
        };
        let _ = logger.prune();
        Ok(logger)
    }

    pub fn record(&self, rec: InvocationRecord) {
        let ts = now_ms();
        let query_text = clean_opt(rec.query_text.as_deref());
        let error_message = clean_opt(rec.error_message.as_deref());
        let uris_json = serde_json::to_string(&rec.returned_uris).unwrap_or_else(|_| "[]".into());
        let meta_json = if rec.meta.is_null() {
            "{}".to_string()
        } else {
            serde_json::to_string(&rec.meta).unwrap_or_else(|_| "{}".into())
        };
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        if let Err(e) = conn.execute(
            "INSERT INTO invocation_logs (
                ts_ms, transport, operation, caller_id, namespace, project, agent,
                event_kind, tool_name, query_text, status_code, ok, error_message,
                latency_ms, result_count, returned_uris, meta_json
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)",
            params![
                ts,
                rec.transport,
                rec.operation,
                rec.caller_id,
                rec.namespace,
                rec.project,
                rec.agent,
                rec.event_kind,
                rec.tool_name,
                query_text,
                i64::from(rec.status_code),
                i64::from(rec.ok),
                error_message,
                rec.latency_ms as i64,
                rec.result_count as i64,
                uris_json,
                meta_json,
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
            if let Ok(n) = conn.execute(
                "DELETE FROM invocation_logs WHERE ts_ms < ?1",
                params![cutoff],
            ) {
                deleted += n;
            }
        }
        if let Ok(n) = conn.execute(
            "DELETE FROM invocation_logs
             WHERE id NOT IN (
                 SELECT id FROM invocation_logs ORDER BY id DESC LIMIT ?1
             )",
            params![self.max_rows as i64],
        ) {
            deleted += n;
        }
        deleted
    }

    pub fn list(&self, q: &InvocationQuery) -> Result<Vec<InvocationEntry>, String> {
        let limit = q.limit.unwrap_or(50).clamp(1, 500) as i64;
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let mut stmt = conn
            .prepare_cached(
                "SELECT id, ts_ms, transport, operation, caller_id, namespace, project, agent,
                        event_kind, tool_name, query_text, status_code, ok, error_message,
                        latency_ms, result_count, returned_uris, meta_json
                 FROM invocation_logs
                 WHERE (?1 IS NULL OR ts_ms >= ?1)
                   AND (?2 IS NULL OR operation = ?2)
                   AND (?3 IS NULL OR transport = ?3)
                   AND (?4 IS NULL OR project = ?4)
                   AND (?5 IS NULL OR event_kind = ?5)
                   AND (?6 = 0 OR ok = 0)
                 ORDER BY ts_ms DESC, id DESC
                 LIMIT ?7",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(
                params![
                    q.since_ms,
                    q.operation.as_deref(),
                    q.transport.as_deref(),
                    q.project.as_deref(),
                    q.event_kind.as_deref(),
                    i64::from(q.only_errors),
                    limit,
                ],
                |r| {
                    let uris_raw: String = r.get(16)?;
                    let meta_raw: String = r.get(17)?;
                    Ok(InvocationEntry {
                        id: r.get(0)?,
                        ts_ms: r.get(1)?,
                        transport: r.get(2)?,
                        operation: r.get(3)?,
                        caller_id: r.get(4)?,
                        namespace: r.get(5)?,
                        project: r.get(6)?,
                        agent: r.get(7)?,
                        event_kind: r.get(8)?,
                        tool_name: r.get(9)?,
                        query_text: r.get(10)?,
                        status_code: r.get::<_, i64>(11)? as u16,
                        ok: r.get::<_, i64>(12)? != 0,
                        error_message: r.get(13)?,
                        latency_ms: r.get::<_, i64>(14)?.max(0) as u64,
                        result_count: r.get::<_, i64>(15)?.max(0) as usize,
                        returned_uris: serde_json::from_str(&uris_raw).unwrap_or_default(),
                        meta: serde_json::from_str(&meta_raw).unwrap_or_else(|_| json!({})),
                    })
                },
            )
            .map_err(|e| e.to_string())?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(|e| e.to_string())?;
        Ok(rows)
    }

    pub fn stats(&self, since_ms: Option<i64>, top_n: usize) -> Result<InvocationStats, String> {
        let window_since = since_ms.unwrap_or_else(|| now_ms().saturating_sub(7 * 86_400_000));
        let top_n = top_n.clamp(1, 100);
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());

        let mut stmt = conn
            .prepare_cached(
                "SELECT ts_ms, transport, operation, caller_id, event_kind, query_text,
                        status_code, ok, error_message, latency_ms, result_count, returned_uris
                 FROM invocation_logs
                 WHERE ts_ms >= ?1
                 ORDER BY ts_ms DESC, id DESC",
            )
            .map_err(|e| e.to_string())?;
        let mut rows = stmt
            .query(params![window_since])
            .map_err(|e| e.to_string())?;

        let mut total_calls = 0u64;
        let mut error_calls = 0u64;
        let mut zero_result_resolves = 0u64;
        let mut latencies: Vec<u64> = Vec::new();
        let mut op_acc: BTreeMap<(String, String), (u64, u64, u64, u64)> = BTreeMap::new();
        let mut ev_acc: BTreeMap<String, (u64, u64, u64, u64)> = BTreeMap::new();
        let mut claim_acc: BTreeMap<String, (u64, u64, u64, u64)> = BTreeMap::new();
        let mut recent_errors: Vec<ErrorSample> = Vec::new();

        while let Some(r) = rows.next().map_err(|e| e.to_string())? {
            let ts_ms: i64 = r.get(0).map_err(|e| e.to_string())?;
            let transport: String = r.get(1).map_err(|e| e.to_string())?;
            let operation: String = r.get(2).map_err(|e| e.to_string())?;
            let caller_id: String = r.get(3).map_err(|e| e.to_string())?;
            let event_kind: Option<String> = r.get(4).map_err(|e| e.to_string())?;
            let query_text: Option<String> = r.get(5).map_err(|e| e.to_string())?;
            let status_code = r.get::<_, i64>(6).map_err(|e| e.to_string())? as u16;
            let ok = r.get::<_, i64>(7).map_err(|e| e.to_string())? != 0;
            let error_message: Option<String> = r.get(8).map_err(|e| e.to_string())?;
            let latency_ms = r.get::<_, i64>(9).map_err(|e| e.to_string())?.max(0) as u64;
            let result_count = r.get::<_, i64>(10).map_err(|e| e.to_string())?.max(0) as u64;
            let uris_raw: String = r.get(11).map_err(|e| e.to_string())?;

            total_calls += 1;
            latencies.push(latency_ms);
            if !ok {
                error_calls += 1;
                if recent_errors.len() < 20 {
                    recent_errors.push(ErrorSample {
                        ts_ms,
                        transport: transport.clone(),
                        operation: operation.clone(),
                        caller_id,
                        status_code,
                        error_message,
                        query_text,
                    });
                }
            }

            let op_entry = op_acc
                .entry((transport.clone(), operation.clone()))
                .or_default();
            op_entry.0 += 1;
            if !ok {
                op_entry.1 += 1;
            }
            op_entry.2 += latency_ms;
            op_entry.3 += result_count;

            let is_resolve = operation == "resolve" || operation == "memory_resolve";
            let is_search = operation == "search" || operation == "memory_search";
            let is_get = operation == "get" || operation == "memory_get";

            if is_resolve {
                if ok && result_count == 0 {
                    zero_result_resolves += 1;
                }
                if let Some(evk) = event_kind {
                    let e = ev_acc.entry(evk).or_default();
                    e.0 += 1;
                    if ok && result_count == 0 {
                        e.1 += 1;
                    }
                    e.2 += result_count;
                    e.3 += latency_ms;
                }
            }

            if let Ok(uris) = serde_json::from_str::<Vec<String>>(&uris_raw) {
                for uri in uris {
                    let c = claim_acc.entry(uri).or_default();
                    c.0 += 1;
                    if is_resolve {
                        c.1 += 1;
                    } else if is_search {
                        c.2 += 1;
                    } else if is_get {
                        c.3 += 1;
                    }
                }
            }
        }

        let avg_latency_ms = if latencies.is_empty() {
            0.0
        } else {
            let sum: u64 = latencies.iter().sum();
            (sum as f64 / latencies.len() as f64 * 100.0).round() / 100.0
        };
        latencies.sort_unstable();
        let p95_latency_ms = if latencies.is_empty() {
            0
        } else {
            let idx = ((latencies.len() as f64) * 0.95).ceil() as usize;
            latencies[idx.saturating_sub(1).min(latencies.len() - 1)]
        };

        let mut by_operation: Vec<OperationStat> = op_acc
            .into_iter()
            .map(
                |((transport, operation), (count, errors, lat, res))| OperationStat {
                    transport,
                    operation,
                    count,
                    errors,
                    avg_latency_ms: (lat as f64 / count as f64 * 100.0).round() / 100.0,
                    avg_results: (res as f64 / count as f64 * 100.0).round() / 100.0,
                },
            )
            .collect();
        by_operation.sort_by(|a, b| {
            b.count
                .cmp(&a.count)
                .then_with(|| a.operation.cmp(&b.operation))
        });

        let mut by_event_kind: Vec<EventKindStat> = ev_acc
            .into_iter()
            .map(
                |(event_kind, (count, zero_results, res, lat))| EventKindStat {
                    event_kind,
                    count,
                    zero_results,
                    avg_results: (res as f64 / count as f64 * 100.0).round() / 100.0,
                    avg_latency_ms: (lat as f64 / count as f64 * 100.0).round() / 100.0,
                },
            )
            .collect();
        by_event_kind.sort_by_key(|a| std::cmp::Reverse(a.count));

        let mut top_returned_claims: Vec<ClaimHitStat> = claim_acc
            .into_iter()
            .map(
                |(uri, (total_hits, resolve_hits, search_hits, get_hits))| ClaimHitStat {
                    uri,
                    total_hits,
                    resolve_hits,
                    search_hits,
                    get_hits,
                },
            )
            .collect();
        top_returned_claims.sort_by(|a, b| {
            b.total_hits
                .cmp(&a.total_hits)
                .then_with(|| a.uri.cmp(&b.uri))
        });
        top_returned_claims.truncate(top_n);

        Ok(InvocationStats {
            window_since_ms: window_since,
            total_calls,
            error_calls,
            zero_result_resolves,
            avg_latency_ms,
            p95_latency_ms,
            by_operation,
            by_event_kind,
            top_returned_claims,
            recent_errors,
        })
    }
}
