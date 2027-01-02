//! The judgments half of a production session: the bounded synthesis batches over the items this
//! run settled, their review, and the append-only settlement into the Mind's carrier.
//!
//! A batch's journal is two rows of the existing batch table: the validated synthesis reply under
//! `2k` and the validated review reply under `2k + 1`. Both are revalidated on resume against the
//! batch inputs recomputed from the journal, so neither role is asked twice after a reopen.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use mindcore_sqlite::ingest::{self as journal, checkpoint_batch, RunKey};
use serde_json::Value;
use spoke_operations::{jcs_sha256_hex, SpokeReject, SpokeResult};

use crate::ingest::perspective::{
    current_judgments_of, is_perspective_judgment, judgment_review_schema, judgment_schema,
    settle_judgments, synthesis_payload, synthesis_review_payload, validate_access_output,
    validate_judgment_output, validate_judgment_review, AccessQuote, AdmittedItem, CurrentJudgment,
    ItemFamily, JudgmentBatch, JudgmentDate, JudgmentItem, PinnedDocument, ReviewedJudgment,
    ValidatedJudgment, JUDGMENT_REVIEW_PROMPT, MAX_BATCH_ITEMS, MAX_CURRENT_JUDGMENTS,
    SYNTHESIS_PROMPT,
};
use crate::ingest::production_step::{
    internal_reject, lift, IngestRole, IngestStep, RoleRequest, RunContributions, Session,
};

/// The journal ordinal of a batch's synthesis row: `2k`.
pub(super) fn synthesis_row(batch: u32) -> u32 {
    batch.saturating_mul(2)
}

/// The journal ordinal of a batch's review row: `2k + 1`.
pub(super) fn review_row(batch: u32) -> u32 {
    synthesis_row(batch).saturating_add(1)
}

/// One pinned document version, owned for as long as one batch is being built.
#[derive(Clone)]
pub(super) struct PinnedDocumentOwned {
    pub(super) document_id: String,
    pub(super) version: u64,
    pub(super) digest: String,
    pub(super) bytes: Arc<String>,
}

impl PinnedDocumentOwned {
    pub(super) fn as_pinned(&self) -> PinnedDocument<'_> {
        PinnedDocument {
            document_id: &self.document_id,
            version: self.version,
            digest: &self.digest,
            bytes: self.bytes.as_str(),
        }
    }
}

/// One batch's validated inputs and the pinned documents they resolve in.
pub(super) struct BatchInputs {
    pub(super) items: Vec<JudgmentItem>,
    pub(super) admitted: Vec<JudgmentItem>,
    pub(super) current: Vec<CurrentJudgment>,
    pub(super) pins: Vec<PinnedDocumentOwned>,
    pub(super) payload: String,
    pub(super) input_digest: String,
}

impl BatchInputs {
    fn batch<'s>(&'s self, pinned: &'s [PinnedDocument<'s>]) -> JudgmentBatch<'s, 's> {
        JudgmentBatch {
            settled_in_run: &self.items,
            admitted: &self.admitted,
            current: &self.current,
            pins: pinned,
        }
    }

    fn pinned(&self) -> Vec<PinnedDocument<'_>> {
        self.pins
            .iter()
            .map(PinnedDocumentOwned::as_pinned)
            .collect()
    }
}

