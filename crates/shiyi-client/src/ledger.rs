use std::{
    collections::{BTreeMap, VecDeque},
    fs,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use shiyi_core::{
    ContextAction, ContextPlan, DirectiveLevel, EventKind, InvalidationEntry, PlannedItem,
    estimate_tokens, text::now_ms,
};

const MAX_DELIVERY_LOG: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryStatus {
    Selected,
    Delivered,
    TruncatedBudget,
    Deduplicated,
    TimedOut,
    Blocked,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeliveryRecord {
    pub event_id: String,
    pub session_id: String,
    pub compaction_epoch: u32,
    pub claim_id: String,
    pub uri: String,
    pub rev: u64,
    pub status: DeliveryStatus,
    pub reason: String,
    pub timestamp_ms: i64,
}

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
    pub sessions: BTreeMap<String, (u32, BTreeMap<String, u64>)>,
    pub cached_items: BTreeMap<String, PlannedItem>,
    pub delivery_log: VecDeque<DeliveryRecord>,
    pub pending_diagnostics: BTreeMap<String, Vec<String>>,
}

pub(crate) fn load_json_or_default<T: for<'de> Deserialize<'de> + Default>(path: &Path) -> T {
    fs::read(path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

pub(crate) fn save_json_atomic<T: Serialize>(path: &Path, val: &T) {
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let tmp = PathBuf::from(format!("{}.tmp", path.display()));
    if let Ok(bytes) = serde_json::to_vec(val)
        && fs::write(&tmp, bytes).is_ok()
    {
        let _ = fs::rename(&tmp, path);
    }
}

impl ClientLedgerState {
    pub fn load(path: &Path) -> Self {
        load_json_or_default(path)
    }

    pub fn save(&self, path: &Path) {
        save_json_atomic(path, self);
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
                for (_, delivered) in self.sessions.values_mut() {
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
        compaction_epoch: u32,
        event_kind: EventKind,
        plan: &ContextPlan,
        token_budget: usize,
        stale_cache: bool,
    ) -> PackedDelivery {
        self.apply_invalidations(plan.change_seq, plan.full_resync, &plan.invalidations);
        let entry = self
            .sessions
            .entry(session_id.to_string())
            .or_insert_with(|| (compaction_epoch, BTreeMap::new()));
        if entry.0 != compaction_epoch {
            entry.0 = compaction_epoch;
            entry.1.clear();
        }
        let delivered_map = &mut entry.1;
        let ts = now_ms();
        let make_rec =
            |item: &PlannedItem, status: DeliveryStatus, reason: String| DeliveryRecord {
                event_id: plan.event_id.clone(),
                session_id: session_id.to_string(),
                compaction_epoch,
                claim_id: item.claim_id.clone(),
                uri: item.uri.clone(),
                rev: item.rev,
                status,
                reason,
                timestamp_ms: ts,
            };

        let mut lines = Vec::new();
        let mut delivered_ids = Vec::new();
        let mut truncated_ids = Vec::new();
        let mut tokens_used = 0usize;
        let mut log_batch = Vec::new();

        for item in plan.required.iter().chain(plan.suggestions.iter()) {
            self.cached_items
                .insert(item.claim_id.clone(), item.clone());
            let allow_re_remind = matches!(event_kind, EventKind::ToolCall | EventKind::PreCompact)
                || (event_kind == EventKind::ToolResult && item.is_diagnostic)
                || item.directive_level == DirectiveLevel::MandatoryBlock;
            if delivered_map.get(&item.claim_id) == Some(&item.rev) && !allow_re_remind {
                log_batch.push(make_rec(
                    item,
                    DeliveryStatus::Deduplicated,
                    "already delivered in epoch".into(),
                ));
                continue;
            }
            let line = format!(
                "- [{} | {}] {}: {}",
                item.kind.as_str(),
                item.uri,
                item.title,
                item.cue
            );
            let est = estimate_tokens(&line) + 2;
            if tokens_used + est > token_budget
                && item.directive_level != DirectiveLevel::MandatoryBlock
            {
                truncated_ids.push(item.claim_id.clone());
                log_batch.push(make_rec(
                    item,
                    DeliveryStatus::TruncatedBudget,
                    format!("exceeded budget ({token_budget})"),
                ));
                continue;
            }
            tokens_used += est;
            delivered_map.insert(item.claim_id.clone(), item.rev);
            delivered_ids.push(item.claim_id.clone());
            lines.push(line);
            log_batch.push(make_rec(
                item,
                DeliveryStatus::Delivered,
                item.reasons.join(", "),
            ));
        }

        for rec in log_batch {
            if self.delivery_log.len() >= MAX_DELIVERY_LOG {
                self.delivery_log.pop_front();
            }
            self.delivery_log.push_back(rec);
        }

        let prompt_block = (!lines.is_empty()).then(|| {
            let hdr = if stale_cache {
                "[Shiyi memory (offline cache)]"
            } else {
                "[Shiyi memory]"
            };
            format!("{hdr}\n{}", lines.join("\n"))
        });

        PackedDelivery {
            event_id: plan.event_id.clone(),
            prompt_block,
            delivered_ids,
            truncated_ids,
            actions: plan.actions.clone(),
            stale_cache,
            timed_out: false,
            tokens_used,
        }
    }

    pub fn recent_deliveries(&self, claim_id: &str, event_id: Option<&str>) -> Vec<DeliveryRecord> {
        self.delivery_log
            .iter()
            .rev()
            .filter(|r| r.claim_id == claim_id && event_id.is_none_or(|eid| r.event_id == eid))
            .take(5)
            .cloned()
            .collect()
    }

    pub fn cached_boot_plan(&self, event_id: String) -> ContextPlan {
        let mut required: Vec<PlannedItem> = self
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
