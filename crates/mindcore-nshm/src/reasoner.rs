//! The pull-based reasoner bridge: a bridged run publishes each structured reasoning call as a
//! step and awaits the host's verdict through one shared state.
//!
//! One [`Bridge`] backs one active run. [`ChannelReasoner`] implements the runtime's `Reasoner`
//! over it, while the handle's `step`/`answer` methods drive the bridge and observe either the
//! next call or the finished outcome. A dropped reasoner future (a runtime deadline or a
//! cancelled handle) marks the run finished so no waiter can hang.

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::task::{Context, Poll, Waker};

use mindcore_runtime::{
    AdoptionRoute, CognitiveTaskKind, Mind, MindProviders, MindStore, Principal, Reasoner,
    SpiError, StructuredReasonRequest, TenantRepos, journal_dir,
};
use nsh_core::JsonValue;
use nsh_core::element::{JsError, JsObject, PropEnum};

#[cfg(feature = "deliberation")]
use crate::deliberate::{DeliberateInput, DeliberateOutcomeView};
use crate::error::{MindcoreRefusal, SpokeRejectCode, invalid_input, resolve};
use crate::write::{
    AbsorbPendingInput, AbsorbPendingReportView, AbsorbWriteRequest, AbsorbWriteResult,
    ConsolidateInput, ConsolidateReportView,
};

/// The workflow one bridged run drives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RunKind {
    /// An absorb run.
    Absorb,
    /// A pending-candidate sweep run.
    AbsorbPending,
    /// A consolidation run.
    Consolidate,
    /// A deliberation run.
    #[cfg(feature = "deliberation")]
    Deliberate,
}

/// The finished outcome of one bridged run.
#[derive(Debug, Clone)]
pub(crate) enum RunOutcome {
    /// An absorb run finished with its result or refusal.
    Absorb(Box<Result<AbsorbWriteResult, MindcoreRefusal>>),
    /// A pending-candidate sweep finished with its report or refusal.
    AbsorbPending(Box<Result<AbsorbPendingReportView, MindcoreRefusal>>),
    /// A consolidation run finished with its report or refusal.
    Consolidate(Box<Result<ConsolidateReportView, MindcoreRefusal>>),
    /// A deliberation run finished with its outcome or refusal.
    #[cfg(feature = "deliberation")]
    Deliberate(Result<DeliberateOutcomeView, MindcoreRefusal>),
}

/// The next event a step/answer driver observes from one bridged run.
#[derive(Debug, Clone)]
pub(crate) enum StepEvent {
    /// The run needs an answer to this reasoner call.
    Request(ReasonerStepRequest),
    /// The run finished with its result or refusal.
    Finished(Box<RunOutcome>),
}

/// Whether a bridged run needs an answer or finished.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PropEnum)]
pub enum ReasonerStepKind {
    /// A reasoner call is waiting for the host's answer.
    #[prop(rename = "needs")]
    Needs,
    /// The run finished and carries its result or refusal.
    #[prop(rename = "finished")]
    Finished,
}

/// One structured reasoning call a bridged run needs answered.
#[derive(Debug, Clone, JsObject)]
pub struct ReasonerStepRequest {
    /// The fresh call identity an answer names.
    pub call_id: String,
    /// The workflow's cognitive task kind wire name.
    pub task_kind: String,
    /// The fixed system prompt of the calling workflow.
    pub system_prompt: String,
    /// The authorized user payload, as the workflow rendered it.
    pub user_payload: String,
    /// The output schema the returned JSON must satisfy.
    pub output_schema: JsonValue,
}

/// One answer to the pending reasoner call of an absorb run.
#[derive(Debug, Clone, JsObject)]
#[prop(exact)]
pub struct AbsorbAnswerInput {
    /// The call id the step named.
    pub call_id: String,
    /// The reasoner verdict for that call.
    pub verdict: JsonValue,
}

/// One bridged absorb run's next reasoner step or finished result.
#[derive(Debug, Clone, JsObject)]
pub struct AbsorbStep {
    /// Whether this step needs an answer or finishes the run.
    pub kind: ReasonerStepKind,
    /// The call to answer, present only for a `needs` step.
    #[prop(skip_none)]
    pub request: Option<ReasonerStepRequest>,
    /// The finished absorb result, present only when the run succeeded.
    #[prop(skip_none)]
    pub result: Option<AbsorbWriteResult>,
    /// The finished refusal, present only when the run failed or was cancelled.
    #[prop(skip_none)]
    pub error: Option<MindcoreRefusal>,
}

