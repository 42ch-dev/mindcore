//! In-process frame assembly contracts.

use std::collections::BTreeMap;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use spoke_operations::SpokeResult;
use spoke_schemas::Principal;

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

/// Narrow hard-rule reader over the admitted suppression decision.
#[async_trait]
pub trait RuleReader: Send + Sync {
    async fn read_rules(
        &self,
        documents: &dyn DocumentStore,
        collection: &str,
        suppression: &dyn RuleSuppression,
        freshness: &dyn RuleVersionFence,
    ) -> SpokeResult<Vec<FrameRule>>;
}

/// The admitted section decisions used by both the channel and the rule reader.
#[derive(Default)]
pub struct FrameAdmission {
    pub sections: BTreeMap<(String, String, String), Suppression>,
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

/// Explicit, host-supplied frame dependencies; no provider or clock is held here.
pub struct FrameDeps<'a> {
    pub retrieval: &'a dyn RetrievalChannel,
    pub rule_reader: &'a dyn RuleReader,
    pub admission: &'a FrameAdmission,
    pub freshness: &'a dyn RuleVersionFence,
    pub documents: &'a dyn DocumentStore,
}

/// Assemble the admitted skeleton over the narrow reader and retrieval channel.
pub async fn assemble(
    deps: &FrameDeps<'_>,
    _principal: &Principal,
    request: &FrameRequest<'_>,
    now: DateTime<Utc>,
    retrieval_mod: Option<&dyn RetrievalMod>,
) -> Result<MindFrame, SpiError> {
    if retrieval_mod.is_some() {
        return Err(SpiError::InvalidInput(
            "frame Mod evaluation is unavailable".into(),
        ));
    }
    let rules = match deps
        .rule_reader
        .read_rules(
            deps.documents,
            request.collection,
            deps.admission,
            deps.freshness,
        )
        .await
    {
        SpokeResult::Ok(rules) => rules,
        SpokeResult::Reject(error) => return Err(SpiError::Settlement(error)),
    };
    let mut input = request.retrieval.clone();
    input.visible = deps
        .admission
        .sections
        .iter()
        .filter(|((collection, _, _), decision)| {
            collection == request.collection && **decision == Suppression::Applicable
        })
        .map(|((_, entry, section), _)| (entry.clone(), section.clone()))
        .collect();
    let result = match deps.retrieval.search(request.collection, &input).await {
        SpokeResult::Ok(result) => result,
        SpokeResult::Reject(error) => return Err(SpiError::Settlement(error)),
    };
    Ok(MindFrame {
        m0: request.mind_id.to_owned(),
        m1: rules,
        m2: result
            .candidates
            .into_iter()
            .map(|candidate| FrameItem {
                collection: candidate.collection,
                entry_id: candidate.entry_id,
                section_id: candidate.section_id,
            })
            .collect(),
        m_delta: request.scene_ctx.to_owned(),
        mod_hints: Vec::new(),
        completeness_flags: CompletenessFlags::default(),
        watermark: Watermark {
            now,
            ..request.watermark.clone()
        },
        host_ext_keys: request.host_ext.keys().cloned().collect(),
    })
}
