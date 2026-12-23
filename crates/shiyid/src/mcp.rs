use std::time::Instant;

use serde_json::{Value, json};
use shiyi_core::{
    ActorRole, BatchProposalRequest, ClaimStatus, DEFAULT_NAMESPACE, MemoryEngine, ResolveContext,
    ResolveEvent, Scope, text::now_ms,
};

use crate::{
    invocations::{InvocationLogger, InvocationQuery, InvocationRecord, summarize_resolve_plan},
    oauth::OAUTH_SCOPE,
};

const MCP_INSTRUCTIONS: &str = "\
Shiyi (拾遗) long-term memory MCP server.
- Read full L2 details with `memory_get(id_or_uri)` or browse with `memory_search(query, uri_prefix, project)`.
- Write via `memory_propose`: each element in `proposals` wraps a tagged operation object under `op` (nested `op.op`):
  - create:    {\"op\":{\"op\":\"create\",\"draft\":{\"title\":\"...\",\"cue\":\"...\",\"body\":\"...\",\"uri\":\"core://...\",\"kind\":\"rule\",\"source_kind\":\"user_explicit\",\"scope\":{\"namespace\":\"default\",\"project\":\"...\"},\"conditions\":{\"always_boot\":false,\"keywords\":[\"...\"]}}},\"reason\":\"...\"}
  - update:    {\"op\":{\"op\":\"update\",\"claim_id\":\"<id>\",\"expected_rev\":1,\"cue\":\"...\",\"body\":\"...\"},\"reason\":\"...\"}
  - supersede: {\"op\":{\"op\":\"supersede\",\"old_claim_id\":\"<id>\",\"expected_rev\":1,\"draft\":{...}},\"reason\":\"...\"}
  - add_alias: {\"op\":{\"op\":\"add_alias\",\"claim_id\":\"<id>\",\"alias_uri\":\"core://...\"},\"reason\":\"...\"}
- Valid `actor_role`: user, agent, organizer, extractor. Valid `source_kind`: user_explicit, authorized_maintainer, autonomous_extract, untrusted_repo.
- Inspect server invocation telemetry and hit/error statistics with `memory_invocations(mode=\"stats\"|\"recent\")`.";

pub fn handle_mcp_request(
    engine: &MemoryEngine,
    invocations: Option<&InvocationLogger>,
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
            "serverInfo": { "name": "shiyi", "version": shiyi_core::VERSION },
            "instructions": MCP_INSTRUCTIONS
        })),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({ "tools": tool_definitions(oauth_enabled) })),
        "tools/call" => handle_tool_call(engine, invocations, caller_id, &params),
        _ => Err((-32601, format!("method not found: {method}"))),
    };
    Some(match result {
        Ok(res) => json!({ "jsonrpc": "2.0", "id": id, "result": res }),
        Err((code, message)) => {
            json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
        }
    })
}

fn scope_schema() -> Value {
    json!({
        "type": "object",
        "description": "Visibility and matching scope for a claim or resolution request.",
        "properties": {
            "namespace": { "type": "string", "default": "default" },
            "user": { "type": "string" },
            "project": { "type": "string", "description": "Optional project slug (omit for global scope)." },
            "workspace": { "type": "string" },
            "agent": { "type": "string" },
            "task": { "type": "string" }
        }
    })
}

fn event_kind_enum() -> Value {
    json!([
        "boot",
        "user_message",
        "tool_call",
        "tool_result",
        "pre_compact",
        "stop"
    ])
}

fn conditions_schema() -> Value {
    json!({
        "type": "object",
        "description": "Trigger conditions controlling automatic hook injection or blocking.",
        "properties": {
            "always_boot": { "type": "boolean", "default": false, "description": "If true, always inject in L0 SessionStart." },
            "event_kinds": { "type": "array", "items": { "type": "string", "enum": event_kind_enum() } },
            "path_globs": { "type": "array", "items": { "type": "string" } },
            "tools": { "type": "array", "items": { "type": "string" } },
            "command_families": { "type": "array", "items": { "type": "string" } },
            "error_codes": { "type": "array", "items": { "type": "string" } },
            "environments": { "type": "array", "items": { "type": "string" } },
            "keywords": { "type": "array", "items": { "type": "string" } }
        }
    })
}