/// One bridged pending-candidate sweep's next reasoner step or finished report.
#[derive(Debug, Clone, JsObject)]
pub struct AbsorbPendingStep {
    /// Whether this step needs an answer or finishes the run.
    pub kind: ReasonerStepKind,
    /// The call to answer, present only for a `needs` step.
    #[prop(skip_none)]
    pub request: Option<ReasonerStepRequest>,
    /// The finished pending sweep report, present only when the run succeeded.
    #[prop(skip_none)]
    pub result: Option<AbsorbPendingReportView>,
    /// The finished refusal, present only when the run failed or was cancelled.
    #[prop(skip_none)]
    pub error: Option<MindcoreRefusal>,
}

/// One answer to the pending reasoner call of a consolidation run.
#[derive(Debug, Clone, JsObject)]
#[prop(exact)]
pub struct ConsolidateAnswerInput {
    /// The call id the step named.
    pub call_id: String,
    /// The reasoner verdict for that call.
    pub verdict: JsonValue,
}

/// One bridged consolidation run's next reasoner step or finished report.
#[derive(Debug, Clone, JsObject)]
pub struct ConsolidateStep {
    /// Whether this step needs an answer or finishes the run.
    pub kind: ReasonerStepKind,
    /// The call to answer, present only for a `needs` step.
    #[prop(skip_none)]
    pub request: Option<ReasonerStepRequest>,
    /// The finished consolidation report, present only when the run succeeded.
    #[prop(skip_none)]
    pub result: Option<ConsolidateReportView>,
    /// The finished refusal, present only when the run failed or was cancelled.
    #[prop(skip_none)]
    pub error: Option<MindcoreRefusal>,
}

/// One answer to the pending reasoner call of a deliberation run.
#[cfg(feature = "deliberation")]
#[derive(Debug, Clone, JsObject)]
#[prop(exact)]
pub struct DeliberateAnswerInput {
    /// The call id the step named.
    pub call_id: String,
    /// The reasoner verdict for that call.
    pub verdict: JsonValue,
}

/// One bridged deliberation run's next reasoner step or finished outcome.
#[cfg(feature = "deliberation")]
#[derive(Debug, Clone, JsObject)]
pub struct DeliberateStep {
    /// Whether this step needs an answer or finishes the run.
    pub kind: ReasonerStepKind,
    /// The call to answer, present only for a `needs` step.
    #[prop(skip_none)]
    pub request: Option<ReasonerStepRequest>,
    /// The finished deliberation outcome, present only when the run succeeded.
    #[prop(skip_none)]
    pub result: Option<DeliberateOutcomeView>,
    /// The finished refusal, present only when the run failed or was cancelled.
    #[prop(skip_none)]
    pub error: Option<MindcoreRefusal>,
}

/// Process-wide monotonic sequence making every reasoner `callId` unique across runs/handles.
static NEXT_CALL_ID: AtomicU64 = AtomicU64::new(0);

/// Allocates one process-unique reasoner call id.
fn next_call_id() -> String {
    format!(
        "call-{}",
        NEXT_CALL_ID.fetch_add(1, AtomicOrdering::SeqCst) + 1
    )
}

/// The shared state one bridged run publishes steps and results through.
struct RunState {
    pending: Option<ReasonerStepRequest>,
    reply: Option<JsonValue>,
    terminal: Option<RunOutcome>,
    cancelled: bool,
    /// The call whose reasoner future was dropped, so its late answer observes cancellation.
    dropped_call: Option<String>,
    step_wakers: Vec<Waker>,
    reply_wakers: Vec<Waker>,
}

/// The channel-backed state of one active run.
pub(crate) struct Bridge {
    kind: RunKind,
    state: Mutex<RunState>,
}

impl Bridge {
    /// One fresh bridge for a run of `kind`.
    pub(crate) fn new(kind: RunKind) -> Self {
        Self {
            kind,
            state: Mutex::new(RunState {
                pending: None,
                reply: None,
                terminal: None,
                cancelled: false,
                dropped_call: None,
                step_wakers: Vec::new(),
                reply_wakers: Vec::new(),
            }),
        }
    }

