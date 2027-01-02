// Black-box contract for the analysis self-loop driver: consent binding and
// live destination revalidation, Tier 1/Tier 2 framing, refusal sanitization,
// RunKind isolation, and cancellation/timeout/reclaim cleanup.
import { expect, test } from "nsh/test";
import type {
  AbsorbAnswerInput,
  AbsorbPendingInput,
  AbsorbPendingReportView,
  AbsorbPendingStep,
  ConsolidateAnswerInput,
  ConsolidateInput,
  ConsolidateReportView,
  ConsolidateStep,
  MindcoreRefusal,
  ReasonerStepRequest,
  SpokeRejectCode,
} from "mindcore";

import {
  DestinationChanged,
  HubRefusal,
  type HostTurn,
  type ResolvedDestination,
  type RoleFrameRequest,
} from "../reasoning/hub";
import type { StructuredShotTarget } from "./tiers";
import type { TurnHost } from "./turn";
import {
  runSelfLoop,
  selfLoopCauseMessage,
  selfLoopConsentSentence,
  type SelfLoopCause,
  type SelfLoopConsentRequest,
  type SelfLoopKind,
  type SelfLoopMind,
  type SelfLoopOutcome,
  type SelfLoopProvenance,
  type SelfLoopRunOptions,
} from "./selfLoop";

const SUBJECT = "测试主题";
const BATCH = "batch-self-loop-1";
const PROFILE = "profile-digest-1";

const DESTINATION: ResolvedDestination = {
  provider: "loopback",
  modelId: "synthetic-model",
  api: "openai-completions",
  baseUrl: "https://first.invalid/v1",
};
const ELSEWHERE: ResolvedDestination = {
  provider: "loopback",
  modelId: "synthetic-model",
  api: "openai-completions",
  baseUrl: "https://second.invalid/v1",
};

const STRUCTURED_TARGET: StructuredShotTarget = {
  tier: "structured_shot",
  harness: "codex",
  model: { provider: "loopback", modelId: "synthetic-model" },
  permissionMode: "denyAll",
};

const ABSORB_SCHEMA = {
  type: "object",
  properties: {
    action: { type: "string" },
    evidence_ids: { type: "array", items: { type: "string" } },
  },
  required: ["action", "evidence_ids"],
  additionalProperties: false,
};
const ABSORB_VERDICT = { action: "promote", evidence_ids: [] as string[] };
const ABSORB_REQUEST: ReasonerStepRequest = {
  callId: "call-absorb-1",
  taskKind: "absorb",
  systemPrompt: "the library's absorb prompt",
  userPayload: '{"candidate":"cand-1"}',
  outputSchema: ABSORB_SCHEMA,
};
const ABSORB_REPORT: AbsorbPendingReportView = {
  items: [
    {
      candidateId: "cand-1",
      outcome: { candidateId: "cand-1", state: "settled", recordIds: ["rec-1"] },
    },
  ],
  hasMore: false,
  nextCursor: null,
};
const ABSORB_INPUT: AbsorbPendingInput = {
  idempotencyKey: "sweep-1",
  subject: SUBJECT,
  maxCandidates: 5,
};

const CONSOLIDATE_SCHEMA = {
  type: "object",
  properties: {
    items: {
      type: "array",
      items: {
        type: "object",
        properties: {
          kind: { type: "string" },
          recordId: { type: "string" },
        },
        required: ["kind", "recordId"],
        additionalProperties: false,
      },
    },
  },
  required: ["items"],
  additionalProperties: false,
};
const CONSOLIDATE_VERDICT = {
  items: [{ kind: "knowledge_distilled", recordId: "rec-1" }],
};
const CONSOLIDATE_REQUEST: ReasonerStepRequest = {
  callId: "call-consolidate-1",
  taskKind: "consolidate",
  systemPrompt: "the library's consolidate prompt",
  userPayload: '{"records":["rec-1"]}',
  outputSchema: CONSOLIDATE_SCHEMA,
};
const CONSOLIDATE_REPORT: ConsolidateReportView = {
  items: [
    {
      kind: "knowledge_distilled",
      entryId: "entry-1",
      citedRecordIds: ["rec-1"],
      citedIds: [],
    },
  ],
  settledKnowledgeIds: ["entry-1"],
  supersededKnowledgeIds: [],
  settledCognitionIds: [],
  escalations: [],
  hasMore: false,
  replayed: false,
  nextCursor: null,
};
const CONSOLIDATE_INPUT: ConsolidateInput = {
  idempotencyKey: "consolidate-1",
  subject: SUBJECT,
  maxRecords: 4,
};

const RAW_LEAKS = [
  "READ_ONLY_SECONDARY",
  "NOT_AUTHORIZED",
  "GRANT_REVOKED",
  "INVALID_INPUT",
  "OUTCOME_UNCERTAIN",
  "REASONER_RUN_MISMATCH",
  "REASONER_RUN_IN_PROGRESS",
  "INTERNAL_ERROR",
  "reasoner_unavailable",
  "HOST_AUTH_UNAVAILABLE",
  "DESTINATION_CHANGED",
  "UPSTREAM_CHANGED",
  "/Users/",
  "token=",
  "secret",
  "    at ",
];

function expectChinese(text: string): void {
  expect(text.length > 0).toBe(true);
  expect(/[\u4e00-\u9fff]/.test(text)).toBe(true);
}

function expectSanitized(text: string): void {
  for (const leak of RAW_LEAKS) {
    expect(text.includes(leak)).toBe(false);
  }
}

function refusal(code: SpokeRejectCode, message: string, details?: unknown): Error & MindcoreRefusal {
  const error = new Error(message) as Error & MindcoreRefusal;
  error.code = code;
  if (details !== undefined) {
    error.details = details;
  }
  return error;
}

function failedVerdict(verdict: unknown): boolean {
  return typeof verdict === "object" && verdict !== null &&
    (verdict as Record<string, unknown>).kind === "failed";
}