fn claim_kind_enum() -> Value {
    json!([
        "rule",
        "preference",
        "decision",
        "fact",
        "troubleshooting",
        "episode"
    ])
}

fn source_kind_enum() -> Value {
    json!([
        "user_explicit",
        "authorized_maintainer",
        "autonomous_extract",
        "untrusted_repo"
    ])
}

fn directive_level_enum() -> Value {
    json!(["normal", "mandatory_block"])
}

fn claim_draft_schema() -> Value {
    json!({
        "type": "object",
        "description": "Full content and metadata for creating or superseding a claim.",
        "required": ["title", "cue", "source_kind"],
        "properties": {
            "uri": { "type": "string", "description": "Canonical URI such as core://projects/shiyi/example." },
            "scope": scope_schema(),
            "kind": { "type": "string", "enum": claim_kind_enum(), "default": "fact" },
            "source_kind": { "type": "string", "enum": source_kind_enum(), "description": "Provenance authority level; use user_explicit only for explicit user statements." },
            "directive_level": { "type": "string", "enum": directive_level_enum(), "default": "normal" },
            "title": { "type": "string", "description": "Short descriptive title." },
            "cue": { "type": "string", "description": "Compact actionable L1 summary injected by hooks." },
            "body": { "type": "string", "default": "", "description": "Detailed L2 markdown body returned by memory_get." },
            "conditions": conditions_schema(),
            "logical_key": { "type": "string" },
            "priority": { "type": "integer", "default": 50, "description": "Lower values rank higher (e.g. 10-30 for rules)." },
            "valid_from_ms": { "type": "integer" },
            "valid_until_ms": { "type": "integer" }
        }
    })
}

fn proposal_op_schema() -> Value {
    json!({
        "type": "object",
        "description": "Tagged operation object (discriminator field is `op`). Note the nested `proposals[].op.op` structure.",
        "required": ["op"],
        "oneOf": [
            {
                "type": "object",
                "required": ["op", "draft"],
                "properties": {
                    "op": { "const": "create" },
                    "draft": claim_draft_schema()
                }
            },
            {
                "type": "object",
                "required": ["op", "claim_id"],
                "properties": {
                    "op": { "const": "update" },
                    "claim_id": { "type": "string" },
                    "expected_rev": { "type": "integer", "minimum": 1 },
                    "title": { "type": "string" },
                    "cue": { "type": "string" },
                    "body": { "type": "string" },
                    "scope": scope_schema(),
                    "conditions": conditions_schema(),
                    "directive_level": { "type": "string", "enum": directive_level_enum() },
                    "priority": { "type": "integer" },
                    "valid_until_ms": { "type": "integer" }
                }
            },
            {
                "type": "object",
                "required": ["op", "old_claim_id", "draft"],
                "properties": {
                    "op": { "const": "supersede" },
                    "old_claim_id": { "type": "string" },
                    "expected_rev": { "type": "integer", "minimum": 1 },
                    "draft": claim_draft_schema()
                }
            },
            {
                "type": "object",
                "required": ["op", "duplicate_claim_id", "canonical_claim_id"],
                "properties": {
                    "op": { "const": "fold_duplicate" },
                    "duplicate_claim_id": { "type": "string" },
                    "canonical_claim_id": { "type": "string" }
                }
            },
            {
                "type": "object",
                "required": ["op", "claim_id"],
                "properties": {
                    "op": { "const": "archive" },
                    "claim_id": { "type": "string" },
                    "expected_rev": { "type": "integer", "minimum": 1 }
                }
            },
            {
                "type": "object",
                "required": ["op", "claim_id"],
                "properties": {
                    "op": { "const": "revoke" },
                    "claim_id": { "type": "string" },
                    "expected_rev": { "type": "integer", "minimum": 1 }
                }
            },
            {
                "type": "object",
                "required": ["op", "src_claim_id", "dst_claim_id", "relation"],
                "properties": {
                    "op": { "const": "link" },
                    "src_claim_id": { "type": "string" },
                    "dst_claim_id": { "type": "string" },
                    "relation": { "type": "string" }
                }
            },
            {
                "type": "object",
                "required": ["op", "claim_id", "alias_uri"],
                "properties": {
                    "op": { "const": "add_alias" },
                    "claim_id": { "type": "string" },
                    "alias_uri": { "type": "string" }
                }
            }
        ]
    })
}

