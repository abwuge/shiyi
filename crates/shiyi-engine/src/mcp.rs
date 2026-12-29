//! Shared MCP JSON-RPC handler for Shiyi.

use std::{sync::OnceLock, time::Instant};

use serde_json::{Value, json};

use crate::{
    ActorRole, AuditOptions, BatchProposalRequest, ClaimStatus, ContextPlan, DEFAULT_NAMESPACE,
    InvocationQuery, MemoryEngine, ORGANIZE_SKILL, ResolveContext, ResolveEvent,
    audit::audit_memory,
    telemetry::{InvocationLogger, InvocationRecord, summarize_resolve_plan},
    text::now_ms,
};

const MCP_INSTRUCTIONS: &str = include_str!("../assets/mcp_instructions.md");
static TOOL_SCHEMAS: OnceLock<Vec<Value>> = OnceLock::new();

impl crate::runtime::LocalRuntime {
    pub fn resolve_hook(
        &self,
        ctx: &ResolveContext,
        event: &ResolveEvent,
    ) -> crate::Result<ContextPlan> {
        let start = Instant::now();
        let result = self.engine.resolve(ctx, event);
        if let Some(logger) = &self.invocations {
            let mut rec = InvocationRecord {
                transport: "hook".into(),
                operation: "memory_resolve".into(),
                caller_id: "local-hook".into(),
                latency_ms: start.elapsed().as_millis() as u64,
                ..InvocationRecord::default()
            };
            fill_resolve_record(&mut rec, ctx, event, &result);
            logger.record(rec);
        }
        result
    }
}

fn fill_resolve_record(
    rec: &mut InvocationRecord,
    ctx: &ResolveContext,
    event: &ResolveEvent,
    res: &crate::Result<ContextPlan>,
) {
    rec.namespace = ctx.scope.namespace.clone();
    rec.project = ctx.scope.project.clone();
    rec.agent = ctx.scope.agent.clone();
    rec.event_kind = Some(event.kind.as_str().into());
    rec.tool_name = event.tool_name.clone();
    rec.query_text = event.text.clone();
    match res {
        Ok(plan) => {
            (rec.result_count, rec.returned_keys, rec.meta) = summarize_resolve_plan(plan);
            (rec.status_code, rec.ok) = (200, true);
        }
        Err(e) => {
            (rec.status_code, rec.ok, rec.error_message) = (500, false, Some(e.to_string()));
        }
    }
}

pub fn handle_mcp_request(
    engine: &MemoryEngine,
    invocations: Option<&InvocationLogger>,
    transport: &str,
    caller_id: &str,
    oauth_scope: Option<&str>,
    body: Value,
) -> Option<Value> {
    let id = body.get("id").cloned();
    let method = opt_str(&body, "method").unwrap_or("");
    let params = body.get("params").cloned().unwrap_or_else(|| json!({}));
    if id.is_none() && method.starts_with("notifications/") {
        return None;
    }
    let result = match method {
        "initialize" => Ok(json!({
            "protocolVersion": opt_str(&params, "protocolVersion").unwrap_or("2025-03-26"),
            "capabilities": { "tools": { "listChanged": false } },
            "serverInfo": { "name": "shiyi", "version": crate::VERSION },
            "instructions": MCP_INSTRUCTIONS
        })),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({ "tools": tool_definitions(oauth_scope) })),
        "tools/call" => handle_tool_call(engine, invocations, transport, caller_id, &params),
        _ => Err((-32601, format!("method not found: {method}"))),
    };
    Some(match result {
        Ok(res) => json!({ "jsonrpc": "2.0", "id": id, "result": res }),
        Err((code, message)) => {
            json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
        }
    })
}

fn tool_definitions(oauth_scope: Option<&str>) -> Vec<Value> {
    let mut tools = TOOL_SCHEMAS
        .get_or_init(|| {
            serde_json::from_str(include_str!("../assets/mcp_tools.json"))
                .expect("valid mcp_tools.json")
        })
        .clone();
    if let Some(scope) = oauth_scope {
        let schemes = json!([{ "type": "oauth2", "scopes": [scope] }]);
        for tool in &mut tools {
            tool["securitySchemes"] = schemes.clone();
            tool["_meta"] = json!({ "securitySchemes": schemes });
        }
    }
    tools
}

