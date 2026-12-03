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
    pub memory_vectors: Vec<(String, Option<String>)>,
    pub grant_snapshot: String,
    pub knowledge_rev: u64,
    pub projection: Vec<ProjectionWatermark>,
    pub document_heads: Vec<(String, String)>,
    pub now: DateTime<Utc>,
    pub authorization_time: DateTime<Utc>,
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

/// Token accounting under the request's explicit tokenizer and reserve.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenMeter {
    pub total: usize,
    pub min_reserve: usize,
    pub m0: usize,
    pub m1: usize,
    pub m2: usize,
    pub m_delta: usize,
    pub m2_remain: usize,
}

/// Decisions and omissions reported beside the slots.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompletenessFlags {
    pub rule_overflow: bool,
    pub overflow_halt: bool,
    pub overflowed_rule_ids: Vec<String>,
    pub overflow_needed_tokens: usize,
    pub overflow_budget: usize,
    pub conflict_pending: bool,
    pub conflict_ids: Vec<String>,
    pub suppressed: Vec<String>,
    pub unanchored: Vec<String>,
    pub truncated: Vec<String>,
    pub token_meter: TokenMeter,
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
    pub min_reserve: usize,
    pub tokenizer: fn(&str) -> usize,
    pub host_ext: HostExt,
    pub watermark: Option<Watermark>,
}

/// Pure context available to the sole Mod seam.
pub struct RetrievalModContext<'a> {
    pub counterparty_id: &'a str,
    pub scene_ctx: &'a str,
}