fn evidence_input_schema() -> Value {
    json!({
        "type": "object",
        "required": ["source_kind", "summary"],
        "properties": {
            "source_kind": { "type": "string", "enum": source_kind_enum() },
            "summary": { "type": "string" },
            "origin_id": { "type": "string" },
            "derived_from_id": { "type": "string" },
            "observed_at_ms": { "type": "integer" }
        }
    })
}

fn resolve_context_schema() -> Value {
    json!({
        "type": "object",
        "description": "Execution context used for scope, path, environment, and token-budget filtering.",
        "properties": {
            "scope": scope_schema(),
            "active_paths": { "type": "array", "items": { "type": "string" } },
            "environment": { "type": "string" },
            "l0_token_budget": { "type": "integer", "minimum": 1 },
            "total_token_budget": { "type": "integer", "minimum": 1 },
            "max_items": { "type": "integer", "minimum": 1 }
        }
    })
}

fn resolve_event_schema() -> Value {
    json!({
        "type": "object",
        "description": "Lifecycle event triggering memory resolution.",
        "required": ["kind"],
        "properties": {
            "event_id": { "type": "string" },
            "kind": { "type": "string", "enum": event_kind_enum() },
            "text": { "type": "string", "description": "User prompt, command text, or tool error message." },
            "tool_name": { "type": "string" },
            "command_family": { "type": "string" },
            "error_code": { "type": "string" },
            "last_change_seq": { "type": "integer", "minimum": 0 }
        }
    })
}

