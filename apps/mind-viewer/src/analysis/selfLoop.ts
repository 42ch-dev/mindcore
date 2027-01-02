// The analysis self-loop driver bridges one MindCore bridged absorb or
// consolidate run to one TurnHost: consent is bound to the host target before
// any step, the live target is revalidated before every send, refusals become
// calm typed causes, only the selected RunKind is ever called, and failures
// finish the active bridged call before closing the host.
import {
  MindcoreClient,
  type AbsorbAnswerInput,
  type AbsorbPendingInput,
  type AbsorbPendingReportView,
  type AbsorbPendingStep,
  type ConsolidateAnswerInput,
  type ConsolidateInput,
  type ConsolidateReportView,
  type ConsolidateStep,
  type ReasonerStepRequest,
  type RoleRequest,
} from "mindcore";

import { DestinationChanged, HubRefusal, type Delivery } from "../reasoning/hub";
import {
  bindConsent,
  sameBinding,
  type ConsentBinding,
  type ConsentTargetInput,
} from "./consent";
import { sanitizeDestination } from "./destination";
import {
  structuredShotTarget,
  type PureReasoningTarget,
  type StructuredShotTarget,
  type Tier,
} from "./tiers";
import { answerRequest, roleFailure, type TurnHost, type TurnResult } from "./turn";

export type SelfLoopKind = "absorb_pending" | "consolidate";

export type SelfLoopCause =
  | "run_in_progress"
  | "run_mismatch"
  | "read_only"
  | "not_authorized"
  | "invalid_request"
  | "reasoner_unavailable"
  | "uncertain"
  | "cancelled"
  | "timeout"
  | "destination_changed"
  | "upstream_changed"
  | "refused"
  | "reclaim_failed"
  | "failed";

export interface SelfLoopMind {
  absorbPendingStep(input: AbsorbPendingInput): Promise<AbsorbPendingStep>;
  absorbPendingAnswer(input: AbsorbAnswerInput): Promise<AbsorbPendingStep>;
  consolidateStep(input: ConsolidateInput): Promise<ConsolidateStep>;
  consolidateAnswer(input: ConsolidateAnswerInput): Promise<ConsolidateStep>;
}

export interface SelfLoopConsentRequest {
  kind: SelfLoopKind;
  subject: string;
  binding: ConsentBinding;
  sentence: string;
  limit: number;
}

export interface SelfLoopProvenance {
  harness: string | null;
  tier: Tier;
  model: string | null;
}

export type SelfLoopOutcome =
  | {
      kind: "finished";
      report: AbsorbPendingReportView | ConsolidateReportView;
      provenance: SelfLoopProvenance;
    }
  | { kind: "declined" }
  | {
      kind: "needs_consent";
      cause: "destination_changed" | "upstream_changed";
      message: string;
    }
  | {
      kind: "interrupted";
      cause: "timeout" | "failed";
      message: string;
      written: boolean;
      delivery: Delivery;
    }
  | { kind: "cancelled"; message: string; written: boolean }
  | { kind: "refused"; cause: SelfLoopCause; message: string };

export interface SelfLoopRunOptions {
  kind: SelfLoopKind;
  mind: SelfLoopMind;
  host: TurnHost;
  input: AbsorbPendingInput | ConsolidateInput;
  batch: string;
  profileDigest: string;
  approve: (request: SelfLoopConsentRequest) => boolean | Promise<boolean>;
  deadlineMs?: number;
  signal?: AbortSignal;
  onStep?: (info: { kind: SelfLoopKind; request: ReasonerStepRequest }) => void | Promise<void>;
}

type LoopStep = AbsorbPendingStep | ConsolidateStep;

type HostTarget =
  | { kind: "pure"; target: PureReasoningTarget }
  | { kind: "structured"; target: StructuredShotTarget }
  | { kind: "destination_changed"; code: "DESTINATION_CHANGED" | "UPSTREAM_CHANGED" }
  | { kind: "refused"; cause: SelfLoopCause };

