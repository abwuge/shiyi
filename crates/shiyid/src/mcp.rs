use std::{sync::OnceLock, time::Instant};

use serde_json::{Value, json};
use shiyi_core::{
    ActorRole, BatchProposalRequest, ClaimStatus, DEFAULT_NAMESPACE, MemoryEngine, ResolveContext,
    ResolveEvent, text::now_ms,
};

use shiyi_oauth::OAUTH_SCOPE;
use shiyi_telemetry::{
    InvocationLogger, InvocationQuery, InvocationRecord, summarize_resolve_plan,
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

static TOOL_SCHEMAS: OnceLock<Vec<Value>> = OnceLock::new();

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

fn tool_definitions(oauth_enabled: bool) -> Vec<Value> {
    let mut tools = TOOL_SCHEMAS
        .get_or_init(|| {
            serde_json::from_str(include_str!("../assets/mcp_tools.json"))
                .expect("valid mcp_tools.json")
        })
        .clone();
    if oauth_enabled {
        let schemes = json!([{ "type": "oauth2", "scopes": [OAUTH_SCOPE] }]);
        for tool in &mut tools {
            tool["securitySchemes"] = schemes.clone();
            tool["_meta"] = json!({ "securitySchemes": schemes });
        }
    }
    tools
}

fn ok_tool_value<T: serde::Serialize>(val: T) -> Value {
    let payload = serde_json::to_value(val).unwrap();
    let text = serde_json::to_string_pretty(&payload).unwrap_or_default();
    json!({ "content": [{ "type": "text", "text": text }], "structuredContent": payload, "isError": false })
}

fn err_tool_value(msg: impl ToString) -> Value {
    json!({ "content": [{ "type": "text", "text": msg.to_string() }], "isError": true })
}

enum ToolErr {
    Rpc(u16, i64, String),
    App(u16, String),
}

fn req_str<'a>(args: &'a Value, key: &str) -> Result<&'a str, ToolErr> {
    args.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| ToolErr::Rpc(400, -32602, format!("missing {key}")))
}

fn parse_ctx(args: &Value) -> Result<ResolveContext, ToolErr> {
    args.get("context")
        .cloned()
        .map(serde_json::from_value)
        .transpose()
        .map(|v| v.unwrap_or_default())
        .map_err(|e| ToolErr::Rpc(400, -32602, format!("invalid context: {e}")))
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
    if name == "memory_invocations" {
        return Ok(handle_invocations_tool(invocations, &args));
    }

    let ns = args
        .get("namespace")
        .and_then(Value::as_str)
        .unwrap_or(DEFAULT_NAMESPACE)
        .to_string();
    let mut rec = InvocationRecord {
        transport: "mcp".into(),
        operation: name.into(),
        caller_id: caller_id.into(),
        namespace: ns.clone(),
        status_code: 200,
        ok: true,
        meta: json!({}),
        ..InvocationRecord::default()
    };

    let outcome = dispatch_tool(engine, invocations, caller_id, name, &ns, args, &mut rec);
    let ret = match outcome {
        Ok(val) => Ok(val),
        Err(ToolErr::App(status, msg)) => {
            rec.status_code = status;
            rec.ok = false;
            rec.error_message = Some(msg.clone());
            Ok(err_tool_value(msg))
        }
        Err(ToolErr::Rpc(status, code, msg)) => {
            rec.status_code = status;
            rec.ok = false;
            rec.error_message = Some(msg.clone());
            Err((code, msg))
        }
    };
    if let Some(logger) = invocations {
        rec.latency_ms = start.elapsed().as_millis() as u64;
        logger.record(rec);
    }
    ret
}