function expectFailedVerdict(verdict: unknown): void {
  expect(typeof verdict).toBe("object");
  expect(verdict !== null).toBe(true);
  const record = verdict as Record<string, unknown>;
  expect(record.kind).toBe("failed");
  expect(record.value).toBeNull();
  expect(typeof record.detail).toBe("string");
  const detail = record.detail as string;
  expect(detail.length > 0).toBe(true);
  expectSanitized(detail);
}

interface ScriptedHost extends TurnHost {
  readonly frames: RoleFrameRequest[];
  readonly callIds: (string | undefined)[];
  readonly prepares: number;
  readonly cancels: number;
  readonly closeAttempts: number;
  readonly closed: boolean;
}

interface HostScript {
  /** The destination `prepare` reports for its n-th check, or the reason it cannot. */
  prepared?: (attempt: number) => ResolvedDestination | Error;
  /** The completed reply text, the error the turn throws, or a turn that never answers. */
  answer?: (request: RoleFrameRequest, callId: string | undefined) => string | Error | "hang";
  /** Called once a prompt is requested, before its turn resolves. */
  afterPrompt?: () => void;
  /** Calls the host's onWritten as soon as the prompt is accepted. */
  written?: boolean;
  structured?: StructuredShotTarget;
  harness?: string;
  withCancel?: boolean;
  closeError?: Error;
}

function scriptedHost(script: HostScript): ScriptedHost {
  const frames: RoleFrameRequest[] = [];
  const callIds: (string | undefined)[] = [];
  let prepares = 0;
  let cancels = 0;
  let closeAttempts = 0;
  let closed = false;
  return {
    frames,
    callIds,
    ...(script.structured === undefined ? {} : { structured: script.structured }),
    ...(script.harness === undefined ? {} : { harness: script.harness }),
    get prepares() {
      return prepares;
    },
    get cancels() {
      return cancels;
    },
    get closeAttempts() {
      return closeAttempts;
    },
    get closed() {
      return closed;
    },
    async prepare(): Promise<ResolvedDestination> {
      const value = script.prepared?.(prepares) ?? DESTINATION;
      prepares += 1;
      if (value instanceof Error) {
        throw value;
      }
      return { ...value };
    },
    async prompt(request: RoleFrameRequest, callId?: string, onWritten?: () => void): Promise<HostTurn> {
      frames.push(request);
      callIds.push(callId);
      script.afterPrompt?.();
      if (script.written === true) onWritten?.();
      const reply = script.answer?.(request, callId) ?? JSON.stringify(ABSORB_VERDICT);
      if (reply instanceof Error) {
        throw reply;
      }
      if (reply === "hang") {
        return new Promise<HostTurn>(() => {});
      }
      return {
        text: reply,
        delivery: "sent",
        stopReason: "end_turn",
        frames: [],
      };
    },
    ...(script.withCancel === false
      ? {}
      : {
          async cancel(): Promise<void> {
            cancels += 1;
            await Promise.resolve();
          },
        }),
    async close(): Promise<void> {
      closeAttempts += 1;
      await Promise.resolve();
      closed = true;
      if (script.closeError !== undefined) {
        throw script.closeError;
      }
    },
  };
}

interface MindCalls {
  absorbSteps: AbsorbPendingInput[];
  absorbAnswers: AbsorbAnswerInput[];
  consolidateSteps: ConsolidateInput[];
  consolidateAnswers: ConsolidateAnswerInput[];
}

interface MindHandlers {
  absorbPendingStep?: (
    input: AbsorbPendingInput,
    call: number,
  ) => AbsorbPendingStep | Promise<AbsorbPendingStep>;
  absorbPendingAnswer?: (
    input: AbsorbAnswerInput,
    call: number,
  ) => AbsorbPendingStep | Promise<AbsorbPendingStep>;
  consolidateStep?: (
    input: ConsolidateInput,
    call: number,
  ) => ConsolidateStep | Promise<ConsolidateStep>;
  consolidateAnswer?: (
    input: ConsolidateAnswerInput,
    call: number,
  ) => ConsolidateStep | Promise<ConsolidateStep>;
}

function fakeMind(handlers: MindHandlers): { mind: SelfLoopMind; calls: MindCalls } {
  const calls: MindCalls = {
    absorbSteps: [],
    absorbAnswers: [],
    consolidateSteps: [],
    consolidateAnswers: [],
  };
  const mind: SelfLoopMind = {
    async absorbPendingStep(input: AbsorbPendingInput): Promise<AbsorbPendingStep> {
      const call = calls.absorbSteps.push(input);
      const handler = handlers.absorbPendingStep;
      if (handler === undefined) throw new Error("unexpected absorbPendingStep call");
      return handler(input, call);
    },
    async absorbPendingAnswer(input: AbsorbAnswerInput): Promise<AbsorbPendingStep> {
      const call = calls.absorbAnswers.push(input);
      const handler = handlers.absorbPendingAnswer;
      if (handler === undefined) throw new Error("unexpected absorbPendingAnswer call");
      return handler(input, call);
    },
    async consolidateStep(input: ConsolidateInput): Promise<ConsolidateStep> {
      const call = calls.consolidateSteps.push(input);
      const handler = handlers.consolidateStep;
      if (handler === undefined) throw new Error("unexpected consolidateStep call");
      return handler(input, call);
    },
    async consolidateAnswer(input: ConsolidateAnswerInput): Promise<ConsolidateStep> {
      const call = calls.consolidateAnswers.push(input);
      const handler = handlers.consolidateAnswer;
      if (handler === undefined) throw new Error("unexpected consolidateAnswer call");
      return handler(input, call);
    },
  };
  return { mind, calls };
}

function expectOnlyKind(calls: MindCalls, kind: SelfLoopKind): void {
  if (kind === "absorb_pending") {
    expect(calls.consolidateSteps.length).toBe(0);
    expect(calls.consolidateAnswers.length).toBe(0);
  } else {
    expect(calls.absorbSteps.length).toBe(0);
    expect(calls.absorbAnswers.length).toBe(0);
  }
}

