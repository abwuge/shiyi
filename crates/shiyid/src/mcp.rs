use serde_json::{Value, json};
use shiyi_core::{
    ActorRole, BatchProposalRequest, ClaimStatus, DEFAULT_NAMESPACE, MemoryEngine, ResolveContext,
    ResolveEvent, Scope,
};

use crate::oauth::OAUTH_SCOPE;

pub fn handle_mcp_request(
    engine: &MemoryEngine,
    caller_id: &str,
    oauth_enabled: bool,
    body: Value,
) -> Option<Value> {
    let id = body.get("id").cloned();
    let method = body.get("method").and_then(Value::as_str).unwrap_or("");
    let params = body.get("params").cloned().unwrap_or_else(|| json!({}));
    if id.is_none() && method.starts_with("notifications/") {
        return None;
    }
    let result = match method {
        "initialize" => Ok(json!({
            "protocolVersion": params.get("protocolVersion").and_then(Value::as_str).unwrap_or("2025-03-26"),
            "capabilities": { "tools": { "listChanged": false } },
            "serverInfo": { "name": "shiyi", "version": env!("CARGO_PKG_VERSION") }
        })),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({ "tools": tool_definitions(oauth_enabled) })),
        "tools/call" => handle_tool_call(engine, caller_id, &params),
        _ => Err((-32601, format!("method not found: {method}"))),
    };
    Some(match result {
        Ok(res) => json!({ "jsonrpc": "2.0", "id": id, "result": res }),
        Err((code, message)) => {
            json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
        }
    })
}

fn tool_definitions(oauth_enabled: bool) -> Vec<Value> {
    let defs = [
        (
            "memory_resolve",
            "Resolve active and conditional memories for a context and event.",
            json!({"type":"object","properties":{"context":{"type":"object"},"event":{"type":"object"}},"required":["event"]}),
        ),
        (
            "memory_search",
            "Search or browse active memories by lexical query, optional project, or URI prefix.",
            json!({"type":"object","properties":{"query":{"type":"string"},"namespace":{"type":"string"},"project":{"type":"string"},"uri_prefix":{"type":"string"},"limit":{"type":"integer","minimum":1,"maximum":100}}}),
        ),
        (
            "memory_get",
            "Fetch full L2 claim body, aliases, child memories, evidence lineage, and relations by ID or URI.",
            json!({"type":"object","properties":{"id_or_uri":{"type":"string"},"namespace":{"type":"string"}},"required":["id_or_uri"]}),
        ),
        (
            "memory_propose",
            "Submit one or a batch of memory proposals; returns atomic batch_id.",
            json!({"type":"object","properties":{"namespace":{"type":"string"},"actor_role":{"type":"string","enum":["user","agent","organizer","extractor"]},"actor_id":{"type":"string"},"idempotency_key":{"type":"string"},"proposals":{"type":"array","items":{"type":"object"}}},"required":["proposals"]}),
        ),
        (
            "memory_explain",
            "Diagnose claim existence, status, provenance, and match/miss reasons.",
            json!({"type":"object","properties":{"query":{"type":"string"},"context":{"type":"object"}},"required":["query"]}),
        ),
        (
            "memory_undo_batch",
            "Revert a batch_id while preserving claims edited afterward.",
            json!({"type":"object","properties":{"batch_id":{"type":"string"},"reason":{"type":"string"}},"required":["batch_id"]}),
        ),
        (
            "memory_lifecycle",
            "Transition a claim to archived, revoked, or permanently purged.",
            json!({"type":"object","properties":{"claim_id":{"type":"string"},"action":{"type":"string","enum":["archive","revoke","purge"]},"actor_role":{"type":"string","enum":["user","agent","organizer"]},"reason":{"type":"string"}},"required":["claim_id","action"]}),
        ),
        (
            "memory_maintain",
            "Expire deferred proposals, archive stale episodes, and prune old snapshots.",
            json!({"type":"object","properties":{"undo_retention_days":{"type":"integer","minimum":1}}}),
        ),
    ];
    defs.into_iter()
        .map(|(name, desc, schema)| {
            let mut obj = json!({ "name": name, "description": desc, "inputSchema": schema });
            if oauth_enabled {
                let schemes = json!([{ "type": "oauth2", "scopes": [OAUTH_SCOPE] }]);
                obj["securitySchemes"] = schemes.clone();
                obj["_meta"] = json!({ "securitySchemes": schemes });
            }
            obj
        })
        .collect()
}