fn handle_invocations_tool(invocations: Option<&InvocationLogger>, args: &Value) -> Value {
    let Some(logger) = invocations else {
        return err_tool_value("invocation logging is disabled on this server");
    };
    let since_ms = args
        .get("since_hours")
        .and_then(Value::as_i64)
        .map(|h| now_ms().saturating_sub(h.saturating_mul(3_600_000)));
    if args.get("mode").and_then(Value::as_str) == Some("recent") {
        let s = |k| args.get(k).and_then(Value::as_str).map(String::from);
        let q = InvocationQuery {
            since_ms,
            operation: s("operation"),
            transport: s("transport"),
            project: s("project"),
            event_kind: s("event_kind"),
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
        return match logger.list(&q) {
            Ok(entries) => ok_tool_value(json!({ "entries": entries })),
            Err(e) => err_tool_value(e),
        };
    }
    let top_n = args
        .get("limit")
        .and_then(Value::as_u64)
        .unwrap_or(20)
        .clamp(1, 100) as usize;
    match logger.stats(since_ms, top_n) {
        Ok(stats) => ok_tool_value(stats),
        Err(e) => err_tool_value(e),
    }
}

fn dispatch_tool(
    engine: &MemoryEngine,
    invocations: Option<&InvocationLogger>,
    caller_id: &str,
    name: &str,
    ns: &str,
    args: Value,
    rec: &mut InvocationRecord,
) -> Result<Value, ToolErr> {
    match name {
        "memory_resolve" => {
            let ctx = parse_ctx(&args)?;
            let ev: ResolveEvent =
                serde_json::from_value(args.get("event").cloned().unwrap_or_else(|| json!({})))
                    .map_err(|e| ToolErr::Rpc(400, -32602, format!("invalid event: {e}")))?;
            rec.namespace = ctx.scope.namespace.clone();
            rec.project = ctx.scope.project.clone();
            rec.agent = ctx.scope.agent.clone();
            rec.event_kind = Some(ev.kind.as_str().into());
            rec.tool_name = ev.tool_name.clone();
            rec.query_text = ev.text.clone();
            let plan = engine
                .resolve(&ctx, &ev)
                .map_err(|e| ToolErr::App(500, e.to_string()))?;
            let (cnt, uris, meta) = summarize_resolve_plan(&plan);
            rec.result_count = cnt;
            rec.returned_uris = uris;
            rec.meta = meta;
            Ok(ok_tool_value(plan))
        }
        "memory_search" => {
            let q = args.get("query").and_then(Value::as_str).unwrap_or("");
            let proj = args.get("project").and_then(Value::as_str);
            let prefix = args.get("uri_prefix").and_then(Value::as_str);
            let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(10) as usize;
            rec.project = proj.map(String::from);
            rec.query_text = if !q.is_empty() {
                Some(q.into())
            } else {
                prefix.map(|p| format!("prefix:{p}"))
            };
            rec.meta = json!({ "uri_prefix": prefix, "limit": limit });
            let claims = engine
                .search(ns, proj, prefix, q, limit)
                .map_err(|e| ToolErr::App(500, e.to_string()))?;
            rec.result_count = claims.len();
            rec.returned_uris = claims.iter().take(20).map(|c| c.uri.clone()).collect();
            Ok(ok_tool_value(json!({ "claims": claims })))
        }
        "memory_get" => {
            let id = req_str(&args, "id_or_uri")?;
            rec.query_text = Some(id.into());
            let detail = engine
                .get_claim(id, ns)
                .map_err(|e| ToolErr::App(404, e.to_string()))?;
            rec.result_count = 1;
            rec.returned_uris = vec![detail.claim.uri.clone()];
            Ok(ok_tool_value(detail))
        }
        "memory_propose" => {
            let mut req: BatchProposalRequest = serde_json::from_value(args)
                .map_err(|e| ToolErr::Rpc(400, -32602, format!("invalid proposal batch: {e}")))?;
            if req.actor_id.is_empty() || req.actor_id == "agent" {
                req.actor_id = caller_id.into();
            }
            rec.namespace = req.namespace.clone();
            let res = engine
                .submit_batch(&req)
                .map_err(|e| ToolErr::App(400, e.to_string()))?;
            rec.result_count = res.outcomes.len();
            rec.meta = json!({
                "batch_id": res.batch_id,
                "actor_role": req.actor_role.as_str(),
                "proposal_count": req.proposals.len(),
                "verdicts": res.outcomes.iter().map(|o| o.verdict.as_str()).collect::<Vec<_>>(),
            });
            Ok(ok_tool_value(res))
        }
        "memory_explain" => {
            let q = req_str(&args, "query")?;
            let ctx = parse_ctx(&args)?;
            rec.namespace = ctx.scope.namespace.clone();
            rec.project = ctx.scope.project.clone();
            rec.query_text = Some(q.into());
            let report = engine
                .explain(q, &ctx, None)
                .map_err(|e| ToolErr::App(500, e.to_string()))?;
            rec.result_count = report.entries.len();
            rec.returned_uris = report
                .entries
                .iter()
                .take(20)
                .map(|e| e.claim.uri.clone())
                .collect();
            Ok(ok_tool_value(report))
        }
        "memory_undo_batch" => {
            let bid = req_str(&args, "batch_id")?;
            let reason = args
                .get("reason")
                .and_then(Value::as_str)
                .unwrap_or("undo via MCP");
            rec.query_text = Some(bid.into());
            let res = engine
                .undo_batch(bid, caller_id, reason)
                .map_err(|e| ToolErr::App(400, e.to_string()))?;
            rec.result_count = res.reverted_claim_ids.len();
            rec.meta = json!({ "conflicts": res.conflicts.len() });
            Ok(ok_tool_value(res))
        }
        "memory_lifecycle" => {
            let (cid, act) = (req_str(&args, "claim_id")?, req_str(&args, "action")?);
            let status = match act {
                "archive" => ClaimStatus::Archived,
                "revoke" => ClaimStatus::Revoked,
                "purge" => ClaimStatus::Purged,
                _ => return Err(ToolErr::Rpc(400, -32602, format!("unknown action: {act}"))),
            };
            let role: ActorRole = args
                .get("actor_role")
                .cloned()
                .and_then(|v| serde_json::from_value(v).ok())
                .unwrap_or(ActorRole::User);
            let reason = args.get("reason").and_then(Value::as_str).unwrap_or(act);
            rec.query_text = Some(format!("{act}:{cid}"));
            let (c, seq) = engine
                .transition_status(cid, status, role, caller_id, reason)
                .map_err(|e| ToolErr::App(400, e.to_string()))?;
            rec.result_count = 1;
            rec.returned_uris = vec![c.uri.clone()];
            rec.meta = json!({ "action": act, "change_seq": seq });
            Ok(ok_tool_value(json!({ "claim": c, "change_seq": seq })))
        }
        "memory_maintain" => {
            let pruned_inv = invocations.map_or(0, InvocationLogger::prune);
            let report = engine
                .maintain(args.get("undo_retention_days").and_then(Value::as_u64))
                .map_err(|e| ToolErr::App(500, e.to_string()))?;
            rec.meta = json!({ "pruned_invocations": pruned_inv });
            Ok(ok_tool_value(report))
        }
        _ => Err(ToolErr::Rpc(404, -32602, format!("unknown tool: {name}"))),
    }
}