fn tool_definitions(oauth_enabled: bool) -> Vec<Value> {
    let defs = [
        (
            "memory_resolve",
            "Resolve active and conditional memories for a context and lifecycle event.",
            json!({
                "type": "object",
                "properties": {
                    "context": resolve_context_schema(),
                    "event": resolve_event_schema()
                },
                "required": ["event"]
            }),
        ),
        (
            "memory_search",
            "Search or browse active memories by lexical/semantic query, optional project, or URI prefix.",
            json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string" },
                    "namespace": { "type": "string", "default": "default" },
                    "project": { "type": "string" },
                    "uri_prefix": { "type": "string" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 100, "default": 10 }
                }
            }),
        ),
        (
            "memory_get",
            "Fetch full L2 claim body, aliases, child memories, evidence lineage, and relations by ID or URI.",
            json!({
                "type": "object",
                "properties": {
                    "id_or_uri": { "type": "string" },
                    "namespace": { "type": "string", "default": "default" }
                },
                "required": ["id_or_uri"]
            }),
        ),
        (
            "memory_propose",
            "Submit one or a batch of memory proposals; returns atomic batch_id. Each proposal wraps a tagged operation under `op` (e.g. {\"op\":{\"op\":\"create\",\"draft\":{...}},\"reason\":\"...\"}).",
            json!({
                "type": "object",
                "properties": {
                    "namespace": { "type": "string", "default": "default" },
                    "actor_role": {
                        "type": "string",
                        "enum": ["user", "agent", "organizer", "extractor"],
                        "default": "agent"
                    },
                    "actor_id": { "type": "string" },
                    "idempotency_key": { "type": "string" },
                    "proposals": {
                        "type": "array",
                        "minItems": 1,
                        "items": {
                            "type": "object",
                            "required": ["op"],
                            "properties": {
                                "op": proposal_op_schema(),
                                "reason": { "type": "string", "default": "" },
                                "evidences": { "type": "array", "items": evidence_input_schema() },
                                "expires_at_ms": { "type": "integer" }
                            }
                        }
                    }
                },
                "required": ["proposals"]
            }),
        ),
        (
            "memory_explain",
            "Diagnose claim existence, status, provenance, and match/miss reasons.",
            json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string" },
                    "context": resolve_context_schema()
                },
                "required": ["query"]
            }),
        ),
        (
            "memory_undo_batch",
            "Revert a batch_id while preserving claims edited afterward.",
            json!({
                "type": "object",
                "properties": {
                    "batch_id": { "type": "string" },
                    "reason": { "type": "string" }
                },
                "required": ["batch_id"]
            }),
        ),
        (
            "memory_lifecycle",
            "Transition a claim to archived, revoked, or permanently purged.",
            json!({
                "type": "object",
                "properties": {
                    "claim_id": { "type": "string" },
                    "action": { "type": "string", "enum": ["archive", "revoke", "purge"] },
                    "actor_role": { "type": "string", "enum": ["user", "agent", "organizer"], "default": "user" },
                    "reason": { "type": "string" }
                },
                "required": ["claim_id", "action"]
            }),
        ),
        (
            "memory_maintain",
            "Expire deferred proposals, archive stale episodes, and prune old audit snapshots and invocation logs.",
            json!({
                "type": "object",
                "properties": {
                    "undo_retention_days": { "type": "integer", "minimum": 1 }
                }
            }),
        ),
        (
            "memory_invocations",
            "Inspect server-side invocation logs or aggregated usage statistics (hit counts, errors, latency, top returned claims) to analyze and optimize retrieval.",
            json!({
                "type": "object",
                "properties": {
                    "mode": { "type": "string", "enum": ["stats", "recent"], "default": "stats" },
                    "since_hours": { "type": "integer", "minimum": 1, "description": "Lookback window in hours (defaults to 168h for stats)." },
                    "operation": { "type": "string", "description": "Filter recent logs by operation name (e.g. resolve, memory_propose)." },
                    "transport": { "type": "string", "enum": ["rest", "mcp"] },
                    "project": { "type": "string" },
                    "event_kind": { "type": "string", "enum": event_kind_enum() },
                    "only_errors": { "type": "boolean", "default": false },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 200, "description": "Max recent entries (default 30) or top claims in stats (default 20)." }
                }
            }),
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

fn ok_tool_value<T: serde::Serialize>(val: T) -> Value {
    let payload = serde_json::to_value(val).unwrap();
    let text = serde_json::to_string_pretty(&payload).unwrap_or_default();
    json!({
        "content": [{ "type": "text", "text": text }],
        "structuredContent": payload,
        "isError": false
    })
}

fn err_tool_value(msg: impl ToString) -> Value {
    json!({
        "content": [{ "type": "text", "text": msg.to_string() }],
        "isError": true
    })
}

fn finish_log(invocations: Option<&InvocationLogger>, mut rec: InvocationRecord, start: Instant) {
    if let Some(logger) = invocations {
        rec.latency_ms = start.elapsed().as_millis() as u64;
        logger.record(rec);
    }
}