/** One active bridged run per handle: a second start is refused until the pending call finishes. */
function activeAbsorbMind() {
  const state = { activeCallId: null as string | null };
  const { mind, calls } = fakeMind({
    absorbPendingStep: () => {
      if (state.activeCallId !== null) {
        throw refusal("INVALID_INPUT", "another reasoner run is active", {
          reason: "REASONER_RUN_IN_PROGRESS",
        });
      }
      state.activeCallId = ABSORB_REQUEST.callId;
      return { kind: "needs", request: ABSORB_REQUEST };
    },
    absorbPendingAnswer: (input) => {
      if (state.activeCallId !== input.callId) {
        throw refusal("INVALID_INPUT", "the answer does not name the active call", {
          reason: "REASONER_RUN_MISMATCH",
        });
      }
      if (failedVerdict(input.verdict)) {
        state.activeCallId = null;
        return {
          kind: "finished",
          result: null,
          error: refusal("INVALID_INPUT", "the reasoner run was cancelled", {
            reason: "REASONER_CANCELLED",
          }),
        };
      }
      state.activeCallId = null;
      return { kind: "finished", result: ABSORB_REPORT };
    },
  });
  return { mind, calls, state };
}

test("Tier 1 absorb_pending asks consent, bridges needs steps and sends the output verdict", async () => {
  const requests: SelfLoopConsentRequest[] = [];
  const steps: ReasonerStepRequest[] = [];
  const { mind, calls } = fakeMind({
    absorbPendingStep: (_input, call) =>
      call === 1
        ? { kind: "needs", request: ABSORB_REQUEST }
        : { kind: "finished", result: ABSORB_REPORT },
    absorbPendingAnswer: () => ({ kind: "finished", result: ABSORB_REPORT }),
  });
  const host = scriptedHost({
    harness: "omp",
    answer: () => JSON.stringify(ABSORB_VERDICT),
  });
  const options: SelfLoopRunOptions = {
    kind: "absorb_pending",
    mind,
    host,
    input: ABSORB_INPUT,
    batch: BATCH,
    profileDigest: PROFILE,
    approve: (request) => {
      requests.push(request);
      return true;
    },
    onStep: (info) => {
      expect(info.kind).toBe("absorb_pending");
      steps.push(info.request);
    },
  };
  const outcome: SelfLoopOutcome = await runSelfLoop(options);
  const provenance: SelfLoopProvenance = {
    harness: "omp",
    tier: "pure_reasoning",
    model: "synthetic-model",
  };
  expect(outcome).toEqual({ kind: "finished", report: ABSORB_REPORT, provenance });
  expect(requests.length).toBe(1);
  const consent = requests[0];
  if (consent === undefined) throw new Error("consent was not requested");
  expect(consent.kind).toBe("absorb_pending");
  expect(consent.subject).toBe(SUBJECT);
  expect(consent.limit).toBe(5);
  expect(consent.binding.batchDigest).toBe(BATCH);
  expect(consent.binding.profileDigest).toBe(PROFILE);
  expect(consent.binding.tier).toBe("pure_reasoning");
  if (consent.binding.tier === "pure_reasoning") {
    expect(consent.binding.destination).toEqual({
      host: "first.invalid",
      provider: "loopback",
      id: "synthetic-model",
      api: "openai-completions",
    });
  }
  expectChinese(consent.sentence);
  expect(consent.sentence).toContain("first.invalid");
  expect(steps.length).toBe(1);
  expect(steps[0]).toEqual(ABSORB_REQUEST);
  expect(calls.absorbSteps[0]).toEqual(ABSORB_INPUT);
  expect(calls.absorbAnswers.length).toBe(1);
  expect(calls.absorbAnswers[0]).toEqual({
    callId: ABSORB_REQUEST.callId,
    verdict: ABSORB_VERDICT,
  });
  expect(host.prepares >= 2).toBe(true);
  expect(host.frames.length).toBe(1);
  expect(host.callIds[0]).toBe(ABSORB_REQUEST.callId);
  expect(host.frames[0]).toEqual({
    systemPrompt: ABSORB_REQUEST.systemPrompt,
    outputSchema: ABSORB_REQUEST.outputSchema,
    payload: ABSORB_REQUEST.userPayload,
  });
  expectOnlyKind(calls, "absorb_pending");
  expect(host.closed).toBe(true);
}, 30_000);

test("Tier 2 consolidate uses the structured host, enforces the strict schema and finishes with provenance", async () => {
  const requests: SelfLoopConsentRequest[] = [];
  const { mind, calls } = fakeMind({
    consolidateStep: () => ({ kind: "needs", request: CONSOLIDATE_REQUEST }),
    consolidateAnswer: () => ({ kind: "finished", result: CONSOLIDATE_REPORT }),
  });
  const host = scriptedHost({
    structured: STRUCTURED_TARGET,
    answer: () => JSON.stringify(CONSOLIDATE_VERDICT),
  });
  const outcome: SelfLoopOutcome = await runSelfLoop({
    kind: "consolidate",
    mind,
    host,
    input: CONSOLIDATE_INPUT,
    batch: BATCH,
    profileDigest: PROFILE,
    approve: (request) => {
      requests.push(request);
      return true;
    },
  });
  const provenance: SelfLoopProvenance = {
    harness: "codex",
    tier: "structured_shot",
    model: "synthetic-model",
  };
  expect(outcome).toEqual({ kind: "finished", report: CONSOLIDATE_REPORT, provenance });
  expect(requests.length).toBe(1);
  const consent = requests[0];
  if (consent === undefined) throw new Error("consent was not requested");
  expect(consent.kind).toBe("consolidate");
  expect(consent.subject).toBe(SUBJECT);
  expect(consent.limit).toBe(4);
  expect(consent.binding.batchDigest).toBe(BATCH);
  expect(consent.binding.profileDigest).toBe(PROFILE);
  expect(consent.binding.tier).toBe("structured_shot");
  if (consent.binding.tier === "structured_shot") {
    expect(consent.binding.harness).toBe("codex");
    expect(consent.binding.model).toEqual({ provider: "loopback", modelId: "synthetic-model" });
    expect(consent.binding.permissionMode).toBe("denyAll");
  }
  expectChinese(consent.sentence);
  expect(consent.sentence).toContain("codex");
  expect(host.prepares).toBe(0);
  expect(host.frames.length).toBe(1);
  expect(host.callIds[0]).toBe(CONSOLIDATE_REQUEST.callId);
  expect(host.frames[0]).toEqual({
    systemPrompt: CONSOLIDATE_REQUEST.systemPrompt,
    outputSchema: CONSOLIDATE_REQUEST.outputSchema,
    payload: CONSOLIDATE_REQUEST.userPayload,
  });
  expect(calls.consolidateSteps[0]).toEqual(CONSOLIDATE_INPUT);
  expect(calls.consolidateAnswers.length).toBe(1);
  expect(calls.consolidateAnswers[0]).toEqual({
    callId: CONSOLIDATE_REQUEST.callId,
    verdict: CONSOLIDATE_VERDICT,
  });
  expectOnlyKind(calls, "consolidate");
  expect(host.closed).toBe(true);
}, 30_000);

