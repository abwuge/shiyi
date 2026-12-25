use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use shiyi_core::{
    ContextAction, ContextPlan, DirectiveLevel, EventKind, InvalidationEntry, PlannedItem,
    estimate_tokens,
};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PackedDelivery {
    pub event_id: String,
    pub prompt_block: Option<String>,
    pub delivered_ids: Vec<String>,
    pub truncated_ids: Vec<String>,
    pub actions: Vec<ContextAction>,
    pub stale_cache: bool,
    pub timed_out: bool,
    pub tokens_used: usize,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ClientLedgerState {
    pub last_change_seq: u64,
    pub sessions: BTreeMap<String, BTreeMap<String, u64>>,
    pub cached_items: BTreeMap<String, PlannedItem>,
    pub pending_diagnostics: BTreeMap<String, Vec<String>>,
}

impl ClientLedgerState {
    pub fn load(path: &Path) -> Self {
        fs::read(path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) {
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let tmp = PathBuf::from(format!("{}.tmp", path.display()));
        if let Ok(bytes) = serde_json::to_vec(self)
            && fs::write(&tmp, bytes).is_ok()
        {
            let _ = fs::rename(&tmp, path);
        }
    }

    pub fn apply_invalidations(
        &mut self,
        change_seq: u64,
        full_resync: bool,
        entries: &[InvalidationEntry],
    ) {
        if full_resync {
            self.cached_items.clear();
            self.sessions.clear();
        } else {
            for inv in entries {
                if matches!(
                    inv.kind.as_str(),
                    "archive" | "revoke" | "purge" | "supersede"
                ) {
                    self.cached_items.remove(&inv.claim_id);
                }
                for delivered in self.sessions.values_mut() {
                    if delivered.get(&inv.claim_id).is_some_and(|&r| r < inv.rev) {
                        delivered.remove(&inv.claim_id);
                    }
                }
            }
        }
        self.last_change_seq = self.last_change_seq.max(change_seq);
    }

    pub fn pack_plan(
        &mut self,
        session_id: &str,
        event_kind: EventKind,
        plan: &ContextPlan,
        token_budget: usize,
        stale_cache: bool,
    ) -> PackedDelivery {
        self.apply_invalidations(plan.change_seq, plan.full_resync, &plan.invalidations);
        let delivered_map = self.sessions.entry(session_id.to_string()).or_default();
        let (mut lines, mut delivered_ids, mut truncated_ids, mut tokens_used) =
            (Vec::new(), Vec::new(), Vec::new(), 0usize);

        for item in plan.required.iter().chain(plan.suggestions.iter()) {
            self.cached_items
                .insert(item.claim_id.clone(), item.clone());
            let allow_re_remind = event_kind == EventKind::ToolCall
                || (event_kind == EventKind::ToolResult && item.is_diagnostic)
                || item.directive_level == DirectiveLevel::MandatoryBlock;
            if delivered_map.get(&item.claim_id) == Some(&item.rev) && !allow_re_remind {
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
            if tokens_used + est > token_budget
                && item.directive_level != DirectiveLevel::MandatoryBlock
            {
                truncated_ids.push(item.claim_id.clone());
                continue;
            }
            tokens_used += est;
            delivered_map.insert(item.claim_id.clone(), item.rev);
            delivered_ids.push(item.claim_id.clone());
            lines.push(line);
        }

        let hdr = if stale_cache {
            "[Shiyi memory (offline cache)]"
        } else {
            "[Shiyi memory]"
        };
        PackedDelivery {
            event_id: plan.event_id.clone(),
            prompt_block: (!lines.is_empty()).then(|| format!("{hdr}\n{}", lines.join("\n"))),
            delivered_ids,
            truncated_ids,
            actions: plan.actions.clone(),
            stale_cache,
            timed_out: false,
            tokens_used,
        }
    }

    pub fn cached_boot_plan(&self, event_id: String) -> ContextPlan {
        let mut required: Vec<_> = self
            .cached_items
            .values()
            .filter(|i| i.is_boot)
            .cloned()
            .collect();
        required.sort_by(|a, b| a.claim_id.cmp(&b.claim_id));
        ContextPlan {
            event_id,
            change_seq: self.last_change_seq,
            full_resync: false,
            required,
            suggestions: Vec::new(),
            invalidations: Vec::new(),
            actions: Vec::new(),
        }
    }
}