fn handle_tool_call(
    engine: &MemoryEngine,
    invocations: Option<&InvocationLogger>,
    caller_id: &str,
    params: &Value,
) -> Result<Value, (i64, String)> {
    let start = Instant::now();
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
        .unwrap_or(DEFAULT_NAMESPACE)
        .to_string();

    let mut rec = InvocationRecord {
        transport: "mcp".into(),
        operation: name.to_string(),
        caller_id: caller_id.to_string(),
        namespace: ns.clone(),
        status_code: 200,
        ok: true,
        meta: json!({}),
        ..InvocationRecord::default()
    };

    match name {
        "memory_invocations" => {
            let Some(logger) = invocations else {
                return Ok(err_tool_value(
                    "invocation logging is disabled on this server",
                ));
            };
            let mode = args.get("mode").and_then(Value::as_str).unwrap_or("stats");
            let since_ms = args
                .get("since_hours")
                .and_then(Value::as_i64)
                .map(|h| now_ms().saturating_sub(h.saturating_mul(3_600_000)));
            match mode {
                "recent" => {
                    let q = InvocationQuery {
                        since_ms,
                        operation: args
                            .get("operation")
                            .and_then(Value::as_str)
                            .map(String::from),
                        transport: args
                            .get("transport")
                            .and_then(Value::as_str)
                            .map(String::from),
                        project: args
                            .get("project")
                            .and_then(Value::as_str)
                            .map(String::from),
                        event_kind: args
                            .get("event_kind")
                            .and_then(Value::as_str)
                            .map(String::from),
                        only_errors: args
                            .get("only_errors")
                            .and_then(Value::as_bool)
                            .unwrap_or(false),
                        limit: Some(
                            args.get("limit")
                                .and_then(Value::as_u64)
                                .unwrap_or(30)
                                .clamp(1, 200) as usize,
                        ),
                    };
                    match logger.list(&q) {
                        Ok(entries) => Ok(ok_tool_value(json!({ "entries": entries }))),
                        Err(e) => Ok(err_tool_value(e)),
                    }
                }
                _ => {
                    let top_n = args
                        .get("limit")
                        .and_then(Value::as_u64)
                        .unwrap_or(20)
                        .clamp(1, 100) as usize;
                    match logger.stats(since_ms, top_n) {
                        Ok(stats) => Ok(ok_tool_value(stats)),
                        Err(e) => Ok(err_tool_value(e)),
                    }
                }
            }
        }
        "memory_resolve" => {
            let ctx: ResolveContext = match args
                .get("context")
                .cloned()
                .map(serde_json::from_value)
                .transpose()
            {
                Ok(v) => v.unwrap_or_default(),
                Err(e) => {
                    let msg = format!("invalid context: {e}");
                    rec.status_code = 400;
                    rec.ok = false;
                    rec.error_message = Some(msg.clone());
                    finish_log(invocations, rec, start);
                    return Err((-32602, msg));
                }
            };
            let ev: ResolveEvent = match serde_json::from_value(
                args.get("event").cloned().unwrap_or_else(|| json!({})),
            ) {
                Ok(v) => v,
                Err(e) => {
                    let msg = format!("invalid event: {e}");
                    rec.status_code = 400;
                    rec.ok = false;
                    rec.error_message = Some(msg.clone());
                    finish_log(invocations, rec, start);
                    return Err((-32602, msg));
                }
            };
            rec.namespace = ctx.scope.namespace.clone();
            rec.project = ctx.scope.project.clone();
            rec.agent = ctx.scope.agent.clone();
            rec.event_kind = Some(ev.kind.as_str().to_string());
            rec.tool_name = ev.tool_name.clone();
            rec.query_text = ev.text.clone();
            let resp = match engine.resolve(&ctx, &ev) {
                Ok(plan) => {
                    let (cnt, uris, meta) = summarize_resolve_plan(&plan);
                    rec.result_count = cnt;
                    rec.returned_uris = uris;
                    rec.meta = meta;
                    ok_tool_value(plan)
                }
                Err(e) => {
                    rec.status_code = 500;
                    rec.ok = false;
                    rec.error_message = Some(e.to_string());
                    err_tool_value(e)
                }
            };
            finish_log(invocations, rec, start);
            Ok(resp)
        }
        "memory_search" => {
            let q = args.get("query").and_then(Value::as_str).unwrap_or("");
            let proj = args.get("project").and_then(Value::as_str);
            let prefix = args.get("uri_prefix").and_then(Value::as_str);
            let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(10) as usize;
            rec.project = proj.map(String::from);
            rec.query_text = if !q.is_empty() {
                Some(q.to_string())
            } else {
                prefix.map(|p| format!("prefix:{p}"))
            };
            rec.meta = json!({ "uri_prefix": prefix, "limit": limit });
            let resp = match engine.search(&ns, proj, prefix, q, limit) {
                Ok(claims) => {
                    rec.result_count = claims.len();
                    rec.returned_uris = claims.iter().take(20).map(|c| c.uri.clone()).collect();
                    ok_tool_value(json!({ "claims": claims }))
                }
                Err(e) => {
                    rec.status_code = 500;
                    rec.ok = false;
                    rec.error_message = Some(e.to_string());
                    err_tool_value(e)
                }
            };
            finish_log(invocations, rec, start);
            Ok(resp)
        }
        "memory_get" => {
            let id = match args.get("id_or_uri").and_then(Value::as_str) {
                Some(v) => v,
                None => {
                    rec.status_code = 400;
                    rec.ok = false;
                    rec.error_message = Some("missing id_or_uri".into());
                    finish_log(invocations, rec, start);
                    return Err((-32602, "missing id_or_uri".into()));
                }
            };
            rec.query_text = Some(id.to_string());
            let resp = match engine.get_claim(id, &ns) {
                Ok(detail) => {
                    rec.result_count = 1;
                    rec.returned_uris = vec![detail.claim.uri.clone()];
                    ok_tool_value(detail)
                }
                Err(e) => {
                    rec.status_code = 404;
                    rec.ok = false;
                    rec.error_message = Some(e.to_string());
                    err_tool_value(e)
                }
            };
            finish_log(invocations, rec, start);
            Ok(resp)
        }
        "memory_propose" => {
            let mut req: BatchProposalRequest = match serde_json::from_value(args) {
                Ok(v) => v,
                Err(e) => {
                    let msg = format!("invalid proposal batch: {e}");
                    rec.status_code = 400;
                    rec.ok = false;
                    rec.error_message = Some(msg.clone());
                    finish_log(invocations, rec, start);
                    return Err((-32602, msg));
                }
            };
            if req.actor_id.is_empty() || req.actor_id == "agent" {
                req.actor_id = caller_id.to_string();
            }
            rec.namespace = req.namespace.clone();
            let proposal_count = req.proposals.len();
            let resp = match engine.submit_batch(&req) {
                Ok(res) => {
                    rec.result_count = res.outcomes.len();
                    rec.meta = json!({
                        "batch_id": res.batch_id,
                        "actor_role": req.actor_role.as_str(),
                        "proposal_count": proposal_count,
                        "verdicts": res.outcomes.iter().map(|o| o.verdict.as_str()).collect::<Vec<_>>(),
                    });
                    ok_tool_value(res)
                }
                Err(e) => {
                    rec.status_code = 400;
                    rec.ok = false;
                    rec.error_message = Some(e.to_string());
                    err_tool_value(e)
                }
            };
            finish_log(invocations, rec, start);
            Ok(resp)
        }
        "memory_explain" => {
            let q = match args.get("query").and_then(Value::as_str) {
                Some(v) => v,
                None => {
                    rec.status_code = 400;
                    rec.ok = false;
                    rec.error_message = Some("missing query".into());
                    finish_log(invocations, rec, start);
                    return Err((-32602, "missing query".into()));
                }
            };
            let ctx: ResolveContext = match args
                .get("context")
                .cloned()
                .map(serde_json::from_value)
                .transpose()
            {
                Ok(v) => v.unwrap_or_else(|| ResolveContext {
                    scope: Scope::default(),
                    ..ResolveContext::default()
                }),
                Err(e) => {
                    let msg = format!("invalid context: {e}");
                    rec.status_code = 400;
                    rec.ok = false;
                    rec.error_message = Some(msg.clone());
                    finish_log(invocations, rec, start);
                    return Err((-32602, msg));
                }
            };
            rec.namespace = ctx.scope.namespace.clone();
            rec.project = ctx.scope.project.clone();
            rec.query_text = Some(q.to_string());
            let resp = match engine.explain(q, &ctx, None) {
                Ok(report) => {
                    rec.result_count = report.entries.len();
                    rec.returned_uris = report
                        .entries
                        .iter()
                        .take(20)
                        .map(|e| e.claim.uri.clone())
                        .collect();
                    ok_tool_value(report)
                }
                Err(e) => {
                    rec.status_code = 500;
                    rec.ok = false;
                    rec.error_message = Some(e.to_string());
                    err_tool_value(e)
                }
            };
            finish_log(invocations, rec, start);
            Ok(resp)
        }
        "memory_undo_batch" => {
            let bid = match args.get("batch_id").and_then(Value::as_str) {
                Some(v) => v,
                None => {
                    rec.status_code = 400;
                    rec.ok = false;
                    rec.error_message = Some("missing batch_id".into());
                    finish_log(invocations, rec, start);
                    return Err((-32602, "missing batch_id".into()));
                }
            };
            let reason = args
                .get("reason")
                .and_then(Value::as_str)
                .unwrap_or("undo via MCP");
            rec.query_text = Some(bid.to_string());
            let resp = match engine.undo_batch(bid, caller_id, reason) {
                Ok(res) => {
                    rec.result_count = res.reverted_claim_ids.len();
                    rec.meta = json!({ "conflicts": res.conflicts.len() });
                    ok_tool_value(res)
                }
                Err(e) => {
                    rec.status_code = 400;
                    rec.ok = false;
                    rec.error_message = Some(e.to_string());
                    err_tool_value(e)
                }
            };
            finish_log(invocations, rec, start);
            Ok(resp)
        }
        "memory_lifecycle" => {
            let cid = match args.get("claim_id").and_then(Value::as_str) {
                Some(v) => v,
                None => {
                    rec.status_code = 400;
                    rec.ok = false;
                    rec.error_message = Some("missing claim_id".into());
                    finish_log(invocations, rec, start);
                    return Err((-32602, "missing claim_id".into()));
                }
            };
            let act = match args.get("action").and_then(Value::as_str) {
                Some(v) => v,
                None => {
                    rec.status_code = 400;
                    rec.ok = false;
                    rec.error_message = Some("missing action".into());
                    finish_log(invocations, rec, start);
                    return Err((-32602, "missing action".into()));
                }
            };
            let status = match act {
                "archive" => ClaimStatus::Archived,
                "revoke" => ClaimStatus::Revoked,
                "purge" => ClaimStatus::Purged,
                _ => {
                    let msg = format!("unknown action: {act}");
                    rec.status_code = 400;
                    rec.ok = false;
                    rec.error_message = Some(msg.clone());
                    finish_log(invocations, rec, start);
                    return Err((-32602, msg));
                }
            };
            let role: ActorRole = args
                .get("actor_role")
                .cloned()
                .map(serde_json::from_value)
                .transpose()
                .unwrap_or(None)
                .unwrap_or(ActorRole::User);
            let reason = args.get("reason").and_then(Value::as_str).unwrap_or(act);
            rec.query_text = Some(format!("{act}:{cid}"));
            let resp = match engine.transition_status(cid, status, role, caller_id, reason) {
                Ok((c, seq)) => {
                    rec.result_count = 1;
                    rec.returned_uris = vec![c.uri.clone()];
                    rec.meta = json!({ "action": act, "change_seq": seq });
                    ok_tool_value(json!({ "claim": c, "change_seq": seq }))
                }
                Err(e) => {
                    rec.status_code = 400;
                    rec.ok = false;
                    rec.error_message = Some(e.to_string());
                    err_tool_value(e)
                }
            };
            finish_log(invocations, rec, start);
            Ok(resp)
        }
        "memory_maintain" => {
            let days = args.get("undo_retention_days").and_then(Value::as_u64);
            let pruned_invocations = invocations.map_or(0, InvocationLogger::prune);
            let resp = match engine.maintain(days) {
                Ok(report) => {
                    rec.meta = json!({ "pruned_invocations": pruned_invocations });
                    ok_tool_value(report)
                }
                Err(e) => {
                    rec.status_code = 500;
                    rec.ok = false;
                    rec.error_message = Some(e.to_string());
                    err_tool_value(e)
                }
            };
            finish_log(invocations, rec, start);
            Ok(resp)
        }
        _ => {
            let msg = format!("unknown tool: {name}");
            rec.status_code = 404;
            rec.ok = false;
            rec.error_message = Some(msg.clone());
            finish_log(invocations, rec, start);
            Err((-32602, msg))
        }
    }
}