test("Tier 2 refuses a non-strict schema as a failed reply instead of fabricating success", async () => {
  const looseRequest: ReasonerStepRequest = {
    ...CONSOLIDATE_REQUEST,
    callId: "call-loose-1",
    outputSchema: {
      type: "object",
      properties: { items: { type: "array" } },
      required: ["items"],
    },
  };
  const { mind, calls } = fakeMind({
    consolidateStep: () => ({ kind: "needs", request: looseRequest }),
    consolidateAnswer: () => ({
      kind: "finished",
      result: null,
      error: refusal("INVALID_INPUT", "the reply schema is not strict", {
        reason: "REASONER_INVALID_OUTPUT",
      }),
    }),
  });
  const host = scriptedHost({
    structured: STRUCTURED_TARGET,
    answer: () => JSON.stringify(CONSOLIDATE_VERDICT),
  });
  const outcome: SelfLoopOutcome = await runSelfLoop({
    kind: "consolidate",
    mind,
    host,
    input: CONSOLIDATE_INPUT,
    batch: BATCH,
    profileDigest: PROFILE,
    approve: () => true,
  });
  expect(outcome.kind === "finished").toBe(false);
  expect(outcome.kind === "refused" || outcome.kind === "interrupted").toBe(true);
  if (outcome.kind === "refused" || outcome.kind === "interrupted") {
    expect(outcome.message.length > 0).toBe(true);
    expectSanitized(outcome.message);
  }
  expect(host.prepares).toBe(0);
  expect(host.frames.length).toBe(0);
  expect(calls.consolidateAnswers.length >= 1).toBe(true);
  const delivered = calls.consolidateAnswers[0];
  if (delivered === undefined) throw new Error("no failed verdict was delivered");
  expect(delivered.callId).toBe(looseRequest.callId);
  expectFailedVerdict(delivered.verdict);
  expectOnlyKind(calls, "consolidate");
  expect(host.closed).toBe(true);
}, 30_000);

test("selfLoopConsentSentence names the Tier 1 destination and the Tier 2 harness in calm Chinese", () => {
  const absorb = selfLoopConsentSentence(
    {
      tier: "pure_reasoning",
      host: "first.invalid",
      provider: "loopback",
      id: "synthetic-model",
      api: "openai-completions",
    },
    { kind: "absorb_pending", subject: SUBJECT, limit: 5 },
  );
  expectChinese(absorb);
  expect(absorb).toContain("first.invalid");
  const consolidate = selfLoopConsentSentence(STRUCTURED_TARGET, {
    kind: "consolidate",
    subject: SUBJECT,
    limit: 4,
  });
  expectChinese(consolidate);
  expect(consolidate).toContain("codex");
  expect(consolidate.includes("first.invalid")).toBe(false);
});

test("declining consent returns declined without any step call and closes the host", async () => {
  const { mind, calls } = fakeMind({
    absorbPendingStep: () => {
      throw new Error("no step may be called after a declined consent");
    },
    absorbPendingAnswer: () => {
      throw new Error("no answer may be called after a declined consent");
    },
  });
  const host = scriptedHost({ harness: "omp" });
  const requests: SelfLoopConsentRequest[] = [];
  const outcome: SelfLoopOutcome = await runSelfLoop({
    kind: "absorb_pending",
    mind,
    host,
    input: ABSORB_INPUT,
    batch: BATCH,
    profileDigest: PROFILE,
    approve: (request) => {
      requests.push(request);
      return false;
    },
  });
  expect(outcome).toEqual({ kind: "declined" });
  expect(requests.length).toBe(1);
  expect(calls.absorbSteps.length).toBe(0);
  expect(calls.absorbAnswers.length).toBe(0);
  expect(calls.consolidateSteps.length).toBe(0);
  expect(calls.consolidateAnswers.length).toBe(0);
  expect(host.frames.length).toBe(0);
  expect(host.closed).toBe(true);
}, 30_000);

test("a changed destination after approval asks for consent again and sends nothing", async () => {
  const host = scriptedHost({
    harness: "omp",
    prepared: (attempt) => (attempt === 0 ? DESTINATION : ELSEWHERE),
    answer: () => JSON.stringify(ABSORB_VERDICT),
  });
  const { mind, calls } = fakeMind({
    absorbPendingStep: () => ({ kind: "needs", request: ABSORB_REQUEST }),
    absorbPendingAnswer: () => ({ kind: "finished", result: ABSORB_REPORT }),
  });
  let approvals = 0;
  const outcome: SelfLoopOutcome = await runSelfLoop({
    kind: "absorb_pending",
    mind,
    host,
    input: ABSORB_INPUT,
    batch: BATCH,
    profileDigest: PROFILE,
    approve: () => {
      approvals += 1;
      return true;
    },
  });
  expect(outcome.kind).toBe("needs_consent");
  if (outcome.kind === "needs_consent") {
    expect(outcome.cause).toBe("destination_changed");
    expect(outcome.message.length > 0).toBe(true);
    expectSanitized(outcome.message);
  }
  expect(approvals).toBe(1);
  expect(host.prepares >= 2).toBe(true);
  expect(host.frames.length).toBe(0);
  expect(calls.absorbAnswers.length).toBe(1);
  const delivered = calls.absorbAnswers[0];
  if (delivered === undefined) throw new Error("no failure verdict was delivered");
  expect(delivered.callId).toBe(ABSORB_REQUEST.callId);
  expectFailedVerdict(delivered.verdict);
  expectOnlyKind(calls, "absorb_pending");
  expect(host.closed).toBe(true);
}, 30_000);