const CAUSE_MESSAGES: Readonly<Record<SelfLoopCause, string>> = {
  run_in_progress: "这个 Mind 已有一轮推理正在进行，请等它结束后再试。",
  run_mismatch: "当前推理轮次与已有运行不一致，本次没有重试。",
  read_only: "当前的 Mind 处于只读状态，无法运行自循环。",
  not_authorized: "当前身份没有执行此操作的授权，请检查访问权限。",
  invalid_request: "本次请求未通过校验，请稍后重试。",
  reasoner_unavailable: "当前没有可用的推理服务，请稍后再试。",
  uncertain: "本轮推理结果尚未确认，请先查看已有内容，避免重复写入。",
  cancelled: "已取消本次运行，没有发送新的内容。",
  timeout: "推理请求等待超时，本次运行已中断。",
  destination_changed: "推理目的地已发生变化，请重新确认后再发送。",
  upstream_changed: "上游推理端点已发生变化，请重新确认后再发送。",
  refused: "本次请求被拒绝，没有发送任何内容。",
  reclaim_failed: "无法确认运行会话已正确回收，请检查当前状态后再试。",
  failed: "运行过程中出现错误，本次未完成。",
};

const CANCELLED_AFTER_WRITE_MESSAGE = "已取消本次运行；请求已经发出，已写入的结果以 Mind 当前内容为准。";

export function selfLoopCauseMessage(cause: SelfLoopCause): string {
  return CAUSE_MESSAGES[cause];
}

export function selfLoopConsentSentence(
  target: ConsentTargetInput,
  subject: { kind: SelfLoopKind; subject: string; limit: number },
): string {
  const action = subject.kind === "absorb_pending" ? "整理" : "巩固";
  const structured = structuredShotTarget(target);
  if (structured !== null) {
    const model = structured.model === null
      ? `${structured.harness} 的默认模型`
      : `${structured.model.provider === null ? "" : `${structured.model.provider} / `}${structured.model.modelId}`;
    return `同意后，将围绕「${subject.subject}」最多${action} ${subject.limit} 条记录，并通过 ${structured.harness} 以零工具权限模式（denyAll）和模型 ${model} 发送到由 ${structured.harness} 自身配置管理的上游端点。`;
  }
  if (target.tier === "structured_shot") {
    throw new Error("the structured-shot target is incomplete");
  }
  const api = typeof target.api === "string" && target.api.length > 0 ? ` / ${target.api}` : "";
  return `同意后，将围绕「${subject.subject}」最多${action} ${subject.limit} 条记录，并发送到 ${target.host} 上的 ${target.provider} / ${target.id}${api}（纯推理，8 步密封）。`;
}

function objectOf(value: unknown): Record<string, unknown> | null {
  return value !== null && typeof value === "object" && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : null;
}

function causeFromHubCode(code: string): SelfLoopCause {
  switch (code) {
    case "HOST_AUTH_UNAVAILABLE":
      return "not_authorized";
    case "DESTINATION_CHANGED":
      return "destination_changed";
    case "UPSTREAM_CHANGED":
      return "upstream_changed";
    case "TIMEOUT":
      return "timeout";
    case "INVALID_INPUT":
      return "invalid_request";
    default:
      return "failed";
  }
}

function causeFromError(error: unknown): SelfLoopCause {
  const refusal = MindcoreClient.parseRefusal(error);
  if (refusal !== null) {
    const code = refusal.code as string;
    const details = objectOf(refusal.details);
    const reason = typeof details?.reason === "string" ? details.reason : null;
    const kind = typeof details?.kind === "string" ? details.kind : null;
    if (reason === "READ_ONLY_SECONDARY" || code === "READ_ONLY_SECONDARY") return "read_only";
    if (code === "NOT_AUTHORIZED" || code === "GRANT_REVOKED") return "not_authorized";
    if (reason === "REASONER_RUN_MISMATCH") return "run_mismatch";
    if (reason === "REASONER_RUN_IN_PROGRESS") return "run_in_progress";
    if (code === "OUTCOME_UNCERTAIN" || reason === "OUTCOME_UNCERTAIN") return "uncertain";
    if (code === "INTERNAL_ERROR") {
      return kind === "reasoner_unavailable" ? "reasoner_unavailable" : "failed";
    }
    if (code === "INVALID_INPUT") return "invalid_request";
    return "failed";
  }
  if (error instanceof HubRefusal) return causeFromHubCode(error.code);
  return "failed";
}

function refused(cause: SelfLoopCause): SelfLoopOutcome {
  return { kind: "refused", cause, message: selfLoopCauseMessage(cause) };
}

function needsConsent(code: "DESTINATION_CHANGED" | "UPSTREAM_CHANGED"): SelfLoopOutcome {
  const cause = code === "UPSTREAM_CHANGED" ? "upstream_changed" : "destination_changed";
  return { kind: "needs_consent", cause, message: selfLoopCauseMessage(cause) };
}