fn ok_tool<T: serde::Serialize>(val: T) -> Value {
    let payload = serde_json::to_value(val).unwrap();
    let text = serde_json::to_string_pretty(&payload).unwrap_or_default();
    json!({ "content": [{ "type": "text", "text": text }], "structuredContent": payload, "isError": false })
}

fn err_tool(msg: impl ToString) -> Value {
    json!({ "content": [{ "type": "text", "text": msg.to_string() }], "isError": true })
}

enum ToolErr {
    Rpc(u16, i64, String),
    App(u16, String),
}

fn app_err(code: u16) -> impl FnOnce(crate::CoreError) -> ToolErr {
    move |e| ToolErr::App(code, e.to_string())
}

fn opt_str<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str)
}

fn req_str<'a>(args: &'a Value, key: &str) -> Result<&'a str, ToolErr> {
    opt_str(args, key).ok_or_else(|| ToolErr::Rpc(400, -32602, format!("missing {key}")))
}

fn parse_ctx(args: &Value) -> Result<ResolveContext, ToolErr> {
    args.get("context")
        .cloned()
        .map(serde_json::from_value)
        .transpose()
        .map(Option::unwrap_or_default)
        .map_err(|e| ToolErr::Rpc(400, -32602, format!("invalid context: {e}")))
}

