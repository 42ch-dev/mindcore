// State adapter for the pull-based MindCore self-loop: it opens a Mind handle
// under the caller's access mode, gates runs honestly before any host or
// MindCore bridged call, maps finished reports to honest summary counts with
// provenance, lists/dismisses durable escalations with calm sanitized refusals,
// and exposes a reactive controller for the Mind Viewer UI.
import { signal } from "nsh";
import { MindcoreClient } from "mindcore";
import type {
  AbsorbPendingInput,
  AbsorbPendingReportView,
  ConsolidateInput,
  ConsolidateReportView,
  ConsolidateTargetKind,
  MindEscalationView,
  ReasonerStepRequest,
} from "mindcore";

import { digestOf } from "../analysis/consent";
import {
  runSelfLoop,
  type SelfLoopConsentRequest,
  type SelfLoopKind,
  type SelfLoopOutcome,
} from "../analysis/selfLoop";
import type { Tier } from "../analysis/tiers";
import type { TurnHost } from "../analysis/turn";
import { loadEmbedderConfig } from "./embedder";
import { normalizeAccessMode, type AccessMode } from "./minds";
import { withMindHandle, type ReadingAccess } from "./reading";

export type SelfLoopRunOutcome =
  | "finished"
  | "declined"
  | "needs_consent"
  | "interrupted"
  | "cancelled"
  | "refused";

export interface SelfLoopRunSummary {
  kind: SelfLoopKind;
  promoted: number;
  updated: number;
  fragmented: number;
  dropped: number;
  escalated: number;
  skipped: number;
  harness: string | null;
  tier: Tier | null;
  model: string | null;
  embedderEnabled: boolean;
  outcome: SelfLoopRunOutcome;
  reason: string | null;
  hasMore: boolean;
  nextCursor: string | null;
}

export interface SelfLoopRunBaseOptions {
  mindId: string;
  subject: string;
  access?: ReadingAccess;
  host: TurnHost;
  approve: (request: SelfLoopConsentRequest) => boolean | Promise<boolean>;
  context?: string | null;
  idempotencyKey?: string;
  signal?: AbortSignal;
  deadlineMs?: number;
  embedderEnabled?: boolean;
  onStep?: (info: { kind: SelfLoopKind; request: ReasonerStepRequest }) => void | Promise<void>;
}

export interface AbsorbPendingRunOptions extends SelfLoopRunBaseOptions {
  maxCandidates?: number;
  cursor?: string | null;
  skipEscalated?: boolean;
}

export interface ConsolidateRunOptions extends SelfLoopRunBaseOptions {
  maxRecords?: number;
  target?: ConsolidateTargetKind | null;
  cursor?: string | null;
}

export interface EscalationLoad {
  items: MindEscalationView[];
  restricted: boolean;
  outcome: "ok" | "refused";
  reason: string | null;
}

export interface DismissResult {
  outcome: "dismissed" | "refused";
  reason: string | null;
}

export interface SelfLoopAccess {
  mode: AccessMode;
  canRun: boolean;
  canDismiss: boolean;
  canList: boolean;
  note: string | null;
}

export interface SelfLoopControllerState {
  escalations: MindEscalationView[];
  restricted: boolean;
  running: boolean;
  lastSummary: SelfLoopRunSummary | null;
  error: string | null;
}

export interface SelfLoopController {
  state(): SelfLoopControllerState;
  loadEscalations(mindId: string): Promise<EscalationLoad>;
  dismissEscalation(mindId: string, escalationId: string): Promise<DismissResult>;
  runAbsorbPending(options: Omit<AbsorbPendingRunOptions, "access">): Promise<SelfLoopRunSummary>;
  runConsolidate(options: Omit<ConsolidateRunOptions, "access">): Promise<SelfLoopRunSummary>;
}