impl<'a> Session<'a> {
    /// The judgment half of the run: one bounded synthesis batch at a time, then the finished
    /// status once every batch settled.
    pub(super) async fn judgment_step(&mut self) -> Result<IngestStep, SpokeReject> {
        // One authorized snapshot for this step: every batch slices it, so an item is resolved
        // once per invocation instead of once per batch, with the same order and batch digests.
        let run_items = self.run_items().await?;
        let count = u32::try_from(run_items.len().div_ceil(MAX_BATCH_ITEMS).max(1))
            .map_err(|_| internal_reject("the run carries too many items"))?;
        for ordinal in 0..count {
            let start = (ordinal as usize).saturating_mul(MAX_BATCH_ITEMS);
            let items =
                &run_items[start..run_items.len().min(start.saturating_add(MAX_BATCH_ITEMS))];
            let inputs = self.batch_inputs(ordinal, items).await?;
            let synthesis = self.batches.get(&synthesis_row(ordinal)).cloned();
            let review = self.batches.get(&review_row(ordinal)).cloned();
            let Some(synthesis) = synthesis else {
                return Ok(IngestStep::Needs(
                    self.synthesis_request(ordinal, inputs.payload)?,
                ));
            };
            let validated = self.validated_synthesis(&synthesis, &inputs)?;
            let Some(review) = review else {
                let payload = {
                    let pinned = inputs.pinned();
                    let batch = inputs.batch(&pinned);
                    lift(synthesis_review_payload(
                        &self.perspective,
                        self.note(),
                        &batch,
                        &validated,
                    ))?
                };
                return Ok(IngestStep::Needs(
                    self.judgment_review_request(ordinal, payload)?,
                ));
            };
            let reviewed = self.reviewed_judgments(&review, &validated, &inputs)?;
            let admitted = inputs.admitted.clone();
            let (space, requester, run_id) = self.key_parts();
            lift(
                settle_judgments(
                    self.mind,
                    RunKey {
                        space_id: &space,
                        requester: &requester,
                        run_id: &run_id,
                    },
                    ordinal,
                    &reviewed,
                    &admitted,
                )
                .await,
            )?;
        }
        self.finish().await
    }

    /// How many synthesis batches this run needs: one per 256 settled items, and at least one so
    /// an empty run still closes its judgment leg.
    pub(super) async fn batch_count(&mut self) -> Result<u32, SpokeReject> {
        let items = self.run_items().await?;
        let count = items.len().div_ceil(MAX_BATCH_ITEMS).max(1);
        u32::try_from(count).map_err(|_| internal_reject("the run carries too many items"))
    }

    /// The items this run settled, in chunk ordinal then claim index order.
    pub(super) async fn run_items(&mut self) -> Result<Vec<AdmittedItem>, SpokeReject> {
        let mut referenced: Vec<(u32, u32, String)> = Vec::new();
        let mut seen = BTreeSet::new();
        for proposal in &self.proposals {
            if proposal.outcome != journal::STATE_COMMITTED || proposal.retryable {
                continue;
            }
            let Some(item_id) = proposal.record_ids.first() else {
                continue;
            };
            if !seen.insert(item_id.clone()) {
                continue;
            }
            let ordinal = self
                .documents
                .iter()
                .flat_map(|document| document.chunks.iter())
                .find(|chunk| chunk.chunk_id == proposal.chunk_id)
                .map_or(u32::MAX, |chunk| chunk.ordinal);
            referenced.push((ordinal, proposal.claim_index, item_id.clone()));
        }
        referenced.sort();
        let mut items = Vec::with_capacity(referenced.len());
        for (_, _, item_id) in referenced {
            match AdmittedItem::settled(self.mind, &item_id).await {
                SpokeResult::Ok(Some(item)) => items.push(item),
                SpokeResult::Ok(None) => {
                    return Err(internal_reject(format!(
                        "the journal committed {item_id}, which this Mind cannot read back"
                    )))
                }
                SpokeResult::Reject(reject) => return Err(reject),
            }
        }
        Ok(items)
    }

    /// The items one batch ordinal carries.
    pub(super) async fn batch_items(
        &mut self,
        ordinal: u32,
    ) -> Result<Vec<AdmittedItem>, SpokeReject> {
        let run_items = self.run_items().await?;
        let start = (ordinal as usize).saturating_mul(MAX_BATCH_ITEMS);
        Ok(run_items
            .into_iter()
            .skip(start)
            .take(MAX_BATCH_ITEMS)
            .collect())
    }