    /// The shared state, ignoring poisoning because no panic may drop a pending call's wakers.
    fn lock(&self) -> MutexGuard<'_, RunState> {
        self.state.lock().unwrap_or_else(|error| error.into_inner())
    }

    /// The workflow this bridge drives.
    pub(crate) fn kind(&self) -> RunKind {
        self.kind
    }

    /// Whether this run has already finished or been cancelled.
    pub(crate) fn is_finished(&self) -> bool {
        self.lock().terminal.is_some()
    }

    /// Records the finished outcome and wakes every waiter.
    pub(crate) fn finish(&self, outcome: RunOutcome) {
        let (step_wakers, reply_wakers) = {
            let mut state = self.lock();
            if state.terminal.is_none() {
                state.terminal = Some(outcome);
            }
            state.pending = None;
            state.reply = None;
            (
                std::mem::take(&mut state.step_wakers),
                std::mem::take(&mut state.reply_wakers),
            )
        };
        wake_all(step_wakers);
        wake_all(reply_wakers);
    }

    /// Cancels the run with a bounded refusal and wakes every waiter.
    pub(crate) fn cancel(&self) {
        let (step_wakers, reply_wakers) = {
            let mut state = self.lock();
            if state.terminal.is_some() {
                return;
            }
            state.cancelled = true;
            state.pending = None;
            state.reply = None;
            state.terminal = Some(cancelled_outcome(self.kind));
            (
                std::mem::take(&mut state.step_wakers),
                std::mem::take(&mut state.reply_wakers),
            )
        };
        wake_all(step_wakers);
        wake_all(reply_wakers);
    }

    /// Delivers `verdict` to the exact pending call; an answer naming the call whose reasoner
    /// future was dropped observes the cancelled finish instead of refusing.
    pub(crate) fn deliver(&self, call_id: &str, verdict: JsonValue) -> Result<(), JsError> {
        let reply_wakers = {
            let mut state = self.lock();
            let Some(pending) = &state.pending else {
                if state.cancelled && state.dropped_call.as_deref() == Some(call_id) {
                    state.dropped_call = None;
                    return Ok(());
                }
                return Err(invalid_input(
                    "NO_PENDING_REASONER_CALL",
                    "no reasoner call is waiting for an answer",
                ));
            };
            if pending.call_id != call_id {
                return Err(invalid_input(
                    "REASONER_CALL_MISMATCH",
                    "the answer does not name the pending reasoner call",
                ));
            }
            state.pending = None;
            state.reply = Some(verdict);
            std::mem::take(&mut state.reply_wakers)
        };
        wake_all(reply_wakers);
        Ok(())
    }

    /// Awaits the next pending call or the finished outcome.
    pub(crate) async fn next_event(self: &Arc<Self>) -> StepEvent {
        NextEvent {
            bridge: Arc::clone(self),
        }
        .await
    }
}

/// The `Reasoner` implementation a bridged run installs in its re-opened `Mind`.
pub(crate) struct ChannelReasoner {
    bridge: Arc<Bridge>,
}

impl ChannelReasoner {
    /// One reasoner bound to `bridge`.
    pub(crate) fn new(bridge: Arc<Bridge>) -> Self {
        Self { bridge }
    }
}

impl Reasoner for ChannelReasoner {
    fn reason_structured<'life0, 'life1, 'async_trait>(
        &'life0 self,
        request: StructuredReasonRequest<'life1>,
    ) -> Pin<Box<dyn Future<Output = Result<JsonValue, SpiError>> + Send + 'async_trait>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
            let call_id = {
                let (step_wakers, call_id) = {
                    let mut state = self.bridge.lock();
                    if state.cancelled || state.terminal.is_some() {
                        return Err(SpiError::ReasonerFailed(
                            "the reasoner run is no longer active".to_owned(),
                        ));
                    }
                    if state.pending.is_some() {
                        return Err(SpiError::ReasonerFailed(
                            "a reasoner call is already pending".to_owned(),
                        ));
                    }
                    let call_id = next_call_id();
                    state.pending = Some(ReasonerStepRequest {
                        call_id: call_id.clone(),
                        task_kind: task_kind_name(request.task_kind),
                        system_prompt: request.system_prompt.to_owned(),
                        user_payload: request.user_payload.to_owned(),
                        output_schema: request.output_schema.clone(),
                    });
                    (std::mem::take(&mut state.step_wakers), call_id)
                };
                wake_all(step_wakers);
                call_id
            };
            let reply = WaitReply {
                bridge: Arc::clone(&self.bridge),
                call_id,
                done: false,
            };
            reply.await
        })
    }
}