/** Restrained neutral Chinese copy shared by the self-loop UI and status lines. */
export const SELF_LOOP_COPY = {
  absorbAction: "自动晋升待审候选",
  consolidateAction: "整合沉淀",
  escalationTitle: "需人工裁决",
  dismissAction: "忽略",
  approveAction: "同意并开始",
  cancelAction: "取消",
  runSharedSqliteRefused: "共享 SQLite 模式下暂时不能运行自循环；请先获取写入权限后再试。",
  runReadOnlyRefused: "只读模式下不能运行自循环；请先获取写入权限后再试。",
  dismissReadOnlyRefused: "只读模式下不能忽略需人工裁决项。",
  listNotAuthorized: "当前身份无权查看需人工裁决项，请检查访问权限后再试。",
  listFailed: "现在无法读取需人工裁决项，请再试一次。",
  dismissNotAuthorized: "当前身份无权忽略这项需人工裁决，请检查访问权限后再试。",
  dismissFailed: "现在无法忽略这项需人工裁决，请再试一次。",
  sharedSqliteNote: "共享 SQLite 模式下暂时不能运行自循环；仍可查看和忽略需人工裁决项，获取写入权限后再运行。",
  readOnlyNote: "只读模式下不能运行自循环，也不能忽略需人工裁决项；仍可查看需人工裁决项。",
  refused: "本次运行未能开始，请检查当前访问权限后再试。",
  completed: "已完成",
  stopped: "已结束",
  summaryPrefix: "本次自循环结果：",
} as const;

const OUTCOME_BADGES: Readonly<Record<SelfLoopRunOutcome, string>> = {
  finished: "已完成",
  declined: "已取消",
  needs_consent: "需要重新确认",
  interrupted: "已中断",
  cancelled: "已取消",
  refused: "未开始",
};

/** The honest Option 2a gate for self-loop runs, escalation list and dismissal. */
export function selfLoopAccess(mode: AccessMode): SelfLoopAccess {
  if (mode === "read_write") {
    return { mode, canRun: true, canDismiss: true, canList: true, note: null };
  }
  if (mode === "shared_sqlite") {
    return {
      mode,
      canRun: false,
      canDismiss: true,
      canList: true,
      note: SELF_LOOP_COPY.sharedSqliteNote,
    };
  }
  return {
    mode,
    canRun: false,
    canDismiss: false,
    canList: true,
    note: SELF_LOOP_COPY.readOnlyNote,
  };
}

let keySequence = 0;

function nextIdempotencyKey(): string {
  keySequence += 1;
  return `viewer-self-loop-${Date.now().toString(36)}-${keySequence.toString(36)}-${
    Math.random().toString(36).slice(2, 8)
  }`;
}

async function resolveEmbedderEnabled(explicit: boolean | undefined): Promise<boolean> {
  if (explicit !== undefined) return explicit;
  try {
    return (await loadEmbedderConfig()).enabled;
  } catch {
    return false;
  }
}

async function closeHostQuietly(host: TurnHost): Promise<void> {
  try {
    await host.close();
  } catch {
    // A host that never started has no reclaim proof to surface.
  }
}

function hostProvenance(host: TurnHost): {
  harness: string | null;
  tier: Tier | null;
  model: string | null;
} {
  if (host.structured !== undefined) {
    return {
      harness: host.structured.harness,
      tier: "structured_shot",
      model: host.structured.model?.modelId ?? null,
    };
  }
  const harness = typeof host.harness === "string" && host.harness.length > 0 ? host.harness : null;
  return { harness, tier: harness === null ? null : "pure_reasoning", model: null };
}

function refusedSummary(
  kind: SelfLoopKind,
  host: TurnHost,
  embedderEnabled: boolean,
  reason: string,
): SelfLoopRunSummary {
  return {
    kind,
    promoted: 0,
    updated: 0,
    fragmented: 0,
    dropped: 0,
    escalated: 0,
    skipped: 0,
    ...hostProvenance(host),
    embedderEnabled,
    outcome: "refused",
    reason,
    hasMore: false,
    nextCursor: null,
  };
}

function runRefusedReason(mode: AccessMode): string {
  if (mode === "shared_sqlite") return SELF_LOOP_COPY.runSharedSqliteRefused;
  if (mode === "read_only") return SELF_LOOP_COPY.runReadOnlyRefused;
  return SELF_LOOP_COPY.refused;
}