    /// Build one batch's validated inputs: its items, every admitted item the judgments may cite,
    /// the newest current judgments and the pinned documents every date resolves in.
    pub(super) async fn batch_inputs(
        &mut self,
        ordinal: u32,
        items: &[AdmittedItem],
    ) -> Result<BatchInputs, SpokeReject> {
        let carrier = lift(
            self.mind
                .knowledge_get(self.mind.carrier_entry_id(), None)
                .await,
        )?;
        // The carrier as it stood before this batch: records this run appends under this or a
        // later ordinal are not part of the inputs the synthesis read. Run ids are only unique per
        // requester, so another caller's records under the same run id stay ordinary judgments.
        let mut records: Vec<Value> = mindcore_base::cognition::carrier_records(&carrier)
            .into_iter()
            // Only a perspective judgment owns the evidence and supersede semantics; an older or
            // unrelated belief with foreign metadata must not have its references resolved.
            .filter(is_perspective_judgment)
            .filter(|record| {
                if assessor(record) != Some(self.requester.as_str()) {
                    return true;
                }
                let metadata = mindcore_metadata(record);
                let run = metadata
                    .and_then(|metadata| metadata.get("run_id"))
                    .and_then(Value::as_str);
                let batch = metadata
                    .and_then(|metadata| metadata.get("batch"))
                    .and_then(Value::as_u64);
                match (run, batch) {
                    (Some(run), Some(batch)) => {
                        !(run == self.run.run_id && batch >= u64::from(ordinal))
                    }
                    _ => true,
                }
            })
            .collect();
        // Retire superseded history and apply the current-judgment bound before any evidence
        // resolves, so an unreadable old citation neither reads back nor blocks this batch.
        let retained = retained_current_indices(&records);
        let mut index = 0usize;
        records.retain(|_| {
            let keep = retained.contains(&index);
            index += 1;
            keep
        });
        let mut wanted: Vec<AdmittedItem> = Vec::new();
        let mut seen = BTreeSet::new();
        for item in items {
            if seen.insert(item.item_id().to_owned()) {
                wanted.push(item.clone());
            }
        }
        for record in &records {
            for reference in record
                .get("basis")
                .and_then(|basis| basis.get("evidence"))
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                let Some(id) = reference.get("id").and_then(Value::as_str) else {
                    continue;
                };
                if !seen.insert(id.to_owned()) {
                    continue;
                }
                match AdmittedItem::settled(self.mind, id).await {
                    SpokeResult::Ok(Some(item)) => wanted.push(item),
                    SpokeResult::Ok(None) => {
                        return Err(internal_reject(format!(
                            "a current judgment cites {id}, which this Mind cannot read back"
                        )))
                    }
                    SpokeResult::Reject(reject) => return Err(reject),
                }
            }
        }
        let mut pins: Vec<PinnedDocumentOwned> = Vec::new();
        let mut admitted: Vec<JudgmentItem> = Vec::with_capacity(wanted.len());
        let mut dates: BTreeMap<(String, u64), Option<AccessQuote>> = BTreeMap::new();
        for item in &wanted {
            let mut item_dates = Vec::new();
            for fact in item.facts() {
                let key = (fact.document_id.clone(), fact.version);
                let date = match dates.get(&key) {
                    Some(date) => date.clone(),
                    None => {
                        let date = self.date_for(&fact.document_id, fact.version).await?;
                        dates.insert(key, date.clone());
                        date
                    }
                };
                if let Some(date) = date {
                    item_dates.push(JudgmentDate::new(&fact.document_id, fact.version, date));
                }
                let (digest, bytes) = self.pin_bytes(&fact.document_id, fact.version).await?;
                if !pins
                    .iter()
                    .any(|pin| pin.document_id == fact.document_id && pin.version == fact.version)
                {
                    pins.push(PinnedDocumentOwned {
                        document_id: fact.document_id.clone(),
                        version: fact.version,
                        digest,
                        bytes,
                    });
                }
            }
            let pinned: Vec<PinnedDocument<'_>> =
                pins.iter().map(PinnedDocumentOwned::as_pinned).collect();
            admitted.push(lift(JudgmentItem::new(item.clone(), item_dates, &pinned))?);
        }
        // The retained records never exceed the bound, so the projection itself is the bound.
        let current = lift(current_judgments_of(&records, &admitted))?;
        let batch_items = admitted[..items.len().min(admitted.len())].to_vec();
        let payload = {
            let pinned = pins
                .iter()
                .map(PinnedDocumentOwned::as_pinned)
                .collect::<Vec<_>>();
            let batch = JudgmentBatch {
                settled_in_run: &batch_items,
                admitted: &admitted,
                current: &current,
                pins: &pinned,
            };
            lift(synthesis_payload(&self.perspective, self.note(), &batch))?
        };
        let input_digest = lift(jcs_sha256_hex(&parse(&payload)?))?;
        Ok(BatchInputs {
            items: batch_items,
            admitted,
            current,
            pins,
            payload,
            input_digest,
        })
    }

    /// A validated synthesis reply, revalidated against its batch inputs.
    pub(super) fn validated_synthesis(
        &self,
        synthesis: &journal::BatchCheckpoint,
        inputs: &BatchInputs,
    ) -> Result<Vec<ValidatedJudgment>, SpokeReject> {
        if synthesis.input_digest != inputs.input_digest {
            return Err(internal_reject(
                "the journaled synthesis batch no longer matches its inputs",
            ));
        }
        let value = parse(&synthesis.output)?;
        if lift(jcs_sha256_hex(&value))? != synthesis.output_digest {
            return Err(internal_reject(
                "the journaled synthesis reply does not match its digest",
            ));
        }
        let pinned = inputs.pinned();
        let batch = inputs.batch(&pinned);
        match validate_judgment_output(&value, &batch) {
            SpokeResult::Ok(validated) => Ok(validated),
            SpokeResult::Reject(_) => Err(internal_reject(
                "the journaled synthesis reply no longer resolves in its batch",
            )),
        }
    }

    /// A validated judgment review, revalidated against its batch inputs and its synthesis.
    pub(super) fn reviewed_judgments(
        &self,
        review: &journal::BatchCheckpoint,
        validated: &[ValidatedJudgment],
        inputs: &BatchInputs,
    ) -> Result<Vec<ReviewedJudgment>, SpokeReject> {
        if review.input_digest != self.review_input_digest(inputs, validated)? {
            return Err(internal_reject(
                "the journaled judgment review no longer matches its inputs",
            ));
        }
        let value = parse(&review.output)?;
        if lift(jcs_sha256_hex(&value))? != review.output_digest {
            return Err(internal_reject(
                "the journaled judgment review does not match its digest",
            ));
        }
        match validate_judgment_review(&value, validated) {
            SpokeResult::Ok(reviewed) if reviewed.len() == validated.len() => Ok(reviewed),
            SpokeResult::Ok(_) => Err(internal_reject(
                "the journaled judgment review decides fewer judgments",
            )),
            SpokeResult::Reject(_) => Err(internal_reject(
                "the journaled judgment review no longer decides its judgments",
            )),
        }
    }

    /// The JCS digest of the review payload one batch's synthesis produces, recomputed on resume.
    pub(super) fn review_input_digest(
        &self,
        inputs: &BatchInputs,
        validated: &[ValidatedJudgment],
    ) -> Result<String, SpokeReject> {
        let pinned = inputs.pinned();
        let batch = inputs.batch(&pinned);
        let payload = lift(synthesis_review_payload(
            &self.perspective,
            self.note(),
            &batch,
            validated,
        ))?;
        lift(jcs_sha256_hex(&parse(&payload)?))
    }

    fn synthesis_request(&self, ordinal: u32, payload: String) -> Result<RoleRequest, SpokeReject> {
        Ok(RoleRequest {
            call_id: self.call_id("synthesis", None, None, Some(ordinal))?,
            document_id: None,
            role: IngestRole::Synthesis,
            system_prompt: SYNTHESIS_PROMPT.to_owned(),
            output_schema: judgment_schema().clone(),
            payload,
        })
    }

    fn judgment_review_request(
        &self,
        ordinal: u32,
        payload: String,
    ) -> Result<RoleRequest, SpokeReject> {
        Ok(RoleRequest {
            call_id: self.call_id("judgment-reviewer", None, None, Some(ordinal))?,
            document_id: None,
            role: IngestRole::Reviewer,
            system_prompt: JUDGMENT_REVIEW_PROMPT.to_owned(),
            output_schema: judgment_review_schema().clone(),
            payload,
        })
    }

    /// The batch ordinal a synthesis reply answers.
    pub(super) async fn synthesis_batch_of(
        &mut self,
        request: &RoleRequest,
    ) -> Result<u32, SpokeReject> {
        let count = self.batch_count().await?;
        for ordinal in 0..count {
            if self.call_id("synthesis", None, None, Some(ordinal))? == request.call_id {
                return Ok(ordinal);
            }
        }
        Err(internal_reject(
            "the answer names no synthesis batch of this run",
        ))
    }

    /// The batch ordinal a judgment review answers.
    pub(super) async fn review_batch_of(
        &mut self,
        request: &RoleRequest,
    ) -> Result<u32, SpokeReject> {
        let count = self.batch_count().await?;
        for ordinal in 0..count {
            if self.call_id("judgment-reviewer", None, None, Some(ordinal))? == request.call_id {
                return Ok(ordinal);
            }
        }
        Err(internal_reject(
            "the answer names no judgment review of this run",
        ))
    }

    /// Checkpoint the synthesis reply of one batch.
    pub(super) async fn checkpoint_synthesis(
        &mut self,
        request: &RoleRequest,
        value: &Value,
    ) -> Result<(), SpokeReject> {
        let ordinal = self.synthesis_batch_of(request).await?;
        if self.batches.contains_key(&synthesis_row(ordinal)) {
            return Err(internal_reject("the judgment batch is already answered"));
        }
        let items = self.batch_items(ordinal).await?;
        let inputs = self.batch_inputs(ordinal, &items).await?;
        {
            let pinned = inputs.pinned();
            let batch = inputs.batch(&pinned);
            lift(validate_judgment_output(value, &batch))?;
        }
        let output = serde_json::to_string(value)
            .map_err(|_| internal_reject("the synthesis reply is not representable"))?;
        let digest = lift(jcs_sha256_hex(value))?;
        let (space, requester, run_id) = self.key_parts();
        lift(
            checkpoint_batch(
                &self.authority.connection,
                RunKey {
                    space_id: &space,
                    requester: &requester,
                    run_id: &run_id,
                },
                synthesis_row(ordinal),
                &inputs.input_digest,
                &output,
                &digest,
            )
            .await,
        )?;
        self.reload_batches().await
    }

    /// Checkpoint the review reply of one batch against its stored synthesis.
    pub(super) async fn checkpoint_judgment_review(
        &mut self,
        request: &RoleRequest,
        value: &Value,
    ) -> Result<(), SpokeReject> {
        let ordinal = self.review_batch_of(request).await?;
        if self.batches.contains_key(&review_row(ordinal)) {
            return Err(internal_reject("the judgment review is already answered"));
        }
        let items = self.batch_items(ordinal).await?;
        let inputs = self.batch_inputs(ordinal, &items).await?;
        let synthesis = match self.batches.get(&synthesis_row(ordinal)).cloned() {
            Some(synthesis) => synthesis,
            None => {
                return Err(internal_reject(
                    "the judgment review arrived before its synthesis",
                ))
            }
        };
        let validated = self.validated_synthesis(&synthesis, &inputs)?;
        lift(validate_judgment_review(value, &validated))?;
        let input_digest = self.review_input_digest(&inputs, &validated)?;
        let output = serde_json::to_string(value)
            .map_err(|_| internal_reject("the judgment review is not representable"))?;
        let digest = lift(jcs_sha256_hex(value))?;
        let (space, requester, run_id) = self.key_parts();
        lift(
            checkpoint_batch(
                &self.authority.connection,
                RunKey {
                    space_id: &space,
                    requester: &requester,
                    run_id: &run_id,
                },
                review_row(ordinal),
                &input_digest,
                &output,
                &digest,
            )
            .await,
        )?;
        self.reload_batches().await
    }

    /// The settled artifacts and carrier positions one run contributed. A memory record deleted
    /// after the run still reports its committed id; its content is never read back.
    pub(super) async fn contributions(&mut self) -> Result<RunContributions, SpokeReject> {
        let mut memory = Vec::new();
        let mut knowledge = Vec::new();
        let mut seen = BTreeSet::new();
        for proposal in &self.proposals {
            if proposal.outcome != journal::STATE_COMMITTED || proposal.retryable {
                continue;
            }
            let Some(item_id) = proposal.record_ids.first() else {
                continue;
            };
            if !seen.insert(item_id.clone()) {
                continue;
            }
            match AdmittedItem::settled(self.mind, item_id).await {
                SpokeResult::Ok(Some(item)) => match item.family() {
                    ItemFamily::Memory => memory.push(item.item_id().to_owned()),
                    ItemFamily::Knowledge => knowledge.push(item.item_id().to_owned()),
                },
                // The store's own marker decides, not a record read the caller may not be
                // admitted to: a permitted delete keeps the committed id in the list, while a
                // gone or unverifiable origin would silently shorten it and the run refuses.
                SpokeResult::Ok(None) => {
                    match journal::record_tombstone(
                        &self.authority.connection,
                        &self.space_id,
                        item_id,
                    )
                    .await
                    {
                        SpokeResult::Ok(Some(true)) => memory.push(item_id.clone()),
                        SpokeResult::Ok(_) => {
                            return Err(internal_reject(format!(
                                "the journal committed {item_id}, which this Mind cannot read back"
                            )))
                        }
                        SpokeResult::Reject(reject) => return Err(reject),
                    }
                }
                SpokeResult::Reject(reject) => return Err(reject),
            }
        }
        let carrier = lift(
            self.mind
                .knowledge_get(self.mind.carrier_entry_id(), None)
                .await,
        )?;
        let records = mindcore_base::cognition::carrier_records(&carrier);
        let mut append = Vec::new();
        let mut revised = Vec::new();
        for (index, record) in records.iter().enumerate() {
            if !is_perspective_judgment(record) {
                continue;
            }
            let Some(metadata) = mindcore_metadata(record) else {
                continue;
            };
            if metadata.get("run_id").and_then(Value::as_str) != Some(self.run.run_id.as_str()) {
                continue;
            }
            // The carrier belongs to one Mind: another caller's run may reuse this run id.
            if assessor(record) != Some(self.requester.as_str()) {
                continue;
            }
            let seq = u64::try_from(index).unwrap_or(u64::MAX);
            append.push(seq);
            if metadata.get("supersedes").and_then(Value::as_str).is_some() {
                revised.push(seq);
            }
        }
        append.sort_unstable();
        append.dedup();
        revised.sort_unstable();
        revised.dedup();
        Ok(RunContributions {
            run_id: self.run.run_id.clone(),
            memory_record_ids: memory,
            knowledge_entry_ids: knowledge,
            cognition_append_seqs: append,
            revised_cognition_append_seqs: revised,
        })
    }

    /// The validated receipt date of one document version, from this run or any run of this space.
    ///
    /// Another writer's decision answers this exactly as this run's own does, and an earlier
    /// receipt survives both the run-list horizon and a later `none` decision over the same
    /// version: the store answers the newest reply that carries a date, never one writer's page of
    /// runs. A journaled reply that no longer matches its digest or its pinned bytes refuses.
    pub(super) async fn date_for(
        &mut self,
        document_id: &str,
        version: u64,
    ) -> Result<Option<AccessQuote>, SpokeReject> {
        let key = (document_id.to_owned(), version);
        if let Some(cached) = self.prior_dates.get(&key) {
            return Ok(cached.clone());
        }
        if let Some(document) = self
            .documents
            .iter()
            .find(|document| document.document_id == document_id && document.version == version)
        {
            if let Some(date) = self.access_record(document)?.and_then(|record| record.date) {
                self.prior_dates.insert(key, Some(date.clone()));
                return Ok(Some(date));
            }
        }
        let (space, _, _) = self.key_parts();
        let (_, bytes) = self.pin_bytes(document_id, version).await?;
        let receipt = lift(
            journal::access_receipt(&self.authority.connection, &space, document_id, version).await,
        )?;
        let found = match receipt {
            Some(receipt) => {
                let value: Value = serde_json::from_str(&receipt.output)
                    .map_err(|_| internal_reject("a journaled access reply is not JSON"))?;
                if lift(jcs_sha256_hex(&value))? != receipt.digest {
                    return Err(internal_reject(
                        "a journaled access reply does not match its digest",
                    ));
                }
                match validate_access_output(&value, bytes.as_str()) {
                    SpokeResult::Ok(record) => record.date,
                    SpokeResult::Reject(_) => {
                        return Err(internal_reject(
                            "a journaled access reply no longer resolves in its pinned bytes",
                        ))
                    }
                }
            }
            None => None,
        };
        self.prior_dates.insert(key, found.clone());
        Ok(found)
    }

    /// The exact bytes and digest of one document version this session may read.
    pub(super) async fn pin_bytes(
        &mut self,
        document_id: &str,
        version: u64,
    ) -> Result<(String, Arc<String>), SpokeReject> {
        if let Some(pin) = self
            .pins
            .iter()
            .find(|pin| pin.document_id == document_id && pin.version == version)
        {
            return Ok((pin.digest.clone(), Arc::clone(&pin.bytes)));
        }
        if let Some(pin) = self.extra_pins.get(&(document_id.to_owned(), version)) {
            return Ok((pin.digest.clone(), Arc::clone(&pin.bytes)));
        }
        let bytes = lift(self.mind.read_document(document_id, version).await)?.bytes;
        let digest = blake3::hash(bytes.as_bytes()).to_hex().to_string();
        let pin = PinnedDocumentOwned {
            document_id: document_id.to_owned(),
            version,
            digest: digest.clone(),
            bytes: Arc::new(bytes),
        };
        self.extra_pins
            .insert((document_id.to_owned(), version), pin.clone());
        Ok((digest, pin.bytes))
    }

    pub(super) async fn reload_batches(&mut self) -> Result<(), SpokeReject> {
        let (space, requester, run_id) = self.key_parts();
        let batches = lift(
            journal::batch_checkpoints(
                &self.authority.connection,
                RunKey {
                    space_id: &space,
                    requester: &requester,
                    run_id: &run_id,
                },
            )
            .await,
        )?;
        self.batches = batches
            .into_iter()
            .map(|batch| (batch.ordinal, batch))
            .collect();
        Ok(())
    }
}