fn handle_tool_call(
    engine: &MemoryEngine,
    invocations: Option<&InvocationLogger>,
    transport: &str,
    caller_id: &str,
    params: &Value,
) -> Result<Value, (i64, String)> {
    let start = Instant::now();
    let name = opt_str(params, "name").ok_or((-32602, "missing tool name".into()))?;
    let args = params
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| json!({}));
    if name == "memory_invocations" {
        return Ok(handle_invocations_tool(invocations, &args));
    }
    let ns = opt_str(&args, "namespace")
        .unwrap_or(DEFAULT_NAMESPACE)
        .to_string();
    let mut rec = InvocationRecord {
        transport: transport.into(),
        operation: name.into(),
        caller_id: caller_id.into(),
        namespace: ns.clone(),
        status_code: 200,
        ok: true,
        meta: json!({}),
        ..InvocationRecord::default()
    };
    let ret = match dispatch_tool(engine, invocations, caller_id, name, &ns, args, &mut rec) {
        Ok(val) => Ok(val),
        Err(ToolErr::App(s, msg)) => {
            (rec.status_code, rec.ok, rec.error_message) = (s, false, Some(msg.clone()));
            Ok(err_tool(msg))
        }
        Err(ToolErr::Rpc(s, code, msg)) => {
            (rec.status_code, rec.ok, rec.error_message) = (s, false, Some(msg.clone()));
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
        return err_tool("invocation logging is disabled on this server");
    };
    let since_ms = args
        .get("since_hours")
        .and_then(Value::as_i64)
        .map(|h| now_ms().saturating_sub(h.saturating_mul(3_600_000)));
    if opt_str(args, "mode") == Some("recent") {
        let mut q: InvocationQuery = serde_json::from_value(args.clone()).unwrap_or_default();
        (q.since_ms, q.limit) = (since_ms, Some(q.limit.unwrap_or(30).clamp(1, 200)));
        return logger
            .list(&q)
            .map_or_else(err_tool, |entries| ok_tool(json!({ "entries": entries })));
    }
    let top_n = args
        .get("limit")
        .and_then(Value::as_u64)
        .unwrap_or(20)
        .clamp(1, 100) as usize;
    logger.stats(since_ms, top_n).map_or_else(err_tool, ok_tool)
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
            let res = engine.resolve(&ctx, &ev);
            fill_resolve_record(rec, &ctx, &ev, &res);
            res.map(ok_tool).map_err(app_err(500))
        }
        "memory_search" => {
            let (q, proj, prefix) = (
                opt_str(&args, "query").unwrap_or(""),
                opt_str(&args, "project"),
                opt_str(&args, "key_prefix"),
            );
            let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(10) as usize;
            rec.project = proj.map(String::from);
            rec.query_text = (!q.is_empty())
                .then(|| q.into())
                .or_else(|| prefix.map(|p| format!("prefix:{p}")));
            rec.meta = json!({ "key_prefix": prefix, "limit": limit });
            let claims = engine
                .search(ns, proj, prefix, q, limit)
                .map_err(app_err(500))?;
            rec.result_count = claims.len();
            rec.returned_keys = claims.iter().take(20).map(|c| c.key.clone()).collect();
            Ok(ok_tool(json!({ "claims": claims })))
        }
        "memory_get" => {
            let id = req_str(&args, "id_or_key")?;
            rec.query_text = Some(id.into());
            let detail = engine.get_claim(id, ns).map_err(app_err(404))?;
            (rec.result_count, rec.returned_keys) = (1, vec![detail.claim.key.clone()]);
            Ok(ok_tool(detail))
        }
        "memory_propose" => {
            let mut req: BatchProposalRequest = serde_json::from_value(args)
                .map_err(|e| ToolErr::Rpc(400, -32602, format!("invalid proposal batch: {e}")))?;
            if req.actor_id.is_empty() || req.actor_id == "agent" {
                req.actor_id = caller_id.into();
            }
            rec.namespace = req.namespace.clone();
            let res = engine.submit_batch(&req).map_err(app_err(400))?;
            rec.result_count = res.outcomes.len();
            rec.meta = json!({
                "batch_id": res.batch_id, "actor_role": req.actor_role.as_str(), "proposal_count": req.proposals.len(),
                "verdicts": res.outcomes.iter().map(|o| o.verdict.as_str()).collect::<Vec<_>>(),
            });
            Ok(ok_tool(res))
        }
        "memory_explain" => {
            let (q, ctx) = (req_str(&args, "query")?, parse_ctx(&args)?);
            (rec.namespace, rec.project, rec.query_text) = (
                ctx.scope.namespace.clone(),
                ctx.scope.project.clone(),
                Some(q.into()),
            );
            let report = engine.explain(q, &ctx).map_err(app_err(500))?;
            rec.result_count = report.entries.len();
            rec.returned_keys = report
                .entries
                .iter()
                .take(20)
                .map(|e| e.claim.key.clone())
                .collect();
            Ok(ok_tool(report))
        }
        "memory_undo_batch" => {
            let bid = req_str(&args, "batch_id")?;
            let reason = opt_str(&args, "reason").unwrap_or("undo via MCP");
            rec.query_text = Some(bid.into());
            let res = engine
                .undo_batch(bid, caller_id, reason)
                .map_err(app_err(400))?;
            (rec.result_count, rec.meta) = (
                res.reverted_claim_ids.len(),
                json!({ "conflicts": res.conflicts.len() }),
            );
            Ok(ok_tool(res))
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
            let reason = opt_str(&args, "reason").unwrap_or(act);
            rec.query_text = Some(format!("{act}:{cid}"));
            let (c, seq) = engine
                .transition_status(cid, status, role, caller_id, reason)
                .map_err(app_err(400))?;
            (rec.result_count, rec.returned_keys, rec.meta) = (
                1,
                vec![c.key.clone()],
                json!({ "action": act, "change_seq": seq }),
            );
            Ok(ok_tool(json!({ "claim": c, "change_seq": seq })))
        }
        "memory_maintain" => {
            rec.meta =
                json!({ "pruned_invocations": invocations.map_or(0, InvocationLogger::prune) });
            Ok(ok_tool(
                engine
                    .maintain(args.get("undo_retention_days").and_then(Value::as_u64))
                    .map_err(app_err(500))?,
            ))
        }
        "memory_audit" => {
            let include_guide = args.get("include_guide").and_then(Value::as_bool) != Some(false);
            let opts: AuditOptions = serde_json::from_value(args)
                .map_err(|e| ToolErr::Rpc(400, -32602, format!("invalid audit options: {e}")))?;
            (rec.namespace, rec.project) = (
                opts.namespace.clone().unwrap_or_else(|| ns.into()),
                opts.project.clone(),
            );
            let report = audit_memory(engine, &opts).map_err(app_err(500))?;
            rec.result_count = report.summary.active_claims;
            let payload = if include_guide {
                json!({ "report": report, "guide": ORGANIZE_SKILL })
            } else {
                json!({ "report": report })
            };
            Ok(ok_tool(payload))
        }
        _ => Err(ToolErr::Rpc(404, -32602, format!("unknown tool: {name}"))),
    }
}