fn tool_res<T: serde::Serialize>(r: shiyi_core::Result<T>) -> Result<Value, (i64, String)> {
    match r {
        Ok(val) => {
            let payload = serde_json::to_value(val).unwrap();
            let text = serde_json::to_string_pretty(&payload).unwrap_or_default();
            Ok(
                json!({ "content": [{ "type": "text", "text": text }], "structuredContent": payload, "isError": false }),
            )
        }
        Err(e) => {
            Ok(json!({ "content": [{ "type": "text", "text": e.to_string() }], "isError": true }))
        }
    }
}

fn handle_tool_call(
    engine: &MemoryEngine,
    caller_id: &str,
    params: &Value,
) -> Result<Value, (i64, String)> {
    let name = params
        .get("name")
        .and_then(Value::as_str)
        .ok_or((-32602, "missing tool name".into()))?;
    let args = params
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| json!({}));
    let ns = args
        .get("namespace")
        .and_then(Value::as_str)
        .unwrap_or(DEFAULT_NAMESPACE);

    match name {
        "memory_resolve" => {
            let ctx: ResolveContext = args
                .get("context")
                .cloned()
                .map(serde_json::from_value)
                .transpose()
                .map_err(|e| (-32602, format!("invalid context: {e}")))?
                .unwrap_or_default();
            let ev: ResolveEvent =
                serde_json::from_value(args.get("event").cloned().unwrap_or_else(|| json!({})))
                    .map_err(|e| (-32602, format!("invalid event: {e}")))?;
            tool_res(engine.resolve(&ctx, &ev))
        }
        "memory_search" => {
            let q = args.get("query").and_then(Value::as_str).unwrap_or("");
            let proj = args.get("project").and_then(Value::as_str);
            let prefix = args.get("uri_prefix").and_then(Value::as_str);
            let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(10) as usize;
            tool_res(
                engine
                    .search(ns, proj, prefix, q, limit)
                    .map(|claims| json!({ "claims": claims })),
            )
        }
        "memory_get" => {
            let id = args
                .get("id_or_uri")
                .and_then(Value::as_str)
                .ok_or((-32602, "missing id_or_uri".into()))?;
            tool_res(engine.get_claim(id, ns))
        }
        "memory_propose" => {
            let mut req: BatchProposalRequest = serde_json::from_value(args)
                .map_err(|e| (-32602, format!("invalid proposal batch: {e}")))?;
            if req.actor_id.is_empty() || req.actor_id == "agent" {
                req.actor_id = caller_id.to_string();
            }
            tool_res(engine.submit_batch(&req))
        }
        "memory_explain" => {
            let q = args
                .get("query")
                .and_then(Value::as_str)
                .ok_or((-32602, "missing query".into()))?;
            let ctx: ResolveContext = args
                .get("context")
                .cloned()
                .map(serde_json::from_value)
                .transpose()
                .map_err(|e| (-32602, format!("invalid context: {e}")))?
                .unwrap_or_else(|| ResolveContext {
                    scope: Scope::default(),
                    ..ResolveContext::default()
                });
            tool_res(engine.explain(q, &ctx, None))
        }
        "memory_undo_batch" => {
            let bid = args
                .get("batch_id")
                .and_then(Value::as_str)
                .ok_or((-32602, "missing batch_id".into()))?;
            let reason = args
                .get("reason")
                .and_then(Value::as_str)
                .unwrap_or("undo via MCP");
            tool_res(engine.undo_batch(bid, caller_id, reason))
        }
        "memory_lifecycle" => {
            let cid = args
                .get("claim_id")
                .and_then(Value::as_str)
                .ok_or((-32602, "missing claim_id".into()))?;
            let act = args
                .get("action")
                .and_then(Value::as_str)
                .ok_or((-32602, "missing action".into()))?;
            let status = match act {
                "archive" => ClaimStatus::Archived,
                "revoke" => ClaimStatus::Revoked,
                "purge" => ClaimStatus::Purged,
                _ => return Err((-32602, format!("unknown action: {act}"))),
            };
            let role: ActorRole = args
                .get("actor_role")
                .cloned()
                .map(serde_json::from_value)
                .transpose()
                .unwrap_or(None)
                .unwrap_or(ActorRole::User);
            let reason = args.get("reason").and_then(Value::as_str).unwrap_or(act);
            tool_res(
                engine
                    .transition_status(cid, status, role, caller_id, reason)
                    .map(|(c, seq)| json!({ "claim": c, "change_seq": seq })),
            )
        }
        "memory_maintain" => {
            let days = args.get("undo_retention_days").and_then(Value::as_u64);
            tool_res(engine.maintain(days))
        }
        _ => Err((-32602, format!("unknown tool: {name}"))),
    }
}