/// The future a `reason_structured` call awaits for its verdict.
struct WaitReply {
    bridge: Arc<Bridge>,
    call_id: String,
    done: bool,
}

impl Future for WaitReply {
    type Output = Result<JsonValue, SpiError>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let outcome = {
            let mut state = self.bridge.lock();
            if let Some(reply) = state.reply.take() {
                Some(Ok(reply))
            } else if state.cancelled || state.terminal.is_some() {
                Some(Err(SpiError::ReasonerFailed(
                    "the reasoner run was cancelled".to_owned(),
                )))
            } else if state
                .pending
                .as_ref()
                .is_some_and(|pending| pending.call_id == self.call_id)
            {
                state.reply_wakers.push(cx.waker().clone());
                None
            } else {
                Some(Err(SpiError::ReasonerFailed(
                    "the reasoner call is no longer pending".to_owned(),
                )))
            }
        };
        match outcome {
            Some(result) => {
                self.done = true;
                Poll::Ready(result)
            }
            None => Poll::Pending,
        }
    }
}

impl Drop for WaitReply {
    fn drop(&mut self) {
        if self.done {
            return;
        }
        let step_wakers = {
            let mut state = self.bridge.lock();
            let ours = state
                .pending
                .as_ref()
                .is_some_and(|pending| pending.call_id == self.call_id)
                || state.reply.is_some();
            if !ours {
                return;
            }
            state.pending = None;
            state.reply = None;
            state.cancelled = true;
            state.dropped_call = Some(self.call_id.clone());
            std::mem::take(&mut state.step_wakers)
        };
        wake_all(step_wakers);
    }
}

/// The future the step/answer driver awaits for the next event.
struct NextEvent {
    bridge: Arc<Bridge>,
}

impl Future for NextEvent {
    type Output = StepEvent;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let mut state = self.bridge.lock();
        if let Some(terminal) = &state.terminal {
            return Poll::Ready(StepEvent::Finished(Box::new(terminal.clone())));
        }
        if let Some(pending) = &state.pending {
            return Poll::Ready(StepEvent::Request(pending.clone()));
        }
        state.step_wakers.push(cx.waker().clone());
        Poll::Pending
    }
}

/// Wakes every stored waker after the state lock is released.
fn wake_all(wakers: Vec<Waker>) {
    for waker in wakers {
        waker.wake();
    }
}

/// The bounded refusal a cancelled or dropped reasoner run finishes with.
fn cancelled_outcome(kind: RunKind) -> RunOutcome {
    let refusal = MindcoreRefusal {
        code: SpokeRejectCode::InternalError,
        message: "the reasoner run was cancelled".to_owned(),
        details: Some(serde_json::json!({
            "reason": "REASONER_CANCELLED",
            "retry_class": "terminal",
        })),
    };
    match kind {
        RunKind::Absorb => RunOutcome::Absorb(Box::new(Err(refusal))),
        RunKind::AbsorbPending => RunOutcome::AbsorbPending(Box::new(Err(refusal))),
        RunKind::Consolidate => RunOutcome::Consolidate(Box::new(Err(refusal))),
        #[cfg(feature = "deliberation")]
        RunKind::Deliberate => RunOutcome::Deliberate(Err(refusal)),
    }
}

/// The wire name of one cognitive task kind, derived from its serde snake_case name so a future
/// variant needs no change here; an unexpected serialization failure falls back to `"unknown"`.
fn task_kind_name(kind: CognitiveTaskKind) -> String {
    serde_json::to_value(kind)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_else(|| "unknown".to_owned())
}