for (const [rawCode, cause] of [
  ["DESTINATION_CHANGED", "destination_changed"],
  ["UPSTREAM_CHANGED", "upstream_changed"],
] as const) {
  test(`a ${rawCode} destination change before send asks for consent again`, async () => {
    const host = scriptedHost({
      harness: "omp",
      prepared: (attempt) =>
        attempt === 0
          ? DESTINATION
          : new DestinationChanged(rawCode, "changed /Users/private token=secret"),
      answer: () => JSON.stringify(ABSORB_VERDICT),
    });
    const { mind, calls } = fakeMind({
      absorbPendingStep: () => ({ kind: "needs", request: ABSORB_REQUEST }),
      absorbPendingAnswer: () => ({ kind: "finished", result: ABSORB_REPORT }),
    });
    let approvals = 0;
    const outcome: SelfLoopOutcome = await runSelfLoop({
      kind: "absorb_pending",
      mind,
      host,
      input: ABSORB_INPUT,
      batch: BATCH,
      profileDigest: PROFILE,
      approve: () => {
        approvals += 1;
        return true;
      },
    });
    expect(outcome.kind).toBe("needs_consent");
    if (outcome.kind === "needs_consent") {
      expect(outcome.cause).toBe(cause);
      expect(outcome.message.length > 0).toBe(true);
      expectSanitized(outcome.message);
    }
    expect(approvals).toBe(1);
    expect(host.frames.length).toBe(0);
    expect(calls.absorbAnswers.length).toBe(1);
    const delivered = calls.absorbAnswers[0];
    if (delivered === undefined) throw new Error("no failure verdict was delivered");
    expect(delivered.callId).toBe(ABSORB_REQUEST.callId);
    expectFailedVerdict(delivered.verdict);
    expectOnlyKind(calls, "absorb_pending");
    expect(host.closed).toBe(true);
  }, 30_000);
}

test("a HubRefusal preflight after approval is refused and finishes the active bridged run", async () => {
  const host = scriptedHost({
    harness: "omp",
    prepared: (attempt) =>
      attempt === 0
        ? DESTINATION
        : new HubRefusal("HOST_AUTH_UNAVAILABLE", "auth unavailable /Users/private token=secret"),
    answer: () => JSON.stringify(ABSORB_VERDICT),
  });
  const { mind, calls } = fakeMind({
    absorbPendingStep: () => ({ kind: "needs", request: ABSORB_REQUEST }),
    absorbPendingAnswer: () => ({ kind: "finished", result: ABSORB_REPORT }),
  });
  let approvals = 0;
  const outcome: SelfLoopOutcome = await runSelfLoop({
    kind: "absorb_pending",
    mind,
    host,
    input: ABSORB_INPUT,
    batch: BATCH,
    profileDigest: PROFILE,
    approve: () => {
      approvals += 1;
      return true;
    },
  });
  expect(outcome.kind).toBe("refused");
  if (outcome.kind === "refused") {
    expect(outcome.message.length > 0).toBe(true);
    expectSanitized(outcome.message);
  }
  expect(approvals).toBe(1);
  expect(host.frames.length).toBe(0);
  expect(calls.absorbAnswers.length).toBe(1);
  const delivered = calls.absorbAnswers[0];
  if (delivered === undefined) throw new Error("no failure verdict was delivered");
  expect(delivered.callId).toBe(ABSORB_REQUEST.callId);
  expectFailedVerdict(delivered.verdict);
  expectOnlyKind(calls, "absorb_pending");
  expect(host.closed).toBe(true);
}, 30_000);

const CAUSES: SelfLoopCause[] = [
  "run_in_progress",
  "run_mismatch",
  "read_only",
  "not_authorized",
  "invalid_request",
  "reasoner_unavailable",
  "uncertain",
  "cancelled",
  "timeout",
  "destination_changed",
  "upstream_changed",
  "refused",
  "reclaim_failed",
  "failed",
];

test("selfLoopCauseMessage returns calm Chinese copy without raw codes, paths, credentials or stacks", () => {
  for (const cause of CAUSES) {
    const message = selfLoopCauseMessage(cause);
    expectChinese(message);
    expectSanitized(message);
  }
});

const REFUSAL_MAPPINGS: {
  label: string;
  error: () => Error;
  causes: SelfLoopCause[];
}[] = [
  {
    label: "READ_ONLY_SECONDARY",
    causes: ["read_only"],
    error: () =>
      refusal("INTERNAL_ERROR", "store is read-only /Users/private token=secret\n    at x", {
        reason: "READ_ONLY_SECONDARY",
        retry_class: "retryable",
      }),
  },
  {
    label: "NOT_AUTHORIZED",
    causes: ["not_authorized"],
    error: () =>
      refusal("NOT_AUTHORIZED", "forbidden /Users/private token=secret\n    at x"),
  },
  {
    label: "GRANT_REVOKED",
    causes: ["not_authorized"],
    error: () =>
      refusal("GRANT_REVOKED", "revoked /Users/private token=secret\n    at x"),
  },
  {
    label: "REASONER_RUN_MISMATCH",
    causes: ["run_mismatch"],
    error: () =>
      refusal("INVALID_INPUT", "mismatched run /Users/private token=secret", {
        reason: "REASONER_RUN_MISMATCH",
      }),
  },
  {
    label: "REASONER_RUN_IN_PROGRESS",
    causes: ["run_in_progress"],
    error: () =>
      refusal("INVALID_INPUT", "run already active /Users/private token=secret", {
        reason: "REASONER_RUN_IN_PROGRESS",
      }),
  },
  {
    label: "OUTCOME_UNCERTAIN",
    causes: ["uncertain"],
    error: () =>
      refusal("OUTCOME_UNCERTAIN", "outcome uncertain /Users/private token=secret\n    at x", {
        reason: "OUTCOME_UNCERTAIN",
      }),
  },
  {
    label: "reasoner_unavailable",
    causes: ["reasoner_unavailable"],
    error: () =>
      refusal("INTERNAL_ERROR", "no reasoner /Users/private token=secret", {
        kind: "reasoner_unavailable",
      }),
  },
  {
    label: "INVALID_INPUT",
    causes: ["invalid_request", "failed"],
    error: () =>
      refusal("INVALID_INPUT", "bad input /Users/private token=secret", {
        reason: "SOMETHING_ELSE",
      }),
  },
];