function buildInput(
  kind: SelfLoopKind,
  options: SelfLoopRunBaseOptions,
  idempotencyKey: string,
): AbsorbPendingInput | ConsolidateInput {
  const context = options.context ?? null;
  if (kind === "absorb_pending") {
    const absorb = options as AbsorbPendingRunOptions;
    return {
      idempotencyKey,
      subject: absorb.subject,
      ...(context === null ? {} : { context }),
      ...(absorb.maxCandidates === undefined ? {} : { maxCandidates: absorb.maxCandidates }),
      ...(absorb.cursor == null ? {} : { cursor: absorb.cursor }),
      ...(absorb.skipEscalated === undefined ? {} : { skipEscalated: absorb.skipEscalated }),
    };
  }
  const consolidate = options as ConsolidateRunOptions;
  return {
    idempotencyKey,
    subject: consolidate.subject,
    ...(context === null ? {} : { context }),
    ...(consolidate.maxRecords === undefined ? {} : { maxRecords: consolidate.maxRecords }),
    ...(consolidate.target == null ? {} : { target: consolidate.target }),
    ...(consolidate.cursor == null ? {} : { cursor: consolidate.cursor }),
  };
}

function summarize(
  kind: SelfLoopKind,
  host: TurnHost,
  outcome: SelfLoopOutcome,
  embedderEnabled: boolean,
): SelfLoopRunSummary {
  const base = {
    kind,
    promoted: 0,
    updated: 0,
    fragmented: 0,
    dropped: 0,
    escalated: 0,
    skipped: 0,
    embedderEnabled,
    hasMore: false,
    nextCursor: null as string | null,
  };
  if (outcome.kind === "finished") {
    const { harness, tier, model } = outcome.provenance;
    if (kind === "absorb_pending") {
      const report = outcome.report as AbsorbPendingReportView;
      // updated stays 0: the bridge view does not distinguish promote from update.
      let promoted = 0;
      let fragmented = 0;
      let dropped = 0;
      let escalated = 0;
      let skipped = 0;
      for (const item of report.items) {
        if (item.escalation != null) {
          escalated += 1;
        } else if (item.outcome.state === "settled") {
          // A fragment settlement produces multiple recordIds; promote/update produce one.
          if (item.outcome.recordIds.length > 1) {
            fragmented += 1;
          } else {
            promoted += 1;
          }
        } else if (item.outcome.state === "dropped") {
          dropped += 1;
        } else if (item.outcome.state === "pending") {
          skipped += 1;
        }
      }
      return {
        ...base,
        promoted,
        fragmented,
        dropped,
        escalated,
        skipped,
        harness,
        tier,
        model,
        outcome: "finished",
        reason: null,
        hasMore: report.hasMore === true,
        nextCursor: report.nextCursor ?? null,
      };
    }
    const report = outcome.report as ConsolidateReportView;
    let promoted = 0;
    let updated = 0;
    let escalated = 0;
    let skipped = 0;
    for (const item of report.items) {
      if (item.kind === "knowledge_distilled" || item.kind === "cognition_appended") {
        promoted += 1;
      } else if (item.kind === "knowledge_superseded") {
        updated += 1;
      } else if (item.kind === "escalated") {
        escalated += 1;
      } else if (item.kind === "no_change") {
        skipped += 1;
      }
    }
    return {
      ...base,
      promoted,
      updated,
      escalated,
      skipped,
      harness,
      tier,
      model,
      outcome: "finished",
      reason: null,
      hasMore: report.hasMore === true,
      nextCursor: report.nextCursor ?? null,
    };
  }
  const observed = hostProvenance(host);
  if (outcome.kind === "declined") {
    return { ...base, ...observed, outcome: "declined", reason: null };
  }
  const outcomeKind: SelfLoopRunOutcome = outcome.kind;
  return { ...base, ...observed, outcome: outcomeKind, reason: outcome.message };
}