/// One JS error as the boundary refusal the step's finished answer carries.
pub(crate) fn refusal_from_js(error: JsError) -> MindcoreRefusal {
    match error {
        JsError::Fields(fields) => {
            let code = fields
                .field("code")
                .and_then(JsonValue::as_str)
                .and_then(SpokeRejectCode::from_wire)
                .unwrap_or(SpokeRejectCode::InternalError);
            let details = fields.field("details").cloned();
            MindcoreRefusal {
                code,
                message: fields.message,
                details,
            }
        }
        JsError::Type(message) | JsError::Range(message) | JsError::Error(message) => {
            MindcoreRefusal {
                code: SpokeRejectCode::InternalError,
                message,
                details: None,
            }
        }
    }
}

/// Cancels one bridge's active run so every waiter wakes with a bounded refusal.
pub(crate) fn cancel_run(bridge: &Bridge) {
    bridge.cancel();
}

/// Refuses an answer when the bridge drives a workflow other than `expected`.
pub(crate) fn ensure_run_kind(bridge: &Bridge, expected: RunKind) -> Result<(), JsError> {
    if bridge.kind() != expected {
        return Err(invalid_input(
            "REASONER_RUN_MISMATCH",
            "the answer names another workflow's active run",
        ));
    }
    Ok(())
}

/// Delivers one answer to a bridge's pending call when the bridge drives `expected`.
pub(crate) fn deliver_answer(
    bridge: &Bridge,
    expected: RunKind,
    call_id: &str,
    verdict: JsonValue,
) -> Result<(), JsError> {
    ensure_run_kind(bridge, expected)?;
    bridge.deliver(call_id, verdict)
}

/// The boundary step shape of one absorb run event.
pub(crate) fn absorb_step_of(event: StepEvent) -> AbsorbStep {
    match event {
        StepEvent::Request(request) => AbsorbStep {
            kind: ReasonerStepKind::Needs,
            request: Some(request),
            result: None,
            error: None,
        },
        StepEvent::Finished(outcome) => match *outcome {
            RunOutcome::Absorb(outcome) => match *outcome {
                Ok(result) => AbsorbStep {
                    kind: ReasonerStepKind::Finished,
                    request: None,
                    result: Some(result),
                    error: None,
                },
                Err(error) => AbsorbStep {
                    kind: ReasonerStepKind::Finished,
                    request: None,
                    result: None,
                    error: Some(error),
                },
            },
            RunOutcome::AbsorbPending(_) | RunOutcome::Consolidate(_) => AbsorbStep {
                kind: ReasonerStepKind::Finished,
                request: None,
                result: None,
                error: Some(unexpected_outcome_refusal()),
            },
            #[cfg(feature = "deliberation")]
            RunOutcome::Deliberate(_) => AbsorbStep {
                kind: ReasonerStepKind::Finished,
                request: None,
                result: None,
                error: Some(unexpected_outcome_refusal()),
            },
        },
    }
}

/// The boundary step shape of one pending-candidate sweep event.
pub(crate) fn absorb_pending_step_of(event: StepEvent) -> AbsorbPendingStep {
    match event {
        StepEvent::Request(request) => AbsorbPendingStep {
            kind: ReasonerStepKind::Needs,
            request: Some(request),
            result: None,
            error: None,
        },
        StepEvent::Finished(outcome) => match *outcome {
            RunOutcome::AbsorbPending(outcome) => match *outcome {
                Ok(result) => AbsorbPendingStep {
                    kind: ReasonerStepKind::Finished,
                    request: None,
                    result: Some(result),
                    error: None,
                },
                Err(error) => AbsorbPendingStep {
                    kind: ReasonerStepKind::Finished,
                    request: None,
                    result: None,
                    error: Some(error),
                },
            },
            _ => AbsorbPendingStep {
                kind: ReasonerStepKind::Finished,
                request: None,
                result: None,
                error: Some(unexpected_outcome_refusal()),
            },
        },
    }
}

/// The boundary step shape of one consolidation run event.
pub(crate) fn consolidate_step_of(event: StepEvent) -> ConsolidateStep {
    match event {
        StepEvent::Request(request) => ConsolidateStep {
            kind: ReasonerStepKind::Needs,
            request: Some(request),
            result: None,
            error: None,
        },
        StepEvent::Finished(outcome) => match *outcome {
            RunOutcome::Consolidate(outcome) => match *outcome {
                Ok(result) => ConsolidateStep {
                    kind: ReasonerStepKind::Finished,
                    request: None,
                    result: Some(result),
                    error: None,
                },
                Err(error) => ConsolidateStep {
                    kind: ReasonerStepKind::Finished,
                    request: None,
                    result: None,
                    error: Some(error),
                },
            },
            _ => ConsolidateStep {
                kind: ReasonerStepKind::Finished,
                request: None,
                result: None,
                error: Some(unexpected_outcome_refusal()),
            },
        },
    }
}