for (const { label, error, causes } of REFUSAL_MAPPINGS) {
  test(`MindCore refusal ${label} maps to a sanitized typed cause`, async () => {
    const { mind, calls } = fakeMind({
      absorbPendingStep: () => {
        throw error();
      },
    });
    const host = scriptedHost({ harness: "omp" });
    const outcome: SelfLoopOutcome = await runSelfLoop({
      kind: "absorb_pending",
      mind,
      host,
      input: ABSORB_INPUT,
      batch: BATCH,
      profileDigest: PROFILE,
      approve: () => true,
    });
    expect(outcome.kind).toBe("refused");
    if (outcome.kind === "refused") {
      expect(causes.includes(outcome.cause)).toBe(true);
      expect(outcome.message).toBe(selfLoopCauseMessage(outcome.cause));
      expectChinese(outcome.message);
      expectSanitized(outcome.message);
    }
    expect(calls.absorbAnswers.length).toBe(0);
    expect(host.frames.length).toBe(0);
    expect(host.closed).toBe(true);
  }, 30_000);
}

test("a finished step that carries OUTCOME_UNCERTAIN is refused as uncertain and never reported as success", async () => {
  const { mind, calls } = fakeMind({
    absorbPendingStep: () => ({
      kind: "finished",
      request: null,
      result: ABSORB_REPORT,
      error: refusal("OUTCOME_UNCERTAIN", "uncertain /Users/private token=secret", {
        reason: "OUTCOME_UNCERTAIN",
      }),
    }),
  });
  const host = scriptedHost({ harness: "omp" });
  const outcome: SelfLoopOutcome = await runSelfLoop({
    kind: "absorb_pending",
    mind,
    host,
    input: ABSORB_INPUT,
    batch: BATCH,
    profileDigest: PROFILE,
    approve: () => true,
  });
  expect(outcome.kind).toBe("refused");
  if (outcome.kind === "refused") {
    expect(outcome.cause).toBe("uncertain");
    expect(outcome.message).toBe(selfLoopCauseMessage("uncertain"));
    expectChinese(outcome.message);
    expectSanitized(outcome.message);
  }
  expect(outcome.kind === "finished").toBe(false);
  expect(calls.absorbAnswers.length).toBe(0);
  expect(host.closed).toBe(true);
}, 30_000);

test("a refusal from the answer method maps to the same typed cause without retry", async () => {
  const { mind, calls } = fakeMind({
    absorbPendingStep: () => ({ kind: "needs", request: ABSORB_REQUEST }),
    absorbPendingAnswer: () => {
      throw refusal("NOT_AUTHORIZED", "forbidden /Users/private token=secret");
    },
  });
  const host = scriptedHost({
    harness: "omp",
    answer: () => JSON.stringify(ABSORB_VERDICT),
  });
  const outcome: SelfLoopOutcome = await runSelfLoop({
    kind: "absorb_pending",
    mind,
    host,
    input: ABSORB_INPUT,
    batch: BATCH,
    profileDigest: PROFILE,
    approve: () => true,
  });
  expect(outcome.kind).toBe("refused");
  if (outcome.kind === "refused") {
    expect(outcome.cause).toBe("not_authorized");
    expect(outcome.message).toBe(selfLoopCauseMessage("not_authorized"));
    expectChinese(outcome.message);
    expectSanitized(outcome.message);
  }
  expect(calls.absorbAnswers.length).toBe(1);
  expectOnlyKind(calls, "absorb_pending");
  expect(host.closed).toBe(true);
}, 30_000);

test("REASONER_RUN_IN_PROGRESS is not retried and never calls another kind", async () => {
  const { mind, calls } = fakeMind({
    absorbPendingStep: () => {
      throw refusal("INVALID_INPUT", "active run /Users/private token=secret", {
        reason: "REASONER_RUN_IN_PROGRESS",
      });
    },
  });
  const host = scriptedHost({ harness: "omp" });
  const outcome: SelfLoopOutcome = await runSelfLoop({
    kind: "absorb_pending",
    mind,
    host,
    input: ABSORB_INPUT,
    batch: BATCH,
    profileDigest: PROFILE,
    approve: () => true,
  });
  expect(outcome.kind).toBe("refused");
  if (outcome.kind === "refused") {
    expect(outcome.cause).toBe("run_in_progress");
    expect(outcome.message).toBe(selfLoopCauseMessage("run_in_progress"));
    expectChinese(outcome.message);
    expectSanitized(outcome.message);
  }
  expect(calls.absorbSteps.length).toBe(1);
  expect(calls.absorbAnswers.length).toBe(0);
  expectOnlyKind(calls, "absorb_pending");
  expect(host.frames.length).toBe(0);
  expect(host.closed).toBe(true);
}, 30_000);

