//! The reporting half of a production session: each document's progress, the run's counts, and the
//! terminal report persisted in the same statement that marks the run terminal.

use serde_json::{json, Value};
use spoke_operations::{SpokeReject, SpokeRejectCode, SpokeResult};

use mindcore_sqlite::ingest::{self as journal, RunKey};

use crate::ingest::perspective::{AccessDecision, METHODOLOGY_VERSION};
use crate::ingest::production_step::{
    DocumentPlan, DocumentProgress, DocumentProgressState, IngestStatusView, Session,
};

impl<'a> Session<'a> {
    /// Every document's progress as the caller reads it.
    pub(super) fn status(&self) -> Result<IngestStatusView, SpokeReject> {
        let mut documents = Vec::with_capacity(self.documents.len());
        for document in &self.documents {
            documents.push(DocumentProgress {
                document_id: document.document_id.clone(),
                version: document.version,
                path: document.path.clone(),
                state: self.document_state(document)?,
            });
        }
        let settled = documents
            .iter()
            .filter(|document| document.state == DocumentProgressState::Settled)
            .count();
        Ok(IngestStatusView {
            run_id: self.run.run_id.clone(),
            state: self.run.state.clone(),
            total_documents: u32::try_from(documents.len()).unwrap_or(u32::MAX),
            settled_documents: u32::try_from(settled).unwrap_or(u32::MAX),
            documents,
        })
    }

    /// One document's state: nothing to infer, uncertain, failed, settled or still pending.
    ///
    /// A journal row that no longer resolves is refused, exactly as the step refuses it: a corrupt
    /// receipt is not a failed document the caller could continue past.
    fn document_state(
        &self,
        document: &DocumentPlan,
    ) -> Result<DocumentProgressState, SpokeReject> {
        let Some(record) = self.access_record(document)? else {
            let failed = document
                .chunks
                .iter()
                .any(|chunk| chunk.state == journal::STATE_FAILED);
            return Ok(if failed {
                DocumentProgressState::Uncertain
            } else {
                DocumentProgressState::Pending
            });
        };
        if record.access == AccessDecision::None {
            return Ok(DocumentProgressState::NothingToInfer);
        }
        let mut committed = false;
        let mut failed = false;
        let mut uncertain = false;
        let mut pending = false;
        for chunk in &document.chunks {
            let retryable = self
                .proposals
                .iter()
                .any(|proposal| proposal.chunk_id == chunk.chunk_id && proposal.retryable);
            if retryable {
                uncertain = true;
                continue;
            }
            match chunk.state.as_str() {
                journal::STATE_COMMITTED => committed = true,
                journal::STATE_REJECTED => {}
                journal::STATE_FAILED => {
                    if self.checkpoint_exists(chunk, true) {
                        failed = true;
                    } else {
                        uncertain = true;
                    }
                }
                journal::STATE_PENDING => pending = true,
                _ => pending = true,
            }
        }
        if uncertain {
            return Ok(DocumentProgressState::Uncertain);
        }
        if failed {
            return Ok(DocumentProgressState::Failed);
        }
        if pending {
            return Ok(DocumentProgressState::Pending);
        }
        Ok(if committed {
            DocumentProgressState::Settled
        } else {
            DocumentProgressState::NothingToInfer
        })
    }

    /// The terminal report this run persists, derived only from what the journal holds.
    fn report(&self, state: &str) -> Result<Value, SpokeReject> {
        let mut documents = Vec::with_capacity(self.documents.len());
        let mut settled = 0usize;
        for document in &self.documents {
            let document_state = self.document_state(document)?;
            if document_state == DocumentProgressState::Settled {
                settled += 1;
            }
            documents.push(json!({
                "document_id": document.document_id,
                "version": document.version,
                "state": document_state,
            }));
        }
        Ok(json!({
            "run_id": self.run.run_id,
            "methodology": METHODOLOGY_VERSION,
            "state": state,
            "total_documents": self.documents.len(),
            "settled_documents": settled,
            "documents": documents,
        }))
    }

    /// Close the run: every document is settled or nothing to infer (a deterministic failure
    /// closes as failed), every batch is answered and settled, and no retryable settlement
    /// remains. The report is durable before the run is reported terminal.
    pub(super) async fn finish(
        &mut self,
    ) -> Result<super::production_step::IngestStep, SpokeReject> {
        let status = self.status()?;
        let mut failed = false;
        for document in &status.documents {
            match document.state {
                DocumentProgressState::Settled | DocumentProgressState::NothingToInfer => {}
                DocumentProgressState::Failed => failed = true,
                DocumentProgressState::Pending | DocumentProgressState::Uncertain => {
                    return Err(SpokeReject {
                        code: SpokeRejectCode::OutcomeUncertain,
                        message: format!(
                            "document {} still has unfinished or uncertain work",
                            document.document_id
                        ),
                        details: None,
                    });
                }
            }
        }
        if self.proposals.iter().any(|proposal| proposal.retryable) {
            return Err(SpokeReject {
                code: SpokeRejectCode::OutcomeUncertain,
                message: "a retryable settlement remains on this run".to_owned(),
                details: None,
            });
        }
        let state = if failed {
            journal::STATE_FAILED
        } else {
            journal::STATE_COMPLETED
        };
        let report = self.report(state)?;
        let (space, requester, run_id) = self.key_parts();
        match journal::finish(
            &self.authority.connection,
            RunKey {
                space_id: &space,
                requester: &requester,
                run_id: &run_id,
            },
            state,
            &report,
        )
        .await
        {
            SpokeResult::Ok(()) => {}
            SpokeResult::Reject(reject) => return Err(reject),
        }
        self.run.state = state.to_owned();
        self.run.report = Some(report);
        Ok(super::production_step::IngestStep::Finished(self.status()?))
    }
}