async function readHostTarget(host: TurnHost): Promise<HostTarget> {
  if (host.structured !== undefined) {
    const target = structuredShotTarget(host.structured);
    return target === null
      ? { kind: "refused", cause: "invalid_request" }
      : { kind: "structured", target };
  }
  try {
    const safe = sanitizeDestination(await host.prepare());
    if (safe === null) return { kind: "refused", cause: "invalid_request" };
    const target: PureReasoningTarget = {
      tier: "pure_reasoning",
      ...(host.harness === undefined || host.harness.length === 0 ? {} : { harness: host.harness }),
      ...safe,
    };
    return { kind: "pure", target };
  } catch (error) {
    if (error instanceof DestinationChanged) {
      return {
        kind: "destination_changed",
        code: error.code === "UPSTREAM_CHANGED" ? "UPSTREAM_CHANGED" : "DESTINATION_CHANGED",
      };
    }
    if (error instanceof HubRefusal) {
      if (error.code === "DESTINATION_CHANGED" || error.code === "UPSTREAM_CHANGED") {
        return {
          kind: "destination_changed",
          code: error.code === "UPSTREAM_CHANGED" ? "UPSTREAM_CHANGED" : "DESTINATION_CHANGED",
        };
      }
      return { kind: "refused", cause: causeFromHubCode(error.code) };
    }
    return { kind: "refused", cause: "failed" };
  }
}

function subjectOf(
  kind: SelfLoopKind,
  input: AbsorbPendingInput | ConsolidateInput,
): { kind: SelfLoopKind; subject: string; limit: number } {
  if (kind === "absorb_pending") {
    const absorb = input as AbsorbPendingInput;
    return { kind, subject: absorb.subject, limit: absorb.maxCandidates ?? 32 };
  }
  const consolidate = input as ConsolidateInput;
  return { kind, subject: consolidate.subject, limit: consolidate.maxRecords ?? 32 };
}

function provenanceOf(target: PureReasoningTarget | StructuredShotTarget): SelfLoopProvenance {
  if (target.tier === "structured_shot") {
    return {
      harness: target.harness,
      tier: "structured_shot",
      model: target.model === null ? null : target.model.modelId,
    };
  }
  return { harness: target.harness ?? null, tier: "pure_reasoning", model: target.id };
}

async function callStep(
  mind: SelfLoopMind,
  kind: SelfLoopKind,
  input: AbsorbPendingInput | ConsolidateInput,
): Promise<LoopStep> {
  if (kind === "absorb_pending") return mind.absorbPendingStep(input as AbsorbPendingInput);
  return mind.consolidateStep(input as ConsolidateInput);
}

async function callAnswer(
  mind: SelfLoopMind,
  kind: SelfLoopKind,
  callId: string,
  verdict: unknown,
): Promise<LoopStep> {
  if (kind === "absorb_pending") {
    return mind.absorbPendingAnswer({ callId, verdict });
  }
  return mind.consolidateAnswer({ callId, verdict });
}

async function cancelHost(host: TurnHost): Promise<void> {
  try {
    await host.cancel?.();
  } catch {
    // Closing the host is the authoritative teardown.
  }
}

async function finishActiveRun(
  options: SelfLoopRunOptions,
  callId: string,
  cause: SelfLoopCause,
): Promise<void> {
  await cancelHost(options.host);
  try {
    await callAnswer(options.mind, options.kind, callId, roleFailure(selfLoopCauseMessage(cause)));
  } catch {
    // The active run is being discarded; host.close still validates reclaim.
  }
}

type AbortAnswer = { kind: "aborted"; written: boolean };

async function answerWithAbort(
  host: TurnHost,
  request: RoleRequest,
  deadlineMs: number | undefined,
  signal: AbortSignal | undefined,
): Promise<TurnResult | AbortAnswer> {
  if (signal === undefined) return answerRequest(host, request, deadlineMs);
  if (signal.aborted) return { kind: "aborted", written: false };
  let written = false;
  const cancel = host.cancel?.bind(host);
  const tracked: TurnHost = {
    ...(host.harness === undefined ? {} : { harness: host.harness }),
    ...(host.structured === undefined ? {} : { structured: host.structured }),
    prepare: () => host.prepare(),
    prompt: (frame, callId, onWritten) =>
      host.prompt(frame, callId, () => {
        written = true;
        onWritten?.();
      }),
    ...(cancel === undefined ? {} : { cancel: () => cancel() }),
    close: () => host.close(),
  };
  const { promise: aborted, resolve } = Promise.withResolvers<AbortAnswer>();
  const onAbort = () => resolve({ kind: "aborted", written });
  signal.addEventListener("abort", onAbort, { once: true });
  try {
    return await Promise.race([answerRequest(tracked, request, deadlineMs), aborted]);
  } finally {
    signal.removeEventListener("abort", onAbort);
  }
}