fn parse(output: &str) -> Result<Value, SpokeReject> {
    serde_json::from_str(output).map_err(|_| internal_reject("a journaled role reply is not JSON"))
}

/// The `mindcore` extension one carrier record carries, when it has one.
fn mindcore_metadata(record: &Value) -> Option<&Value> {
    record
        .get("extensions")
        .and_then(|extensions| extensions.get("mindcore"))
}

/// The principal a carrier record credits as its assessor.
fn assessor(record: &Value) -> Option<&str> {
    record
        .get("assessor")
        .and_then(|assessor| assessor.get("id"))
        .and_then(Value::as_str)
}

/// The indices of the perspective records an incoming batch resolves evidence for: the Mind's
/// current judgments, newest `MAX_CURRENT_JUDGMENTS`, without superseded history.
///
/// A record the projection must refuse stays an input, so a malformed judgment fails closed there
/// instead of vanishing with its target.
fn retained_current_indices(judgments: &[Value]) -> BTreeSet<usize> {
    let superseded: BTreeSet<&str> = judgments
        .iter()
        .filter_map(|record| {
            mindcore_metadata(record)
                .and_then(|metadata| metadata.get("supersedes"))
                .and_then(Value::as_str)
        })
        .collect();
    let mut latest: Vec<(usize, &str)> = Vec::new();
    let mut refused = Vec::new();
    for (index, record) in judgments.iter().enumerate() {
        let metadata = mindcore_metadata(record);
        let structure = (
            record.get("kind").and_then(Value::as_str) == Some("belief"),
            metadata
                .and_then(|metadata| metadata.get("statement"))
                .and_then(Value::as_str),
            metadata
                .and_then(|metadata| metadata.get("as_of"))
                .and_then(Value::as_str),
            record
                .get("target")
                .and_then(|target| target.get("target_id"))
                .and_then(Value::as_str),
            record.get("record_id").and_then(Value::as_str),
        );
        let (true, Some(_), Some(_), Some(target), Some(id)) = structure else {
            refused.push(index);
            continue;
        };
        if superseded.contains(id) {
            continue;
        }
        latest.retain(|(_, existing)| *existing != target);
        latest.push((index, target));
    }
    let drop = latest.len().saturating_sub(MAX_CURRENT_JUDGMENTS);
    let mut retained: BTreeSet<usize> = latest
        .into_iter()
        .skip(drop)
        .map(|(index, _)| index)
        .collect();
    retained.extend(refused);
    retained
}

#[cfg(test)]
mod tests;
