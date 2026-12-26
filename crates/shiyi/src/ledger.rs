use std::{
    collections::BTreeMap,
    fs,
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};
use shiyi_proto::{
    Claim, ContextAction, ContextPlan, DEFAULT_TOTAL_TOKEN_BUDGET, DirectiveLevel, EventKind,
    PlannedItem, ResolveContext, ResolveEvent, estimate_tokens,
};
use uuid::Uuid;

const MAX_TRACKED_SESSIONS: usize = 64;

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

#[derive(Default)]
pub struct PackedDelivery {
    pub prompt_block: Option<String>,
    pub delivered_ids: Vec<String>,
    pub truncated_ids: Vec<String>,
    pub actions: Vec<ContextAction>,
    pub stale_cache: bool,
    pub server_version: Option<String>,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ClientLedgerState {
    pub last_change_seq: u64,
    pub sessions: BTreeMap<String, BTreeMap<String, u64>>,
    pub cached_items: BTreeMap<String, PlannedItem>,
    pub pending_diagnostics: BTreeMap<String, Vec<String>>,
    pub tool_rules_ns: String,
    pub tool_rules_seq: Option<u64>,
    pub tool_rules_synced_ms: u64,
    pub tool_rules: Vec<Claim>,
}

impl ClientLedgerState {
    pub fn load(path: &Path) -> Self {
        fs::read(path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) {
        if let Some(p) = path.parent() {
            let _ = fs::create_dir_all(p);
        }
        let tmp = path.with_extension(format!("{}.{}.tmp", std::process::id(), Uuid::now_v7()));
        if let Ok(b) = serde_json::to_vec(self)
            && fs::write(&tmp, b).is_ok()
            && fs::rename(&tmp, path).is_err()
        {
            let _ = fs::remove_file(&tmp);
        }
    }

    pub fn update_tool_rules(&mut self, ns: &str, seq: u64, rules: Option<Vec<Claim>>) {
        if let Some(r) = rules {
            self.tool_rules_ns = ns.into();
            self.tool_rules_seq = Some(seq);
            self.tool_rules_synced_ms = now_ms();
            self.tool_rules = r;
        } else if self.tool_rules_ns == ns && self.tool_rules_seq == Some(seq) {
            self.tool_rules_synced_ms = now_ms();
        }
        self.last_change_seq = self.last_change_seq.max(seq);
    }

    pub fn pack_plan(
        &mut self,
        session_id: &str,
        ctx: &ResolveContext,
        event_kind: EventKind,
        plan: &ContextPlan,
        stale_cache: bool,
    ) -> PackedDelivery {
        let budget = ctx.total_token_budget.unwrap_or(DEFAULT_TOTAL_TOKEN_BUDGET);
        for inv in &plan.invalidations {
            if matches!(
                inv.kind.as_str(),
                "archived" | "revoked" | "purged" | "superseded"
            ) {
                self.cached_items.remove(&inv.claim_id);
            }
            for d in self.sessions.values_mut() {
                if d.get(&inv.claim_id).is_some_and(|&r| r < inv.rev) {
                    d.remove(&inv.claim_id);
                }
            }
        }
        if !stale_cache {
            self.update_tool_rules(
                &ctx.scope.namespace,
                plan.change_seq,
                plan.tool_rules.clone(),
            );
        }
        let delivered = self.sessions.entry(session_id.into()).or_default();
        let (mut lines, mut delivered_ids, mut truncated_ids, mut used) =
            (Vec::new(), Vec::new(), Vec::new(), 0usize);
        for item in plan.required.iter().chain(&plan.suggestions) {
            self.cached_items
                .insert(item.claim_id.clone(), item.clone());
            let re_remind = event_kind == EventKind::ToolCall
                || (event_kind == EventKind::ToolResult && item.is_diagnostic)
                || item.directive_level == DirectiveLevel::MandatoryBlock;
            if delivered.get(&item.claim_id) == Some(&item.rev) && !re_remind {
                continue;
            }
            let line = format!(
                "- [{} | {}] {}: {}",
                item.kind.as_str(),
                item.key,
                item.title,
                item.cue
            );
            let est = estimate_tokens(&line) + 2;
            if used + est > budget && item.directive_level != DirectiveLevel::MandatoryBlock {
                truncated_ids.push(item.claim_id.clone());
                continue;
            }
            used += est;
            delivered.insert(item.claim_id.clone(), item.rev);
            delivered_ids.push(item.claim_id.clone());
            lines.push(line);
        }
        while self.sessions.len() > MAX_TRACKED_SESSIONS
            && let Some(k) = self.sessions.keys().find(|k| *k != session_id).cloned()
        {
            self.sessions.remove(&k);
            self.pending_diagnostics.remove(&k);
        }
        let hdr = if stale_cache {
            "[Shiyi memory (offline cache)]"
        } else {
            "[Shiyi memory]"
        };
        PackedDelivery {
            prompt_block: (!lines.is_empty()).then(|| format!("{hdr}\n{}", lines.join("\n"))),
            delivered_ids,
            truncated_ids,
            actions: plan.actions.clone(),
            stale_cache,
            server_version: None,
        }
    }

    pub fn cached_boot_plan(&self) -> ContextPlan {
        let mut required: Vec<_> = self
            .cached_items
            .values()
            .filter(|i| i.is_boot)
            .cloned()
            .collect();
        required.sort_by(|a, b| a.claim_id.cmp(&b.claim_id));
        ContextPlan {
            change_seq: self.last_change_seq,
            required,
            ..Default::default()
        }
    }

    pub fn tool_rules_fresh(&self, ns: &str, ttl_ms: u64) -> bool {
        self.tool_rules_seq
            .is_some_and(|s| s >= self.last_change_seq)
            && self.tool_rules_ns == ns
            && self.tool_rules_synced_ms > 0
            && now_ms().saturating_sub(self.tool_rules_synced_ms) < ttl_ms
    }

    pub fn may_match_tool_call(&self, ctx: &ResolveContext, ev: &ResolveEvent) -> bool {
        let hay = ev.text.as_deref().unwrap_or("").to_ascii_lowercase();
        let ci = |l: &[String], v: Option<&str>| {
            l.is_empty() || v.is_some_and(|x| l.iter().any(|a| a.eq_ignore_ascii_case(x)))
        };
        self.tool_rules.iter().any(|r| {
            let (s, c) = (&r.scope, &r.conditions);
            (s.project.is_none() || s.project == ctx.scope.project)
                && (s.workspace.is_none() || s.workspace == ctx.scope.workspace)
                && (s.agent.is_none() || s.agent == ctx.scope.agent)
                && ci(&c.tools, ev.tool_name.as_deref())
                && ci(&c.command_families, ev.command_family.as_deref())
                && (c.keywords.is_empty()
                    || c.keywords
                        .iter()
                        .any(|k| !k.is_empty() && hay.contains(&k.to_ascii_lowercase())))
        })
    }
}