async function runLoop(
  kind: SelfLoopKind,
  options: SelfLoopRunBaseOptions,
): Promise<SelfLoopRunSummary> {
  const embedderEnabled = await resolveEmbedderEnabled(options.embedderEnabled);
  try {
    return await withMindHandle(
      options.mindId,
      async (handle, client): Promise<SelfLoopRunSummary> => {
        const mode = normalizeAccessMode(client.accessMode());
        if (!selfLoopAccess(mode).canRun) {
          await closeHostQuietly(options.host);
          return refusedSummary(kind, options.host, embedderEnabled, runRefusedReason(mode));
        }
        const idempotencyKey = options.idempotencyKey ?? nextIdempotencyKey();
        const input = buildInput(kind, options, idempotencyKey);
        const batch = digestOf([
          "self-loop",
          kind,
          options.mindId,
          options.subject,
          JSON.stringify(input),
        ]);
        const profileDigest = digestOf([
          "self-loop-profile",
          kind,
          options.mindId,
          options.subject,
          options.context ?? "",
        ]);
        const outcome = await runSelfLoop({
          kind,
          mind: handle,
          host: options.host,
          input,
          batch,
          profileDigest,
          approve: options.approve,
          ...(options.deadlineMs === undefined ? {} : { deadlineMs: options.deadlineMs }),
          ...(options.signal === undefined ? {} : { signal: options.signal }),
          ...(options.onStep === undefined ? {} : { onStep: options.onStep }),
        });
        return summarize(kind, options.host, outcome, embedderEnabled);
      },
      options.access ?? {},
    );
  } catch {
    await closeHostQuietly(options.host);
    return refusedSummary(kind, options.host, embedderEnabled, SELF_LOOP_COPY.refused);
  }
}

/** Runs one bounded absorb sweep over pending candidates and returns honest counts. */
export function runAbsorbPending(options: AbsorbPendingRunOptions): Promise<SelfLoopRunSummary> {
  return runLoop("absorb_pending", options);
}

/** Runs one bounded consolidation over live Memory records and returns honest counts. */
export function runConsolidate(options: ConsolidateRunOptions): Promise<SelfLoopRunSummary> {
  return runLoop("consolidate", options);
}

function refusalCode(error: unknown): string | null {
  const parsed = MindcoreClient.parseRefusal(error);
  if (parsed !== null) return typeof parsed.code === "string" ? parsed.code : null;
  if (error !== null && typeof error === "object" && "code" in error) {
    const code: unknown = error.code;
    return typeof code === "string" ? code : null;
  }
  return null;
}

function isNotAuthorizedRefusal(error: unknown): boolean {
  const code = refusalCode(error);
  return code === "NOT_AUTHORIZED" || code === "GRANT_REVOKED";
}

/** Lists durable escalations for `mindId`; withdrawals and refusals stay calm and structured. */
export async function loadEscalations(
  mindId: string,
  access: ReadingAccess = {},
): Promise<EscalationLoad> {
  try {
    return await withMindHandle(
      mindId,
      async (handle): Promise<EscalationLoad> => {
        try {
          const items = await handle.listEscalations();
          return { items, restricted: false, outcome: "ok", reason: null };
        } catch (error) {
          if (isNotAuthorizedRefusal(error)) {
            return {
              items: [],
              restricted: true,
              outcome: "refused",
              reason: SELF_LOOP_COPY.listNotAuthorized,
            };
          }
          return {
            items: [],
            restricted: false,
            outcome: "refused",
            reason: SELF_LOOP_COPY.listFailed,
          };
        }
      },
      access,
    );
  } catch (error) {
    return {
      items: [],
      restricted: isNotAuthorizedRefusal(error),
      outcome: "refused",
      reason: isNotAuthorizedRefusal(error)
        ? SELF_LOOP_COPY.listNotAuthorized
        : SELF_LOOP_COPY.listFailed,
    };
  }
}

/** Settled writes and reviews use the journal-less runner when the client would journal. */
function settleAccess(access: ReadingAccess): ReadingAccess {
  const review = access.useClient?.review;
  if (!review) return access;
  const client = access.client;
  if (!client) return { useClient: review };
  return normalizeAccessMode(client.accessMode()) === "shared_sqlite"
    ? { useClient: review }
    : access;
}