async function drive(options: SelfLoopRunOptions): Promise<SelfLoopOutcome> {
  const { kind, mind, host, batch, profileDigest } = options;
  const read = await readHostTarget(host);
  if (read.kind === "destination_changed") return needsConsent(read.code);
  if (read.kind === "refused") return refused(read.cause);
  const target = read.target;
  const binding = bindConsent(target, batch, profileDigest);
  const subject = subjectOf(kind, options.input);
  const accepted = await options.approve({
    kind,
    subject: subject.subject,
    binding,
    sentence: selfLoopConsentSentence(target, subject),
    limit: subject.limit,
  });
  if (!accepted) return { kind: "declined" };
  const provenance = provenanceOf(target);

  let step: LoopStep;
  try {
    step = await callStep(mind, kind, options.input);
  } catch (error) {
    return refused(causeFromError(error));
  }

  for (;;) {
    if (step.kind === "finished") {
      if (step.error != null) return refused(causeFromError(step.error));
      if (step.result == null) return refused("failed");
      return { kind: "finished", report: step.result, provenance };
    }
    const request = step.request;
    if (request == null) return refused("failed");

    if (options.onStep !== undefined) {
      try {
        await options.onStep({ kind, request });
      } catch {
        // A failed progress observer must not replay or abort this call.
      }
    }

    if (options.signal?.aborted) {
      await finishActiveRun(options, request.callId, "cancelled");
      return { kind: "cancelled", written: false, message: selfLoopCauseMessage("cancelled") };
    }

    const current = await readHostTarget(host);
    if (current.kind === "destination_changed") {
      const cause = current.code === "UPSTREAM_CHANGED" ? "upstream_changed" : "destination_changed";
      await finishActiveRun(options, request.callId, cause);
      return needsConsent(current.code);
    }
    if (current.kind === "refused") {
      await finishActiveRun(options, request.callId, current.cause);
      return refused(current.cause);
    }
    const currentBinding = bindConsent(current.target, binding.batchDigest, binding.profileDigest);
    if (!sameBinding(binding, currentBinding)) {
      await finishActiveRun(options, request.callId, "destination_changed");
      return needsConsent("DESTINATION_CHANGED");
    }

    const roleRequest: RoleRequest = {
      callId: request.callId,
      role: "extractor",
      systemPrompt: request.systemPrompt,
      outputSchema: request.outputSchema,
      payload: request.userPayload,
    };
    const answered = await answerWithAbort(host, roleRequest, options.deadlineMs, options.signal);

    if (answered.kind === "aborted") {
      await finishActiveRun(options, request.callId, "cancelled");
      return answered.written
        ? { kind: "cancelled", written: true, message: CANCELLED_AFTER_WRITE_MESSAGE }
        : { kind: "cancelled", written: false, message: selfLoopCauseMessage("cancelled") };
    }
    if (answered.kind !== "reply") {
      if (answered.kind === "destination_changed" || answered.kind === "upstream_changed") {
        await finishActiveRun(options, request.callId, causeFromHubCode(answered.code));
        return needsConsent(answered.code);
      }
      if (answered.kind === "refused") {
        const cause = causeFromHubCode(answered.code);
        await finishActiveRun(options, request.callId, cause);
        return refused(cause);
      }
      await finishActiveRun(options, request.callId, "failed");
      return refused("failed");
    }

    if (answered.reply.kind === "failed") {
      const cause: "timeout" | "failed" =
        answered.timedOut === true || answered.cause === "timeout" ? "timeout" : "failed";
      await finishActiveRun(options, request.callId, cause);
      return {
        kind: "interrupted",
        cause,
        message: selfLoopCauseMessage(cause),
        written: answered.written === true,
        delivery: answered.delivery,
      };
    }

    try {
      step = await callAnswer(mind, kind, request.callId, answered.reply.value);
    } catch (error) {
      const cause = causeFromError(error);
      if (MindcoreClient.parseRefusal(error) === null || cause === "uncertain") {
        await finishActiveRun(options, request.callId, cause);
      } else {
        await cancelHost(host);
      }
      return refused(cause);
    }
  }
}

export async function runSelfLoop(options: SelfLoopRunOptions): Promise<SelfLoopOutcome> {
  let outcome: SelfLoopOutcome;
  try {
    outcome = await drive(options);
  } catch (error) {
    outcome = refused(causeFromError(error));
  }
  try {
    await options.host.close();
  } catch {
    return refused("reclaim_failed");
  }
  return outcome;
}