/// A pure modifier of the admitted, unsuppressed, non-hard M2 candidate list.
pub trait RetrievalMod: Send + Sync {
    fn id(&self) -> &str;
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

/// An authenticated session's per-request content decisions.
#[derive(PartialEq, Eq)]
pub struct FrameContent {
    pub collection: String,
    pub grant_snapshot: String,
    pub knowledge_rev: u64,
    pub projection: Vec<ProjectionWatermark>,
    pub suppressed: Vec<String>,
    pub conflicts: Vec<String>,
    pub unanchored: Vec<String>,
}

/// Read operations bound to one admission decision.
#[async_trait]
pub trait FrameSnapshot: Send + Sync {
    fn content(&self) -> &FrameContent;
    /// The trusted host clock instant used for this admission.
    fn authorization_time(&self) -> DateTime<Utc>;
    async fn read_rules(&self) -> Result<RuleSet, SpiError>;
    async fn document_heads(&self) -> Result<Vec<(String, String)>, SpiError>;
    async fn search(&self, input: &RetrievalInput) -> Result<crate::RetrievalResponse, SpiError>;
    async fn recall(
        &self,
        request: &MemoryRecallRequest,
        query: Option<&crate::VectorQuery>,
    ) -> Result<crate::PageVectors, SpiError>;
}

/// Trusted host verification of a Fact anchor against its source bytes.
pub trait FactAnchorVerifier: Send + Sync {
    fn verify(&self, fact: &RuleFact) -> Result<bool, SpiError>;
}

/// Trusted host verification of a Memory anchor against its source.
pub trait MemoryAnchorVerifier: Send + Sync {
    fn verify(
        &self,
        source_id: &str,
        quote_span: &Value,
        body: &str,
        revision: u64,
    ) -> Result<bool, SpiError>;
}

/// Trusted host clock for grant expiry, independent of caller-supplied frame time.
/// The host must keep this clock outside the frame caller's control.
pub trait FrameClock: Send + Sync {
    fn now(&self) -> DateTime<Utc>;
}

/// Default host wall clock.
pub struct SystemFrameClock;

impl FrameClock for SystemFrameClock {
    fn now(&self) -> DateTime<Utc> {
        Utc::now()
    }
}

/// The storage-independent capabilities bound to one authenticated principal.
///
/// A session holder cannot obtain a document store or its write operations:
///
/// ```compile_fail
/// use mindcore_spi::frame::FrameSession;
/// fn access(session: &dyn FrameSession) { session.documents(); }
/// ```
/// ```compile_fail
/// use mindcore_spi::frame::FrameSession;
/// fn access(session: &dyn FrameSession) { session.begin_attempt(); }
/// ```
/// ```compile_fail
/// use mindcore_spi::frame::FrameSession;
/// fn access(session: &dyn FrameSession) { session.stage(todo!()); }
/// ```
/// ```compile_fail
/// use mindcore_spi::frame::FrameSession;
/// fn access(session: &dyn FrameSession) { session.publish(todo!(), todo!()); }
/// ```
/// ```compile_fail
/// use mindcore_spi::frame::FrameSession;
/// fn access(session: &dyn FrameSession) { session.rule_reader(); }
/// ```
/// ```compile_fail
/// use mindcore_spi::frame::FrameSession;
/// fn access(session: &dyn FrameSession) { session.retrieval(); }
/// ```
/// ```compile_fail
/// use mindcore_spi::frame::FrameSession;
/// fn access(session: &dyn FrameSession) { session.freshness(); }
/// ```
#[async_trait]
pub trait FrameSession: Send + Sync {
    fn principal(&self) -> &Principal;
    fn fact_anchor_verifier(&self) -> Option<&dyn FactAnchorVerifier> {
        None
    }
    fn memory_anchor_verifier(&self) -> Option<&dyn MemoryAnchorVerifier> {
        None
    }
    /// Admit at a fresh trusted-host clock instant; caller assembly time cannot authorize.
    /// Release revalidation must repeat admission with a fresh instant.
    async fn admit(&self, mind_id: &str) -> Result<Box<dyn FrameSnapshot + '_>, SpiError>;
}

fn valid_fact_anchor(anchor: Option<&Value>) -> bool {
    let Some(anchor) = anchor else {
        return false;
    };
    let Some(span) = anchor.pointer("/extensions/mindcore/quote_span") else {
        return false;
    };
    let start = span.get("byte_start").and_then(Value::as_u64);
    let end = span.get("byte_end").and_then(Value::as_u64);
    anchor
        .get("schema_version")
        .and_then(Value::as_u64)
        .is_some_and(|version| version > 0)
        && anchor
            .get("source_id")
            .and_then(Value::as_str)
            .is_some_and(|id| !id.trim().is_empty())
        && span
            .get("version")
            .and_then(Value::as_u64)
            .is_some_and(|version| version > 0)
        && span
            .get("section_id")
            .is_some_and(|section| section.is_null() || section.is_string())
        && start.zip(end).is_some_and(|(start, end)| start < end)
        && span
            .get("span_digest")
            .and_then(Value::as_str)
            .is_some_and(|digest| {
                digest.len() == 32
                    && digest
                        .bytes()
                        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
            })
}

fn vector_snapshot(records: &[crate::PageVector]) -> Vec<(String, Option<String>)> {
    let mut vectors: Vec<_> = records
        .iter()
        .map(|row| {
            (
                crate::workflows::record_id(&row.record).to_owned(),
                row.vector.as_ref().map(|vector| {
                    let mut hasher = blake3::Hasher::new();
                    for value in vector {
                        hasher.update(&value.to_bits().to_le_bytes());
                    }
                    hasher.finalize().to_hex().to_string()
                }),
            )
        })
        .collect();
    vectors.sort_by(|left, right| left.0.cmp(&right.0));
    vectors
}

async fn revalidate(
    session: &dyn FrameSession,
    request: &FrameRequest<'_>,
    content: &FrameContent,
    rules: &RuleSet,
    watermark: &Watermark,
) -> Result<(), SpiError> {
    let current = session.admit(request.mind_id).await?;
    if current.content() != content || current.read_rules().await? != *rules {
        return Err(moved_frame());
    }
    let records = current
        .recall(&request.memory, request.retrieval.query.as_ref())
        .await?;
    let mut snapshot: Vec<_> = records
        .iter()
        .map(|row| {
            (
                crate::workflows::record_id(&row.record).to_owned(),
                crate::workflows::record_revision(&row.record),
            )
        })
        .collect();
    snapshot.sort();
    if snapshot != watermark.memory_snapshot
        || vector_snapshot(&records) != watermark.memory_vectors
    {
        return Err(moved_frame());
    }
    if current.document_heads().await? != watermark.document_heads {
        return Err(moved_frame());
    }
    Ok(())
}

fn moved_frame() -> SpiError {
    SpiError::Settlement(SpokeReject {
        code: SpokeRejectCode::RevisionConflict,
        message: "frame snapshot moved; retry assembly".into(),
        details: None,
    })
}

/// Assemble using only capabilities obtained from the authenticated session.
pub(crate) async fn assemble_session(
    session: &dyn FrameSession,
    request: &FrameRequest<'_>,
    now: DateTime<Utc>,
    retrieval_mod: Option<&dyn RetrievalMod>,
) -> Result<MindFrame, SpiError> {
    for key in request.host_ext.keys() {
        if key != "correlation_id" && key != "timestamp" {
            return Err(SpiError::InvalidInput(format!(
                "HOST_EXT_DECISION_BEARING: unsupported host_ext key: {key}"
            )));
        }
    }
    let admitted = session.admit(request.mind_id).await?;
    let authorization_time = admitted.authorization_time();
    let document_heads = admitted.document_heads().await?;
    let content = admitted.content();
    if request.collection != content.collection {
        return Err(SpiError::InvalidInput(
            "frame collection does not match the admitted Mind".into(),
        ));
    }
    let rules = admitted.read_rules().await?;
    let original_rules = rules.clone();
    let mut conflict_ids = content.conflicts.clone();
    conflict_ids.extend(rules.conflicts.iter().map(|conflict| {
        serde_json::json!([conflict.collection, conflict.entry_id, conflict.section_id]).to_string()
    }));
    conflict_ids.sort();
    conflict_ids.dedup();
    let mut m1 = Vec::new();
    for rule in rules.rules {
        let body = String::from_utf8(rule.bytes)
            .map_err(|_| SpiError::InvalidInput("rule content is not UTF-8".into()))?;
        m1.push(FrameRule {
            collection: rule.collection,
            entry_id: rule.entry_id,
            section_id: Some(rule.section_id),
            kind: rule.kind,
            body: Value::String(body),
        });
    }
    let mut unanchored = content.unanchored.clone();
    for fact in rules.facts {
        if !valid_fact_anchor(fact.source_anchor.as_ref()) {
            return Err(SpiError::InvalidInput(format!(
                "UNANCHORED_HARD_RULE: invalid source anchor for {}",
                fact.entry_id
            )));
        }
        let verifier = session.fact_anchor_verifier().ok_or_else(|| {
            SpiError::Settlement(SpokeReject {
                code: SpokeRejectCode::CapabilityPortMissing,
                message: "UNANCHORED_HARD_RULE: source verifier unavailable".into(),
                details: None,
            })
        })?;
        if !verifier.verify(&fact)? {
            return Err(SpiError::InvalidInput(format!(
                "UNANCHORED_HARD_RULE: source verification failed for {}",
                fact.entry_id
            )));
        }
        m1.push(FrameRule {
            collection: fact.collection,
            entry_id: fact.entry_id,
            section_id: None,
            kind: "rule".into(),
            body: fact.payload,
        });
    }
    let input = &request.retrieval;
    let records = admitted
        .recall(&request.memory, input.query.as_ref())
        .await?;
    let mut snapshot: Vec<_> = records
        .iter()
        .map(|row| {
            (
                crate::workflows::record_id(&row.record).to_owned(),
                crate::workflows::record_revision(&row.record),
            )
        })
        .collect();
    snapshot.sort();
    let watermark = Watermark {
        memory_snapshot: snapshot,
        memory_vectors: vector_snapshot(&records),
        grant_snapshot: content.grant_snapshot.clone(),
        knowledge_rev: content.knowledge_rev,
        projection: content.projection.clone(),
        document_heads,
        now,
        authorization_time: request
            .watermark
            .as_ref()
            .map_or(authorization_time, |expected| expected.authorization_time),
    };
    if request
        .watermark
        .as_ref()
        .is_some_and(|expected| expected != &watermark)
    {
        return Err(moved_frame());
    }
    for row in &records {
        if let spoke_schemas::RetainedRecord::LiveRecord(record) = &row.record {
            if record.provenance.anchors.is_empty() {
                unanchored.push(record.record_id.as_str().to_owned());
            }
        }
    }
    unanchored.sort();
    unanchored.dedup();
    let hard_budget = request.budget.saturating_sub(request.min_reserve);
    let mut hard_tokens = 0usize;
    let mut overflowed_rule_ids = Vec::new();
    for rule in &m1 {
        let serialized = serde_json::to_string(rule)
            .map_err(|error| SpiError::InvalidInput(error.to_string()))?;
        hard_tokens = hard_tokens.saturating_add((request.tokenizer)(&serialized));
        if hard_tokens > hard_budget {
            overflowed_rule_ids.push(
                serde_json::json!([rule.collection, rule.entry_id, rule.section_id]).to_string(),
            );
        }
    }
    let mut meter = TokenMeter {
        total: request.budget,
        min_reserve: request.min_reserve,
        m0: (request.tokenizer)(request.mind_id),
        m1: hard_tokens,
        ..TokenMeter::default()
    };
    let overflow = hard_tokens > hard_budget;
    if overflow {
        revalidate(session, request, content, &original_rules, &watermark).await?;
        return Ok(MindFrame {
            m0: request.mind_id.to_owned(),
            m1,
            m2: Vec::new(),
            m_delta: String::new(),
            mod_hints: Vec::new(),
            completeness_flags: CompletenessFlags {
                rule_overflow: true,
                overflow_halt: true,
                overflowed_rule_ids,
                overflow_needed_tokens: hard_tokens,
                overflow_budget: hard_budget,
                conflict_pending: !conflict_ids.is_empty(),
                conflict_ids,
                suppressed: content.suppressed.clone(),
                unanchored,
                token_meter: meter,
                truncated: vec![
                    "unavailable:anchor-validation,revision-tail".into(),
                    "unavailable:source-bytes".into(),
                    "unavailable:memory-anchor-enumeration".into(),
                ],
            },
            watermark,
            host_ext_keys: request.host_ext.keys().cloned().collect(),
        });
    }
    meter.m_delta = (request.tokenizer)(request.scene_ctx);
    if meter
        .m0
        .saturating_add(meter.m1)
        .saturating_add(meter.m_delta)
        > request.budget
    {
        return Err(SpiError::InvalidInput(
            "FRAME_MANDATORY_BUDGET_EXCEEDED: mandatory slots exceed the budget".into(),
        ));
    }
    let verifier = session.memory_anchor_verifier();
    let mut verified_memory = Vec::new();
    for row in records {
        if let spoke_schemas::RetainedRecord::LiveRecord(record) = row.record {
            let mut verified = None;
            if let Some(verifier) = verifier {
                for (index, anchor) in record.provenance.anchors.iter().enumerate() {
                    let span = anchor
                        .extensions
                        .0
                        .iter()
                        .find(|(namespace, _)| namespace.as_str() == "mindcore")
                        .and_then(|(_, member)| member.get("quote_span"))
                        .filter(|span| span.is_object());
                    if let Some(span) = span {
                        if !anchor.source_id.is_empty()
                            && verifier.verify(
                                &anchor.source_id,
                                span,
                                record.content.text.as_str(),
                                record.revision.get(),
                            )?
                        {
                            verified = Some(index);
                            break;
                        }
                    }
                }
            }
            if let Some(index) = verified {
                verified_memory.push((record, row.vector, index));
            } else {
                unanchored.push(record.record_id.as_str().to_owned());
            }
        }
    }
    unanchored.sort();
    unanchored.dedup();
    let knowledge = admitted.search(input).await?.candidates;
    verified_memory
        .sort_by(|left, right| left.0.record_id.as_str().cmp(right.0.record_id.as_str()));
    let (live, vectors): (Vec<_>, Vec<_>) = verified_memory
        .into_iter()
        .map(|(record, vector, index)| ((record, index), vector))
        .unzip();
    let texts: Vec<_> = live
        .iter()
        .map(|(record, _)| record.content.text.as_str())
        .collect();
    let query_vector = input
        .query
        .as_ref()
        .map_or(&[][..], |query| query.vector.as_slice());
    let order = crate::workflows::score(&texts, &input.text, query_vector, &vectors);
    let mut memory = Vec::with_capacity(live.len());
    for index in order {
        let (record, anchor_index) = &live[index];
        let body = serde_json::to_value(&record.content)
            .map_err(|error| SpiError::InvalidInput(error.to_string()))?;
        let anchor = serde_json::to_value(&record.provenance.anchors[*anchor_index])
            .map_err(|error| SpiError::InvalidInput(error.to_string()))?;
        memory.push(FrameItem::Memory {
            record_id: record.record_id.as_str().to_owned(),
            body,
            version: record.revision.get(),
            anchor,
        });
    }
    let mut knowledge = knowledge.into_iter().map(|item| FrameItem::Knowledge {
        collection: item.collection,
        entry_id: item.entry_id,
        section_id: item.section_id,
    });
    let mut memory = memory.into_iter();
    let mut m2 = Vec::new();
    loop {
        let k = knowledge.next();
        let m = memory.next();
        if k.is_none() && m.is_none() {
            break;
        }
        m2.extend(k);
        m2.extend(m);
    }
    let mut mod_hints = Vec::new();
    if let Some(modifier) = retrieval_mod {
        let modified = modifier.modify(
            &RetrievalModContext {
                counterparty_id: request.counterparty_id,
                scene_ctx: request.scene_ctx,
            },
            &m2,
        );
        let mut remaining = m2.as_slice().iter().collect::<Vec<_>>();
        for item in &modified {
            let Some(index) = remaining.iter().position(|candidate| *candidate == item) else {
                return Err(SpiError::InvalidInput(
                    "RETRIEVAL_MOD_OUTSIDE_CANDIDATES: modifier must return a sub-list".into(),
                ));
            };
            remaining.swap_remove(index);
        }
        m2 = modified;
        mod_hints.push(modifier.id().to_owned());
    }
    meter.m2_remain = request
        .budget
        .saturating_sub(request.min_reserve)
        .saturating_sub(hard_tokens)
        .saturating_sub(meter.m0)
        .saturating_sub(meter.m_delta);
    let mut remaining = meter.m2_remain;
    let mut truncated = vec![
        "unavailable:anchor-validation,revision-tail".into(),
        "unavailable:source-bytes".into(),
    ];
    let mut packed = Vec::new();
    for item in m2 {
        let serialized = serde_json::to_string(&item)
            .map_err(|error| SpiError::InvalidInput(error.to_string()))?;
        let size = (request.tokenizer)(&serialized);
        if size > remaining {
            truncated.push(match &item {
                FrameItem::Knowledge {
                    collection,
                    entry_id,
                    section_id,
                } => serde_json::json!([collection, entry_id, section_id]).to_string(),
                FrameItem::Memory { record_id, .. } => record_id.clone(),
            });
        } else {
            remaining -= size;
            meter.m2 += size;
            packed.push(item);
        }
    }
    revalidate(session, request, content, &original_rules, &watermark).await?;
    Ok(MindFrame {
        m0: request.mind_id.to_owned(),
        m1,
        m2: packed,
        m_delta: request.scene_ctx.to_owned(),
        mod_hints,
        completeness_flags: CompletenessFlags {
            conflict_pending: !conflict_ids.is_empty(),
            conflict_ids,
            suppressed: content.suppressed.clone(),
            unanchored,
            truncated,
            token_meter: meter,
            ..CompletenessFlags::default()
        },
        watermark,
        host_ext_keys: request.host_ext.keys().cloned().collect(),
    })
}