test("REASONER_RUN_MISMATCH on a consolidate answer is not retried and never crosses to absorb", async () => {
  const { mind, calls } = fakeMind({
    consolidateStep: () => ({ kind: "needs", request: CONSOLIDATE_REQUEST }),
    consolidateAnswer: () => {
      throw refusal("INVALID_INPUT", "another workflow run /Users/private token=secret", {
        reason: "REASONER_RUN_MISMATCH",
      });
    },
  });
  const host = scriptedHost({
    structured: STRUCTURED_TARGET,
    answer: () => JSON.stringify(CONSOLIDATE_VERDICT),
  });
  const outcome: SelfLoopOutcome = await runSelfLoop({
    kind: "consolidate",
    mind,
    host,
    input: CONSOLIDATE_INPUT,
    batch: BATCH,
    profileDigest: PROFILE,
    approve: () => true,
  });
  expect(outcome.kind).toBe("refused");
  if (outcome.kind === "refused") {
    expect(outcome.cause).toBe("run_mismatch");
    expect(outcome.message).toBe(selfLoopCauseMessage("run_mismatch"));
    expectChinese(outcome.message);
    expectSanitized(outcome.message);
  }
  expect(calls.consolidateSteps.length).toBe(1);
  expect(calls.consolidateAnswers.length).toBe(1);
  expectOnlyKind(calls, "consolidate");
  expect(host.closed).toBe(true);
}, 30_000);

test("an aborted signal cancels the host, answers the pending call with a failure and closes", async () => {
  const active = activeAbsorbMind();
  const controller = new AbortController();
  const host = scriptedHost({
    harness: "omp",
    withCancel: false,
    answer: () => JSON.stringify(ABSORB_VERDICT),
  });
  const outcome: SelfLoopOutcome = await runSelfLoop({
    kind: "absorb_pending",
    mind: active.mind,
    host,
    input: ABSORB_INPUT,
    batch: BATCH,
    profileDigest: PROFILE,
    approve: () => true,
    signal: controller.signal,
    onStep: () => controller.abort(),
  });
  expect(outcome.kind).toBe("cancelled");
  if (outcome.kind === "cancelled") {
    expect(outcome.written).toBe(false);
    expect(outcome.message).toBe(selfLoopCauseMessage("cancelled"));
    expectSanitized(outcome.message);
  }
  expect(host.frames.length).toBe(0);
  expect(active.calls.absorbAnswers.length).toBe(1);
  const delivered = active.calls.absorbAnswers[0];
  if (delivered === undefined) throw new Error("no failure verdict was delivered");
  expect(delivered.callId).toBe(ABSORB_REQUEST.callId);
  expectFailedVerdict(delivered.verdict);
  expect(active.state.activeCallId).toBeNull();
  expect(host.closed).toBe(true);

  // The finished bridged run must not leave the next start refused as RUN_IN_PROGRESS.
  const nextHost = scriptedHost({
    harness: "omp",
    answer: () => JSON.stringify(ABSORB_VERDICT),
  });
  const next: SelfLoopOutcome = await runSelfLoop({
    kind: "absorb_pending",
    mind: active.mind,
    host: nextHost,
    input: ABSORB_INPUT,
    batch: BATCH,
    profileDigest: PROFILE,
    approve: () => true,
  });
  expect(next).toEqual({
    kind: "finished",
    report: ABSORB_REPORT,
    provenance: { harness: "omp", tier: "pure_reasoning", model: "synthetic-model" },
  });
  expect(nextHost.closed).toBe(true);
}, 30_000);

test("an abort during an in-flight role call cancels the host, answers the pending call and closes", async () => {
  const active = activeAbsorbMind();
  const controller = new AbortController();
  const host = scriptedHost({
    harness: "omp",
    answer: () => "hang",
    written: true,
    afterPrompt: () => queueMicrotask(() => controller.abort()),
  });
  const outcome: SelfLoopOutcome = await runSelfLoop({
    kind: "absorb_pending",
    mind: active.mind,
    host,
    input: ABSORB_INPUT,
    batch: BATCH,
    profileDigest: PROFILE,
    approve: () => true,
    deadlineMs: 40,
    signal: controller.signal,
  });
  expect(outcome.kind).toBe("cancelled");
  if (outcome.kind === "cancelled") {
    expect(outcome.written).toBe(true);
    expect(outcome.message).toBe("已取消本次运行；请求已经发出，已写入的结果以 Mind 当前内容为准。");
    expect(outcome.message.includes("没有发送新的内容")).toBe(false);
    expectSanitized(outcome.message);
  }
  expect(host.frames.length).toBe(1);
  expect(host.cancels >= 1).toBe(true);
  expect(active.calls.absorbAnswers.length).toBe(1);
  const delivered = active.calls.absorbAnswers[0];
  if (delivered === undefined) throw new Error("no failure verdict was delivered");
  expect(delivered.callId).toBe(ABSORB_REQUEST.callId);
  expectFailedVerdict(delivered.verdict);
  expect(active.state.activeCallId).toBeNull();
  expect(host.closed).toBe(true);

  // The finished bridged run must not leave the next start refused as RUN_IN_PROGRESS.
  const nextHost = scriptedHost({
    harness: "omp",
    answer: () => JSON.stringify(ABSORB_VERDICT),
  });
  const next: SelfLoopOutcome = await runSelfLoop({
    kind: "absorb_pending",
    mind: active.mind,
    host: nextHost,
    input: ABSORB_INPUT,
    batch: BATCH,
    profileDigest: PROFILE,
    approve: () => true,
  });
  expect(next.kind).toBe("finished");
  expect(nextHost.closed).toBe(true);
}, 30_000);