/// The boundary step shape of one deliberation run event.
#[cfg(feature = "deliberation")]
pub(crate) fn deliberate_step_of(event: StepEvent) -> DeliberateStep {
    match event {
        StepEvent::Request(request) => DeliberateStep {
            kind: ReasonerStepKind::Needs,
            request: Some(request),
            result: None,
            error: None,
        },
        StepEvent::Finished(outcome) => match *outcome {
            RunOutcome::Deliberate(Ok(result)) => DeliberateStep {
                kind: ReasonerStepKind::Finished,
                request: None,
                result: Some(result),
                error: None,
            },
            RunOutcome::Deliberate(Err(error)) => DeliberateStep {
                kind: ReasonerStepKind::Finished,
                request: None,
                result: None,
                error: Some(error),
            },
            RunOutcome::Absorb(_) | RunOutcome::AbsorbPending(_) | RunOutcome::Consolidate(_) => {
                DeliberateStep {
                    kind: ReasonerStepKind::Finished,
                    request: None,
                    result: None,
                    error: Some(unexpected_outcome_refusal()),
                }
            }
        },
    }
}

/// The refusal an impossible cross-kind outcome maps to instead of panicking.
pub(crate) fn unexpected_outcome_refusal() -> MindcoreRefusal {
    MindcoreRefusal {
        code: SpokeRejectCode::InternalError,
        message: "the reasoner run finished with another workflow's outcome".to_owned(),
        details: Some(serde_json::json!({
            "reason": "REASONER_OUTCOME_UNEXPECTED",
            "retry_class": "terminal",
        })),
    }
}

/// The open context a handle keeps to re-open a fresh `Mind` with a bridge reasoner installed.
#[derive(Clone)]
pub(crate) struct OpenContext {
    /// The tenant repositories the original handle opened over.
    pub(crate) repos: Arc<TenantRepos>,
    /// The authenticated principal the original handle is bound to.
    pub(crate) principal: Principal,
    /// The providers the original handle was opened with.
    pub(crate) providers: MindProviders,
    /// The host journal root the original handle published to, when it had one.
    pub(crate) journal: Option<PathBuf>,
    /// The host adoption route the original handle bound, when it had one.
    pub(crate) adoption: Option<AdoptionRoute>,
}

impl OpenContext {
    /// Re-opens one `Mind` with the same journal, adoption route and providers, replacing the
    /// reasoner with `bridge`.
    async fn open_with_bridge(
        &self,
        store: &MindStore,
        mind_id: &str,
        bridge: &Arc<Bridge>,
    ) -> Result<Mind, MindcoreRefusal> {
        let mut mind = resolve(
            Mind::open_authenticated(store, self.principal.clone(), mind_id, &self.repos).await,
        )
        .map_err(refusal_from_js)?;
        if let Some(journal) = &self.journal {
            mind = mind.with_journal_publisher(journal_dir(journal.clone()));
        }
        if let Some(route) = &self.adoption {
            mind = mind.with_adoption_route(route.clone());
        }
        let mut providers = self.providers.clone();
        providers.reasoner = Some(Arc::new(ChannelReasoner::new(Arc::clone(bridge))));
        Ok(mind.with_providers(providers))
    }
}

/// Runs one absorb over a fresh `Mind` whose reasoner is `bridge`.
pub(crate) async fn run_absorb(
    store: Arc<MindStore>,
    context: OpenContext,
    mind_id: String,
    principal_id: String,
    input: AbsorbWriteRequest,
    bridge: Arc<Bridge>,
) -> Result<AbsorbWriteResult, MindcoreRefusal> {
    let mind = context.open_with_bridge(&store, &mind_id, &bridge).await?;
    crate::write::absorb(&mind, &principal_id, &mind_id, input)
        .await
        .map_err(refusal_from_js)
}

