use std::{collections::BTreeMap, fs, path::Path};

use serde::{Deserialize, Serialize};
use shiyi_proto::{
    ContextAction, ContextPlan, DirectiveLevel, EventKind, InvalidationEntry, PlannedItem,
    estimate_tokens,
};
use uuid::Uuid;

const MAX_TRACKED_SESSIONS: usize = 64;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PackedDelivery {
    pub prompt_block: Option<String>,
    pub delivered_ids: Vec<String>,
    pub truncated_ids: Vec<String>,
    pub actions: Vec<ContextAction>,
    pub stale_cache: bool,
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
        let tmp = path.with_extension(format!("{}.{}.tmp", std::process::id(), Uuid::now_v7()));
        if let Ok(bytes) = serde_json::to_vec(self)
            && fs::write(&tmp, bytes).is_ok()
            && fs::rename(&tmp, path).is_err()
        {
            let _ = fs::remove_file(&tmp);
        }
    }

    pub fn apply_invalidations(&mut self, change_seq: u64, entries: &[InvalidationEntry]) {
        for inv in entries {
            if matches!(
                inv.kind.as_str(),
                "archived" | "revoked" | "purged" | "superseded"
            ) {
                self.cached_items.remove(&inv.claim_id);
            }
            for delivered in self.sessions.values_mut() {
                if delivered.get(&inv.claim_id).is_some_and(|&r| r < inv.rev) {
                    delivered.remove(&inv.claim_id);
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
        self.apply_invalidations(plan.change_seq, &plan.invalidations);
        let delivered_map = self.sessions.entry(session_id.into()).or_default();
        let (mut lines, mut delivered_ids, mut truncated_ids, mut used) =
            (Vec::new(), Vec::new(), Vec::new(), 0usize);

        for item in plan.required.iter().chain(&plan.suggestions) {
            self.cached_items
                .insert(item.claim_id.clone(), item.clone());
            let re_remind = event_kind == EventKind::ToolCall
                || (event_kind == EventKind::ToolResult && item.is_diagnostic)
                || item.directive_level == DirectiveLevel::MandatoryBlock;
            if delivered_map.get(&item.claim_id) == Some(&item.rev) && !re_remind {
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
            if used + est > token_budget && item.directive_level != DirectiveLevel::MandatoryBlock {
                truncated_ids.push(item.claim_id.clone());
                continue;
            }
            used += est;
            delivered_map.insert(item.claim_id.clone(), item.rev);
            delivered_ids.push(item.claim_id.clone());
            lines.push(line);
        }
        while self.sessions.len() > MAX_TRACKED_SESSIONS {
            let Some(k) = self
                .sessions
                .keys()
                .find(|k| k.as_str() != session_id)
                .cloned()
            else {
                break;
            };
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
            required,
            suggestions: Vec::new(),
            invalidations: Vec::new(),
            actions: Vec::new(),
        }
    }
}