test("a role call timeout cancels the host, finishes the pending call and reports timeout", async () => {
  const active = activeAbsorbMind();
  const host = scriptedHost({ harness: "omp", answer: () => "hang" });
  const outcome: SelfLoopOutcome = await runSelfLoop({
    kind: "absorb_pending",
    mind: active.mind,
    host,
    input: ABSORB_INPUT,
    batch: BATCH,
    profileDigest: PROFILE,
    approve: () => true,
    deadlineMs: 40,
  });
  expect(outcome.kind).toBe("interrupted");
  if (outcome.kind === "interrupted") {
    expect(outcome.cause).toBe("timeout");
    expect(outcome.written).toBe(false);
    expect(outcome.delivery).toBe("blocked");
    expect(outcome.message.length > 0).toBe(true);
    expectSanitized(outcome.message);
  }
  expect(host.cancels >= 1).toBe(true);
  expect(host.closed).toBe(true);
  expect(active.calls.absorbAnswers.length).toBe(1);
  const delivered = active.calls.absorbAnswers[0];
  if (delivered === undefined) throw new Error("no failure verdict was delivered");
  expect(delivered.callId).toBe(ABSORB_REQUEST.callId);
  expectFailedVerdict(delivered.verdict);
  expect(active.state.activeCallId).toBeNull();

  const nextHost = scriptedHost({
    harness: "omp",
    answer: () => JSON.stringify(ABSORB_VERDICT),
  });
  const next: SelfLoopOutcome = await runSelfLoop({
    kind: "absorb_pending",
    mind: active.mind,
    host: nextHost,
    input: ABSORB_INPUT,
    batch: BATCH,
    profileDigest: PROFILE,
    approve: () => true,
  });
  expect(next.kind).toBe("finished");
  expect(nextHost.closed).toBe(true);
}, 30_000);

test("a thrown role-call error cancels the host, delivers a failure verdict and closes", async () => {
  const active = activeAbsorbMind();
  const host = scriptedHost({
    harness: "omp",
    answer: () => new Error("provider failed /Users/private token=secret\n    at x"),
  });
  const outcome: SelfLoopOutcome = await runSelfLoop({
    kind: "absorb_pending",
    mind: active.mind,
    host,
    input: ABSORB_INPUT,
    batch: BATCH,
    profileDigest: PROFILE,
    approve: () => true,
  });
  expect(outcome.kind).toBe("interrupted");
  if (outcome.kind === "interrupted") {
    expect(outcome.cause).toBe("failed");
    expect(outcome.written).toBe(false);
    expect(outcome.delivery).toBe("blocked");
    expect(outcome.message.length > 0).toBe(true);
    expectSanitized(outcome.message);
  }
  expect(host.cancels >= 1).toBe(true);
  expect(host.closed).toBe(true);
  expect(active.calls.absorbAnswers.length).toBe(1);
  const delivered = active.calls.absorbAnswers[0];
  if (delivered === undefined) throw new Error("no failure verdict was delivered");
  expect(delivered.callId).toBe(ABSORB_REQUEST.callId);
  expectFailedVerdict(delivered.verdict);
  expect(active.state.activeCallId).toBeNull();
}, 30_000);

test("a thrown answer error sends a failure verdict, surfaces uncertain and closes the host", async () => {
  let active: string | null = ABSORB_REQUEST.callId;
  const answers: AbsorbAnswerInput[] = [];
  const { mind, calls } = fakeMind({
    absorbPendingStep: () => ({ kind: "needs", request: ABSORB_REQUEST }),
    absorbPendingAnswer: (input) => {
      answers.push(input);
      if (!failedVerdict(input.verdict)) {
        throw refusal(
          "OUTCOME_UNCERTAIN",
          "uncertain /Users/private token=secret\n    at x",
          { reason: "OUTCOME_UNCERTAIN" },
        );
      }
      active = null;
      return {
        kind: "finished",
        result: null,
        error: refusal("INVALID_INPUT", "the reasoner run was cancelled", {
          reason: "REASONER_CANCELLED",
        }),
      };
    },
  });
  const host = scriptedHost({
    harness: "omp",
    answer: () => JSON.stringify(ABSORB_VERDICT),
  });
  const outcome: SelfLoopOutcome = await runSelfLoop({
    kind: "absorb_pending",
    mind,
    host,
    input: ABSORB_INPUT,
    batch: BATCH,
    profileDigest: PROFILE,
    approve: () => true,
  });
  expect(outcome.kind).toBe("refused");
  if (outcome.kind === "refused") {
    expect(outcome.cause).toBe("uncertain");
    expect(outcome.message).toBe(selfLoopCauseMessage("uncertain"));
    expectChinese(outcome.message);
    expectSanitized(outcome.message);
  }
  expect(outcome.kind === "finished").toBe(false);
  expect(host.cancels >= 1).toBe(true);
  expect(host.closed).toBe(true);
  expect(answers.length >= 2).toBe(true);
  expect(answers[0]).toEqual({
    callId: ABSORB_REQUEST.callId,
    verdict: ABSORB_VERDICT,
  });
  const last = answers[answers.length - 1];
  if (last === undefined) throw new Error("no failure verdict was delivered");
  expect(last.callId).toBe(ABSORB_REQUEST.callId);
  expectFailedVerdict(last.verdict);
  expect(active).toBeNull();
  expect(calls.absorbSteps.length).toBe(1);
  expectOnlyKind(calls, "absorb_pending");
}, 30_000);

test("a host.close reclaim failure is surfaced as refused reclaim_failed", async () => {
  const { mind } = fakeMind({
    absorbPendingStep: () => ({ kind: "needs", request: ABSORB_REQUEST }),
    absorbPendingAnswer: () => ({ kind: "finished", result: ABSORB_REPORT }),
  });
  const host = scriptedHost({
    harness: "omp",
    answer: () => JSON.stringify(ABSORB_VERDICT),
    closeError: new Error("invalid reclaim proof /Users/private token=secret"),
  });
  const outcome: SelfLoopOutcome = await runSelfLoop({
    kind: "absorb_pending",
    mind,
    host,
    input: ABSORB_INPUT,
    batch: BATCH,
    profileDigest: PROFILE,
    approve: () => true,
  });
  expect(host.closeAttempts).toBe(1);
  expect(outcome.kind).toBe("refused");
  if (outcome.kind === "refused") {
    expect(outcome.cause).toBe("reclaim_failed");
    expect(outcome.message).toBe(selfLoopCauseMessage("reclaim_failed"));
    expectChinese(outcome.message);
    expectSanitized(outcome.message);
  }
  expect(outcome.kind === "finished").toBe(false);
}, 30_000);
