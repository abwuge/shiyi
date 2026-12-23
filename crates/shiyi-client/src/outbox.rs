use std::{collections::VecDeque, path::Path};

use serde::{Deserialize, Serialize};
use shiyi_core::{BatchProposalRequest, ProposalOp, SourceKind};

use crate::ledger::{load_json_or_default, save_json_atomic};

const MAX_OUTBOX_ITEMS: usize = 128;

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct OfflineOutbox {
    items: VecDeque<BatchProposalRequest>,
}

impl OfflineOutbox {
    pub fn load(path: &Path) -> Self {
        load_json_or_default(path)
    }

    pub fn save(&self, path: &Path) {
        save_json_atomic(path, self);
    }

    pub fn is_offline_safe(req: &BatchProposalRequest) -> bool {
        !req.proposals.is_empty()
            && req.proposals.iter().all(|p| matches!(&p.op, ProposalOp::Create { draft } if draft.source_kind == SourceKind::AutonomousExtract && draft.logical_key.is_none()))
    }

    pub fn enqueue(&mut self, req: BatchProposalRequest) -> bool {
        if !Self::is_offline_safe(&req) {
            return false;
        }
        if self.items.len() >= MAX_OUTBOX_ITEMS {
            self.items.pop_front();
        }
        self.items.push_back(req);
        true
    }

    pub fn pop_front(&mut self) -> Option<BatchProposalRequest> {
        self.items.pop_front()
    }
    pub fn push_front(&mut self, req: BatchProposalRequest) {
        self.items.push_front(req);
    }
}
