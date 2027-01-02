use std::{collections::BTreeMap, fs, path::Path, time::UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use shiyi_proto::{
    Claim, ContextAction, ContextPlan, DEFAULT_TOTAL_TOKEN_BUDGET, DirectiveLevel, EventKind,
    PlannedItem, ResolveContext, ResolveEvent, estimate_tokens,
};
use uuid::Uuid;

const MAX_TRACKED_SESSIONS: usize = 64;

pub fn now_ms() -> u64 {
    UNIX_EPOCH.elapsed().unwrap_or_default().as_millis() as u64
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
        crate::read_json(path).unwrap_or_default()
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
        let mut dynamic = ctx.total_token_budget.unwrap_or(DEFAULT_TOTAL_TOKEN_BUDGET);
        let mut boot = ctx.l0_token_budget.unwrap_or(usize::MAX);
        for inv in &plan.invalidations {
            let cached = self.cached_items.get(&inv.claim_id);
            if cached.is_some_and(|item| item.rev < inv.rev) {
                self.cached_items.remove(&inv.claim_id);
            }
            for d in self.sessions.values_mut() {
                if d.get(&inv.claim_id).is_some_and(|&r| r < inv.rev) {
                    d.remove(&inv.claim_id);
                }
            }
        }
        if !stale_cache {
            let rules = plan.tool_rules.clone();
            self.update_tool_rules(&ctx.scope.namespace, plan.change_seq, rules);
        }
        let delivered = self.sessions.entry(session_id.into()).or_default();
        if event_kind == EventKind::Boot {
            delivered.clear();
        }
        let (mut lines, mut delivered_ids, mut truncated_ids) = (vec![], vec![], vec![]);
        for item in plan.required.iter().chain(&plan.suggestions) {
            if item.is_boot && !stale_cache {
                self.cached_items
                    .insert(item.claim_id.clone(), item.clone());
            }
            let mandatory = item.directive_level == DirectiveLevel::MandatoryBlock;
            let re_remind = event_kind == EventKind::ToolCall
                || (event_kind == EventKind::ToolResult && item.is_diagnostic)
                || mandatory;
            if delivered.get(&item.claim_id) == Some(&item.rev) && !re_remind {
                continue;
            }
            let kind = item.kind.as_str();
            let line = format!("- [{kind} | {}] {}: {}", item.key, item.title, item.cue);
            let (remaining, est) = if item.is_boot {
                (&mut boot, item.estimated_tokens)
            } else {
                (&mut dynamic, estimate_tokens(&line) + 2)
            };
            if est > *remaining && !mandatory {
                truncated_ids.push(item.claim_id.clone());
                continue;
            }
            *remaining = remaining.saturating_sub(est);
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
        let boot = self.cached_items.values().filter(|item| item.is_boot);
        ContextPlan {
            change_seq: self.last_change_seq,
            required: boot.cloned().collect(),
            ..Default::default()
        }
    }

    pub fn may_match_tool_call(&self, ctx: &ResolveContext, event: &ResolveEvent) -> bool {
        let text = event.text.as_deref().unwrap_or("").to_ascii_lowercase();
        let matches = |list: &[String], value: Option<&str>| {
            list.is_empty() || value.is_some_and(|v| list.iter().any(|s| s.eq_ignore_ascii_case(v)))
        };
        self.tool_rules.iter().any(|rule| {
            let c = &rule.conditions;
            rule.scope.matches(&ctx.scope)
                && matches(&c.tools, event.tool_name.as_deref())
                && matches(&c.command_families, event.command_family.as_deref())
                && (c.keywords.is_empty()
                    || c.keywords
                        .iter()
                        .any(|k| !k.is_empty() && text.contains(&k.to_ascii_lowercase())))
        })
    }

    pub fn tool_rules_fresh(&self, ns: &str, ttl_ms: u64) -> bool {
        self.tool_rules_seq >= Some(self.last_change_seq)
            && self.tool_rules_ns == ns
            && self.tool_rules_synced_ms > 0
            && now_ms().saturating_sub(self.tool_rules_synced_ms) < ttl_ms
    }
}