/// Runs one pending-candidate sweep over a fresh `Mind` whose reasoner is `bridge`.
pub(crate) async fn run_absorb_pending(
    store: Arc<MindStore>,
    context: OpenContext,
    mind_id: String,
    input: AbsorbPendingInput,
    bridge: Arc<Bridge>,
) -> Result<AbsorbPendingReportView, MindcoreRefusal> {
    let mind = context.open_with_bridge(&store, &mind_id, &bridge).await?;
    crate::write::absorb_pending(&mind, input)
        .await
        .map_err(refusal_from_js)
}

/// Runs one consolidation over a fresh `Mind` whose reasoner is `bridge`.
pub(crate) async fn run_consolidate(
    store: Arc<MindStore>,
    context: OpenContext,
    mind_id: String,
    input: ConsolidateInput,
    bridge: Arc<Bridge>,
) -> Result<ConsolidateReportView, MindcoreRefusal> {
    let mind = context.open_with_bridge(&store, &mind_id, &bridge).await?;
    crate::write::consolidate(&mind, input)
        .await
        .map_err(refusal_from_js)
}

/// Runs one deliberation over a fresh `Mind` whose reasoner is `bridge`.
#[cfg(feature = "deliberation")]
pub(crate) async fn run_deliberate(
    store: Arc<MindStore>,
    context: OpenContext,
    mind_id: String,
    input: DeliberateInput,
    bridge: Arc<Bridge>,
) -> Result<DeliberateOutcomeView, MindcoreRefusal> {
    let mind = context.open_with_bridge(&store, &mind_id, &bridge).await?;
    crate::deliberate::deliberate(&mind, input)
        .await
        .map_err(refusal_from_js)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn refusal_details(error: JsError) -> (String, JsonValue) {
        let JsError::Fields(fields) = error else {
            panic!("expected a structured refusal, got {error:?}");
        };
        let code = fields
            .field("code")
            .and_then(JsonValue::as_str)
            .expect("a refusal code")
            .to_owned();
        let details = fields.field("details").cloned().unwrap_or(JsonValue::Null);
        (code, details)
    }

    fn seed_pending_call(bridge: &Bridge) -> String {
        let call_id = "call-test-1".to_owned();
        bridge.lock().pending = Some(ReasonerStepRequest {
            call_id: call_id.clone(),
            task_kind: "absorb".to_owned(),
            system_prompt: String::new(),
            user_payload: String::new(),
            output_schema: JsonValue::Null,
        });
        call_id
    }

    #[test]
    fn task_kind_wire_names_match_existing_contract() {
        for (kind, expected) in [
            (CognitiveTaskKind::Absorb, "absorb"),
            (CognitiveTaskKind::Deliberate, "deliberate"),
            (CognitiveTaskKind::Rerank, "rerank"),
            (CognitiveTaskKind::Route, "route"),
            (CognitiveTaskKind::IngestExtract, "ingest_extract"),
            (CognitiveTaskKind::IngestReview, "ingest_review"),
        ] {
            assert_eq!(task_kind_name(kind), expected);
        }
    }

    #[test]
    fn mismatched_deliver_answer_refuses_without_consuming_the_pending_call() {
        let verdict = json!({"action": "promote", "evidence_ids": []});
        for (kind, mismatched) in [
            (RunKind::AbsorbPending, RunKind::Absorb),
            (RunKind::Absorb, RunKind::AbsorbPending),
        ] {
            let bridge = Bridge::new(kind);
            let call_id = seed_pending_call(&bridge);
            let error = deliver_answer(&bridge, mismatched, &call_id, verdict.clone())
                .expect_err("a mismatched workflow refuses the answer");
            let (code, details) = refusal_details(error);
            assert_eq!(code, "INVALID_INPUT");
            assert_eq!(details["reason"], "REASONER_RUN_MISMATCH");
            assert_eq!(details["retry_class"], "terminal");
            {
                let state = bridge.lock();
                assert_eq!(
                    state
                        .pending
                        .as_ref()
                        .map(|pending| pending.call_id.as_str()),
                    Some(call_id.as_str()),
                    "the refused answer keeps the pending call"
                );
                assert!(state.reply.is_none(), "the refused answer delivers nothing");
            }
            deliver_answer(&bridge, kind, &call_id, verdict.clone())
                .expect("the matching workflow answers the pending call");
            let state = bridge.lock();
            assert!(state.pending.is_none());
            assert_eq!(state.reply, Some(verdict.clone()));
        }
    }
}
