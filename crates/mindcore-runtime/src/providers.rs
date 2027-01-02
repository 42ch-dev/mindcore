//! The feature-neutral workflow seams: the provider handles a call injects and the one
//! `SpiError`-to-`SpokeReject` mapping the in-process facade and the served tools share.
//!
//! Both are Connect-free: `Mind::with_providers` and the in-process frame assembly use them with
//! default features, and the served tool registrations bind the same values.

use std::sync::Arc;

use serde_json::{Map, Value};

use mindcore_spi::{
    DomainLens, Embedder, HostServices, Judge, MindCapabilities, PolicyHook, PromptExtension,
    Reasoner, SpiError,
};
use spoke_operations::{SpokeReject, SpokeRejectCode};

/// The provider capabilities a tool call injects into its workflow.
///
/// Held as owned handles so a handler can live for the whole responder session; each call borrows
/// them into [`MindCapabilities`].
///
/// `OD-002` `#[non_exhaustive]` evaluation: kept directly constructible with
/// `..Default::default()` in the `0.x` minor bump (preferring [`Self::with_judge`]
/// and [`Default`] for forward compatibility), while [`mindcore_spi::JudgeQuestion`]
/// and [`mindcore_spi::JudgeAnswer`] are `#[non_exhaustive]` for wire extensibility.
#[derive(Clone)]
pub struct MindProviders {
    /// Embedding capability, when the host provides one.
    pub embedder: Option<Arc<dyn Embedder>>,
    /// Structured-reasoning capability, when the host provides one.
    pub reasoner: Option<Arc<dyn Reasoner>>,
    /// System One decision-model capability, when the host provides one.
    pub judge: Option<Arc<dyn Judge>>,
    /// Settlement policy hook; the workflow's default policy when `None`.
    pub policy_hook: Option<Arc<dyn PolicyHook>>,
    /// Domain lens applied to absorb and deliberate.
    pub lens: Option<Arc<dyn DomainLens>>,
    /// Layer 3 prompt extensions validated and appended after built-in methodology modules.
    pub prompt_extensions: Vec<PromptExtension>,
}

impl Default for MindProviders {
    /// The runtime-free composition: every provider capability is absent.
    fn default() -> Self {
        Self {
            embedder: None,
            reasoner: None,
            judge: None,
            policy_hook: None,
            lens: None,
            prompt_extensions: Vec::new(),
        }
    }
}

impl MindProviders {
    /// Attach a System One decision-model [`Judge`] capability to this provider set.
    #[must_use]
    pub fn with_judge(mut self, judge: Arc<dyn Judge>) -> Self {
        self.judge = Some(judge);
        self
    }

    /// Append one Layer 3 prompt extension to this provider set.
    pub fn with_prompt_extension(mut self, extension: PromptExtension) -> Self {
        self.prompt_extensions.push(extension);
        self
    }

    /// Append Layer 3 prompt extensions to this provider set.
    pub fn with_prompt_extensions(
        mut self,
        extensions: impl IntoIterator<Item = PromptExtension>,
    ) -> Self {
        self.prompt_extensions.extend(extensions);
        self
    }

    /// Borrow these capabilities into one workflow call's caps, over the execution seams the
    /// handle or surface composed from its store.
    pub(crate) fn capabilities<'a>(&'a self, services: &'a HostServices) -> MindCapabilities<'a> {
        MindCapabilities {
            router: None,
            embedder: self.embedder.as_deref(),
            reasoner: self.reasoner.as_deref(),
            judge: self.judge.as_deref(),
            policy_hook: self.policy_hook.as_deref(),
            prompt_extensions: &self.prompt_extensions,
            services,
        }
    }
}

/// One workflow failure as the wire reject the seam documents.
pub fn workflow_reject(error: SpiError) -> SpokeReject {
    match error {
        SpiError::Settlement(reject) => reject,
        SpiError::InvalidInput(message) => SpokeReject {
            code: SpokeRejectCode::InvalidInput,
            message,
            details: None,
        },
        SpiError::PolicyRejected(reason) => SpokeReject {
            code: SpokeRejectCode::InvalidInput,
            message: reason,
            details: Some(kind_details("policy_rejected")),
        },
        SpiError::DeadlineExceeded => workflow_retryable("deadline_exceeded"),
        SpiError::EmbeddingsUnavailable => workflow_internal("embeddings_unavailable"),
        SpiError::EmbeddingFailed(_) => workflow_internal("embedding_failed"),
        SpiError::ReasonerUnavailable => workflow_internal("reasoner_unavailable"),
        SpiError::RouterUnavailable => workflow_internal("router_unavailable"),
        SpiError::ReasonerFailed(_) => workflow_internal("reasoner_failed"),
        SpiError::InvalidReasonerOutput(_) => workflow_internal("invalid_reasoner_output"),
        SpiError::JudgeUnavailable => workflow_internal("judge_unavailable"),
        SpiError::JudgeFailed(_) => workflow_internal("judge_failed"),
        SpiError::InvalidJudgeOutput(_) => workflow_internal("invalid_judge_output"),
    }
}

/// A provider failure: the kind is structured, and the message never reflects provider internals.
fn workflow_internal(kind: &str) -> SpokeReject {
    SpokeReject {
        code: SpokeRejectCode::InternalError,
        message: "the mind workflow could not complete".into(),
        details: Some(kind_details(kind)),
    }
}

/// A refusal the caller may repeat unchanged: the deadline left nothing committed behind it.
pub(crate) fn workflow_retryable(kind: &str) -> SpokeReject {
    let mut reject = workflow_internal(kind);
    if let Some(details) = reject.details.as_mut() {
        details.insert("retry_class".to_string(), Value::String("retryable".into()));
    }
    reject
}

fn kind_details(kind: &str) -> Map<String, Value> {
    Map::from_iter([("kind".to_string(), Value::String(kind.to_string()))])
}
