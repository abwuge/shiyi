//! Unified remote/local backend for `shiyi hook` and `shiyi mcp`.

#[cfg(feature = "remote")]
mod remote;
#[cfg(feature = "remote")]
pub use remote::*;

use std::path::PathBuf;

use serde_json::{Value, json};
use shiyi_proto::{EventKind, ResolveContext, ResolveEvent, redact_secrets};

use crate::config::ResolvedClientConfig;
use crate::ledger::{ClientLedgerState, PackedDelivery};

pub fn rpc_error(id: Option<Value>, code: i64, msg: impl Into<String>) -> Value {
    json!({ "jsonrpc": "2.0", "id": id.unwrap_or(Value::Null), "error": { "code": code, "message": msg.into() } })
}

pub struct Backend {
    #[cfg(feature = "remote")]
    http: reqwest::Client,
    #[cfg(feature = "remote")]
    config: ResolvedClientConfig,
    #[cfg(all(unix, feature = "remote"))]
    pub(crate) spawn_relay: bool,
    #[cfg(feature = "local")]
    runtime: shiyi_engine::runtime::LocalRuntime,
    ledger_path: PathBuf,
    ledger: ClientLedgerState,
}

impl Backend {
    pub fn open(cfg: &ResolvedClientConfig, _long_lived: bool) -> Result<Self, String> {
        let ledger_path = cfg.state_dir.join("ledger.json");
        Ok(Self {
            ledger: ClientLedgerState::load(&ledger_path),
            ledger_path,
            #[cfg(feature = "local")]
            runtime: cfg.runtime.open(_long_lived)?,
            #[cfg(feature = "remote")]
            http: remote::build_http(&cfg.url)?,
            #[cfg(feature = "remote")]
            config: cfg.clone(),
            #[cfg(all(unix, feature = "remote"))]
            spawn_relay: false,
        })
    }

    pub async fn resolve_and_pack(
        &mut self,
        session_id: &str,
        ctx: &ResolveContext,
        mut event: ResolveEvent,
    ) -> PackedDelivery {
        event.text = event.text.take().map(|t| redact_secrets(&t));
        let l = &self.ledger;
        #[cfg(feature = "remote")]
        let res = {
            let ttl = self.config.tool_sync_secs.saturating_mul(1000);
            let fresh = l.tool_rules_fresh(&ctx.scope.namespace, ttl);
            let tool = event.kind == EventKind::ToolCall;
            if tool && fresh && !l.may_match_tool_call(ctx, &event) {
                return PackedDelivery::default();
            }
            if fresh || (!tool && l.last_change_seq > 0) {
                event.last_change_seq.get_or_insert(l.last_change_seq);
            }
            self.resolve_remote(ctx, &event).await
        };
        #[cfg(feature = "local")]
        let res = {
            event.last_change_seq.get_or_insert(l.last_change_seq);
            let plan = self.runtime.resolve_hook(ctx, &event).ok();
            plan.map(|p| (p, None))
        };
        let ledger = &mut self.ledger;
        let (plan, server_version, stale) = match res {
            Some((plan, ver)) => (plan, ver, false),
            None if event.kind == EventKind::Boot => (ledger.cached_boot_plan(), None, true),
            None => return PackedDelivery::default(),
        };
        let mut packed = ledger.pack_plan(session_id, ctx, event.kind, &plan, stale);
        packed.server_version = server_version;
        ledger.save(&self.ledger_path);
        packed
    }

    #[cfg(feature = "local")]
    pub async fn handle_rpc(&self, body: Value) -> Option<Value> {
        self.runtime
            .dispatch_mcp("mcp", "local-stdio".into(), None, body)
            .await
            .unwrap_or_else(|e| Some(rpc_error(None, -32000, e)))
    }

    pub fn diagnostics(&mut self, session_id: &str, push: Option<String>) -> Vec<String> {
        let l = &mut self.ledger;
        if let Some(hint) = push {
            let list = l.pending_diagnostics.entry(session_id.into()).or_default();
            if list.len() < 4 && !list.contains(&hint) {
                list.push(hint);
                l.save(&self.ledger_path);
            }
            return Vec::new();
        }
        let hints = l.pending_diagnostics.remove(session_id).unwrap_or_default();
        if !hints.is_empty() {
            l.save(&self.ledger_path);
        }
        hints
    }
}
