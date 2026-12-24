use std::{collections::BTreeMap, path::Path, sync::Mutex};

use rusqlite::{Connection, params};
use serde::Deserialize;
use serde_json::{Map, Value, json};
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

fn round2(num: u64, den: u64) -> f64 {
    if den == 0 {
        0.0
    } else {
        (num as f64 / den as f64 * 100.0).round() / 100.0
    }
}

fn opt_insert(map: &mut Map<String, Value>, k: &str, v: Option<String>) {
    if let Some(s) = v {
        map.insert(k.into(), Value::String(s));
    }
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
                "score": (item.score * 1000.0).round() / 1000.0,
                "reasons": item.reasons,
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
    pub fn open<P: AsRef<Path>>(path: P, retention_days: u64) -> rusqlite::Result<Self> {
        let path = path.as_ref();
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            let _ = std::fs::create_dir_all(parent);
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
        let _ = logger.prune();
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
        deleted += conn
            .execute(
                "DELETE FROM invocation_logs WHERE id NOT IN (SELECT id FROM invocation_logs ORDER BY id DESC LIMIT ?1)",
                params![DEFAULT_MAX_ROWS as i64],
            )
            .unwrap_or(0);
        deleted
    }

    pub fn list(&self, q: &InvocationQuery) -> Result<Vec<Value>, String> {
        let limit = q.limit.unwrap_or(50).clamp(1, 500) as i64;
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let mut stmt = conn
            .prepare_cached(
                "SELECT id, ts_ms, transport, operation, caller_id, namespace, project, agent,
                        event_kind, tool_name, query_text, status_code, ok, error_message,
                        latency_ms, result_count, returned_keys, meta_json
                 FROM invocation_logs
                 WHERE (?1 IS NULL OR ts_ms >= ?1) AND (?2 IS NULL OR operation = ?2)
                   AND (?3 IS NULL OR transport = ?3) AND (?4 IS NULL OR project = ?4)
                   AND (?5 IS NULL OR event_kind = ?5) AND (?6 = 0 OR ok = 0)
                 ORDER BY ts_ms DESC, id DESC LIMIT ?7",
            )
            .map_err(|e| e.to_string())?;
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
                let mut m = Map::new();
                m.insert("id".into(), json!(r.get::<_, i64>(0)?));
                m.insert("ts_ms".into(), json!(r.get::<_, i64>(1)?));
                m.insert("transport".into(), json!(r.get::<_, String>(2)?));
                m.insert("operation".into(), json!(r.get::<_, String>(3)?));
                m.insert("caller_id".into(), json!(r.get::<_, String>(4)?));
                m.insert("namespace".into(), json!(r.get::<_, String>(5)?));
                for (k, i) in [
                    ("project", 6),
                    ("agent", 7),
                    ("event_kind", 8),
                    ("tool_name", 9),
                    ("query_text", 10),
                    ("error_message", 13),
                ] {
                    opt_insert(&mut m, k, r.get(i)?);
                }
                m.insert("status_code".into(), json!(r.get::<_, i64>(11)? as u16));
                m.insert("ok".into(), json!(r.get::<_, i64>(12)? != 0));
                m.insert(
                    "latency_ms".into(),
                    json!(r.get::<_, i64>(14)?.max(0) as u64),
                );
                m.insert(
                    "result_count".into(),
                    json!(r.get::<_, i64>(15)?.max(0) as usize),
                );
                m.insert(
                    "returned_keys".into(),
                    serde_json::from_str(&r.get::<_, String>(16)?).unwrap_or_else(|_| json!([])),
                );
                m.insert(
                    "meta".into(),
                    serde_json::from_str(&r.get::<_, String>(17)?).unwrap_or_else(|_| json!({})),
                );
                Ok(Value::Object(m))
            },
        )
        .map_err(|e| e.to_string())?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(|e| e.to_string())
    }

    pub fn stats(&self, since_ms: Option<i64>, top_n: usize) -> Result<Value, String> {
        let window_since = since_ms.unwrap_or_else(|| now_ms().saturating_sub(7 * 86_400_000));
        let top_n = top_n.clamp(1, 100);
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let mut stmt = conn
            .prepare_cached(
                "SELECT ts_ms, transport, operation, caller_id, event_kind, query_text,
                        status_code, ok, error_message, latency_ms, result_count, returned_keys
                 FROM invocation_logs WHERE ts_ms >= ?1 ORDER BY ts_ms DESC, id DESC",
            )
            .map_err(|e| e.to_string())?;
        let mut rows = stmt
            .query(params![window_since])
            .map_err(|e| e.to_string())?;

        let (mut total, mut errors, mut zero_res) = (0u64, 0u64, 0u64);
        let mut latencies: Vec<u64> = Vec::new();
        let mut op_acc: BTreeMap<(String, String), [u64; 4]> = BTreeMap::new();
        let mut ev_acc: BTreeMap<String, [u64; 4]> = BTreeMap::new();
        let mut claim_acc: BTreeMap<String, [u64; 4]> = BTreeMap::new();
        let mut recent_errors: Vec<Value> = Vec::new();

        while let Some(r) = rows.next().map_err(|e| e.to_string())? {
            let get_str = |i| r.get::<_, String>(i).map_err(|e| e.to_string());
            let get_opt = |i| r.get::<_, Option<String>>(i).map_err(|e| e.to_string());
            let get_u64 =
                |i| Ok::<_, String>(r.get::<_, i64>(i).map_err(|e| e.to_string())?.max(0) as u64);
            let ts_ms: i64 = r.get(0).map_err(|e| e.to_string())?;
            let (transport, op, caller_id, keys_raw) =
                (get_str(1)?, get_str(2)?, get_str(3)?, get_str(11)?);
            let (event_kind, query_text, err_msg) = (get_opt(4)?, get_opt(5)?, get_opt(8)?);
            let (status_code, ok, lat, res_cnt) = (
                get_u64(6)? as u16,
                get_u64(7)? != 0,
                get_u64(9)?,
                get_u64(10)?,
            );

            total += 1;
            latencies.push(lat);
            if !ok {
                errors += 1;
                if recent_errors.len() < 20 {
                    let mut m = Map::from_iter([
                        ("ts_ms".into(), json!(ts_ms)),
                        ("transport".into(), json!(transport)),
                        ("operation".into(), json!(op)),
                        ("caller_id".into(), json!(caller_id)),
                        ("status_code".into(), json!(status_code)),
                    ]);
                    opt_insert(&mut m, "error_message", err_msg);
                    opt_insert(&mut m, "query_text", query_text);
                    recent_errors.push(Value::Object(m));
                }
            }
            let e = op_acc.entry((transport, op.clone())).or_default();
            e[0] += 1;
            e[1] += u64::from(!ok);
            e[2] += lat;
            e[3] += res_cnt;

            let is_res = matches!(op.as_str(), "resolve" | "memory_resolve");
            let is_search = matches!(op.as_str(), "search" | "memory_search");
            let is_get = matches!(op.as_str(), "get" | "memory_get");
            if is_res {
                if ok && res_cnt == 0 {
                    zero_res += 1;
                }
                if let Some(evk) = event_kind {
                    let ev = ev_acc.entry(evk).or_default();
                    ev[0] += 1;
                    ev[1] += u64::from(ok && res_cnt == 0);
                    ev[2] += res_cnt;
                    ev[3] += lat;
                }
            }
            if let Ok(keys) = serde_json::from_str::<Vec<String>>(&keys_raw) {
                for key in keys {
                    let c = claim_acc.entry(key).or_default();
                    c[0] += 1;
                    c[1] += u64::from(is_res);
                    c[2] += u64::from(is_search);
                    c[3] += u64::from(is_get);
                }
            }
        }

        let avg_latency_ms = round2(latencies.iter().sum(), latencies.len() as u64);
        latencies.sort_unstable();
        let p95_latency_ms = latencies
            .get((((latencies.len() as f64) * 0.95).ceil() as usize).saturating_sub(1))
            .copied()
            .unwrap_or(0);

        let mut ops: Vec<_> = op_acc.into_iter().collect();
        ops.sort_by(|a, b| b.1[0].cmp(&a.1[0]).then_with(|| a.0.1.cmp(&b.0.1)));
        let mut evs: Vec<_> = ev_acc.into_iter().collect();
        evs.sort_by_key(|a| std::cmp::Reverse(a.1[0]));
        let mut claims: Vec<_> = claim_acc.into_iter().collect();
        claims.sort_by(|a, b| b.1[0].cmp(&a.1[0]).then_with(|| a.0.cmp(&b.0)));
        claims.truncate(top_n);

        Ok(json!({
            "window_since_ms": window_since, "total_calls": total, "error_calls": errors,
            "zero_result_resolves": zero_res, "avg_latency_ms": avg_latency_ms, "p95_latency_ms": p95_latency_ms,
            "by_operation": ops.into_iter().map(|((t, o), [c, er, l, r])| json!({
                "transport": t, "operation": o, "count": c, "errors": er,
                "avg_latency_ms": round2(l, c), "avg_results": round2(r, c),
            })).collect::<Vec<_>>(),
            "by_event_kind": evs.into_iter().map(|(k, [c, z, r, l])| json!({
                "event_kind": k, "count": c, "zero_results": z,
                "avg_results": round2(r, c), "avg_latency_ms": round2(l, c),
            })).collect::<Vec<_>>(),
            "top_returned_claims": claims.into_iter().map(|(k, [t, r, s, g])| json!({
                "key": k, "total_hits": t, "resolve_hits": r, "search_hits": s, "get_hits": g,
            })).collect::<Vec<_>>(),
            "recent_errors": recent_errors,
        }))
    }
}
