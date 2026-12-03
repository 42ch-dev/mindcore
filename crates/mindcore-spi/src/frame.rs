//! In-process frame assembly contracts.

use std::collections::BTreeMap;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use spoke_operations::{SpokeReject, SpokeRejectCode, SpokeResult};
use spoke_schemas::{MemoryRecallRequest, Principal};

use crate::frame_binding::{FrameItem, FrameRule, HostExt};
use crate::{
    DocumentStore, RetrievalChannel, RetrievalInput, RuleSuppression, RuleVersionFence, SpiError,
    Suppression,
};

/// The version vector associated with a frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Watermark {
    pub memory_snapshot: Vec<(String, u64)>,
    pub knowledge_rev: u64,
    pub projection: Vec<ProjectionWatermark>,
    pub now: DateTime<Utc>,
}

/// A document projection cursor.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectionWatermark {
    pub collection: String,
    pub entry_id: String,
    pub projected_version: u64,
    pub projected_commit: String,
    pub compiler_version: String,
}

/// The frame's in-process representation.
#[derive(Clone, Debug, PartialEq)]
pub struct MindFrame {
    pub m0: String,
    pub m1: Vec<FrameRule>,
    pub m2: Vec<FrameItem>,
    pub m_delta: String,
    pub mod_hints: Vec<String>,
    pub completeness_flags: CompletenessFlags,
    pub watermark: Watermark,
    pub host_ext_keys: Vec<String>,
}

/// Decisions and omissions reported beside the slots.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompletenessFlags {
    pub rule_overflow: bool,
    pub overflow_halt: bool,
    pub overflowed_rule_ids: Vec<String>,
    pub conflict_pending: bool,
    pub conflict_ids: Vec<String>,
    pub suppressed: Vec<String>,
    pub unanchored: Vec<String>,
    pub truncated: Vec<String>,
}

/// Host inputs to assembly; time is supplied explicitly.
pub struct FrameRequest<'a> {
    pub mind_id: &'a str,
    pub memory: MemoryRecallRequest,
    pub counterparty_id: &'a str,
    pub scene_ctx: &'a str,
    pub collection: &'a str,
    pub retrieval: RetrievalInput,
    pub budget: usize,
    pub host_ext: HostExt,
    pub watermark: Watermark,
}

/// Pure context available to the sole Mod seam.
pub struct RetrievalModContext<'a> {
    pub counterparty_id: &'a str,
    pub scene_ctx: &'a str,
}

/// A pure modifier of the admitted, unsuppressed, non-hard M2 candidate list.
pub trait RetrievalMod: Send + Sync {
    fn modify(&self, context: &RetrievalModContext<'_>, candidates: &[FrameItem])
        -> Vec<FrameItem>;
}

/// Hard rules, independently admitted facts, and section conflicts.
#[derive(Clone, Debug, PartialEq)]
pub struct RuleSet {
    pub rules: Vec<RuleSection>,
    pub facts: Vec<RuleFact>,
    pub conflicts: Vec<RuleConflict>,
}

/// A reserved section hydrated at its pinned projection version.
#[derive(Clone, Debug, PartialEq)]
pub struct RuleSection {
    pub collection: String,
    pub entry_id: String,
    pub section_id: String,
    pub kind: String,
    pub version: u64,
    pub bytes: Vec<u8>,
}

/// An independently admitted live rule fact.
#[derive(Clone, Debug, PartialEq)]
pub struct RuleFact {
    pub collection: String,
    pub entry_id: String,
    pub source_anchor: Option<Value>,
    pub payload: Value,
}

/// A reserved section whose suppression is conflicted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuleConflict {
    pub collection: String,
    pub entry_id: String,
    pub section_id: String,
}

/// Narrow hard-rule reader: Facts are independently admitted before being returned, and conflicts
/// remain in the result. Production admission comes from the authenticated tenant composition.
#[async_trait]
pub trait RuleReader: Send + Sync {
    async fn read_rules(
        &self,
        documents: &dyn DocumentStore,
        collection: &str,
        admission: &FrameAdmission,
        freshness: &dyn RuleVersionFence,
    ) -> SpokeResult<RuleSet>;
}

/// Ordered identities used by authenticated frame admission.
pub type SectionKey = (String, String, String);
/// Ordered identity of an independently admitted fact.
pub type FactKey = (String, String);

/// The section and independently admitted fact decisions for a frame. Production generates these
/// from the authenticated tenant and current grants; absent sections and facts are excluded.
#[derive(Default)]
pub struct FrameAdmission {
    pub sections: BTreeMap<SectionKey, Suppression>,
    pub facts: BTreeMap<FactKey, (i64, [u8; 32])>,
}

impl FrameAdmission {
    pub fn fact_admitted(&self, collection: &str, entry_id: &str) -> bool {
        self.facts
            .iter()
            .any(|((c, e), _)| c == collection && e == entry_id)
    }

    pub fn fact_matches(
        &self,
        collection: &str,
        entry_id: &str,
        revision: i64,
        digest: &[u8; 32],
    ) -> bool {
        self.facts.iter().any(|((c, e), (r, p))| {
            c == collection && e == entry_id && *r == revision && p == digest
        })
    }
}

#[async_trait]
impl RuleSuppression for FrameAdmission {
    async fn decide(
        &self,
        collection: &str,
        entry_id: &str,
        section_id: &str,
    ) -> SpokeResult<Suppression> {
        SpokeResult::Ok(
            self.sections
                .iter()
                .find(|((c, e, s), _)| c == collection && e == entry_id && s == section_id)
                .map(|(_, decision)| *decision)
                .unwrap_or(Suppression::Suppressed),
        )
    }
}

/// Frame dependencies. Production obtains every handle and the admission decision from one
/// authenticated composition; no provider or clock is held here.
pub struct FrameDeps<'a> {
    pub retrieval: &'a dyn RetrievalChannel,
    pub rule_reader: &'a dyn RuleReader,
    pub admission: &'a FrameAdmission,
    pub freshness: &'a dyn RuleVersionFence,
    pub documents: &'a dyn DocumentStore,
}

/// Refuse until frame content and production document bindings are available.
pub async fn assemble(
    _deps: &FrameDeps<'_>,
    _principal: &Principal,
    _request: &FrameRequest<'_>,
    _now: DateTime<Utc>,
    _retrieval_mod: Option<&dyn RetrievalMod>,
) -> Result<MindFrame, SpiError> {
    Err(SpiError::Settlement(SpokeReject {
        code: SpokeRejectCode::CapabilityPortMissing,
        message: "frame content requires the memory DTO and production document, rule admission and freshness bindings".to_owned(),
        details: None,
    }))
}