/** Dismisses one durable escalation; refusals become calm structured results. */
export async function dismissEscalation(
  mindId: string,
  escalationId: string,
  access: ReadingAccess = {},
): Promise<DismissResult> {
  try {
    return await withMindHandle(
      mindId,
      async (handle, client): Promise<DismissResult> => {
        const mode = normalizeAccessMode(client.accessMode());
        if (!selfLoopAccess(mode).canDismiss) {
          return { outcome: "refused", reason: SELF_LOOP_COPY.dismissReadOnlyRefused };
        }
        try {
          await handle.dismissEscalation(escalationId);
          return { outcome: "dismissed", reason: null };
        } catch (error) {
          return {
            outcome: "refused",
            reason: isNotAuthorizedRefusal(error)
              ? SELF_LOOP_COPY.dismissNotAuthorized
              : SELF_LOOP_COPY.dismissFailed,
          };
        }
      },
      settleAccess(access),
    );
  } catch (error) {
    return {
      outcome: "refused",
      reason: isNotAuthorizedRefusal(error)
        ? SELF_LOOP_COPY.dismissNotAuthorized
        : SELF_LOOP_COPY.dismissFailed,
    };
  }
}

/** One restrained Chinese badge naming the honest counts and outcome of a run summary. */
export function selfLoopSummaryBadge(summary: SelfLoopRunSummary): string {
  return `晋升 ${summary.promoted} · 更新 ${summary.updated} · 碎片化 ${summary.fragmented} · 丢弃 ${summary.dropped} · 升级 ${summary.escalated} · 跳过 ${summary.skipped} · ${OUTCOME_BADGES[summary.outcome]}`;
}

/** Reactive controller around the self-loop state operations for one access scope. */
export function createSelfLoopController(access?: ReadingAccess): SelfLoopController {
  const stateSignal = signal<SelfLoopControllerState>({
    escalations: [],
    restricted: false,
    running: false,
    lastSummary: null,
    error: null,
  });

  function patch(next: Partial<SelfLoopControllerState>): void {
    stateSignal.set({ ...stateSignal(), ...next });
  }

  async function load(mindId: string): Promise<EscalationLoad> {
    const loaded = await loadEscalations(mindId, access);
    patch({
      escalations: loaded.items,
      restricted: loaded.restricted,
      error: loaded.outcome === "ok" ? null : loaded.reason,
    });
    return loaded;
  }

  async function dismiss(mindId: string, escalationId: string): Promise<DismissResult> {
    const result = await dismissEscalation(mindId, escalationId, access);
    if (result.outcome === "dismissed") {
      patch({
        escalations: stateSignal().escalations.filter((item) => item.escalationId !== escalationId),
        error: null,
      });
    } else {
      patch({ error: result.reason });
    }
    return result;
  }

  async function runControlled<T extends SelfLoopRunBaseOptions>(
    kind: SelfLoopKind,
    options: T,
    invoke: (resolved: T & { access?: ReadingAccess }) => Promise<SelfLoopRunSummary>,
  ): Promise<SelfLoopRunSummary> {
    patch({ running: true, error: null });
    try {
      const summary = await invoke({
        ...options,
        ...(access === undefined ? {} : { access }),
      });
      patch({
        running: false,
        lastSummary: summary,
        error: summary.outcome === "finished" ? null : summary.reason,
      });
      return summary;
    } catch {
      const fallback = refusedSummary(
        kind,
        options.host,
        options.embedderEnabled ?? false,
        SELF_LOOP_COPY.refused,
      );
      await closeHostQuietly(options.host);
      patch({ running: false, lastSummary: fallback, error: SELF_LOOP_COPY.refused });
      return fallback;
    }
  }

  return {
    state: () => stateSignal(),
    loadEscalations: load,
    dismissEscalation: dismiss,
    runAbsorbPending: (options) =>
      runControlled("absorb_pending", options, runAbsorbPending),
    runConsolidate: (options) =>
      runControlled("consolidate", options, runConsolidate),
  };
}
