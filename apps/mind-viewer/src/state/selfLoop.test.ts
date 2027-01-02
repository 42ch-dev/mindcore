// CP-2 black-box integration tests for the state self-loop module: real
// MindcoreClient runs over isolated authority roots, scripted TurnHosts, honest
// summary counts, durable escalations, access-mode gating, clean refusals and
// the reactive controller.
import { expect, test } from "nsh/test";
import { MindcoreClient } from "mindcore";
import type { MindEscalationView, MindHandle } from "mindcore";

import type { SelfLoopConsentRequest } from "../analysis/selfLoop";
import type { StructuredShotTarget } from "../analysis/tiers";
import type { TurnHost } from "../analysis/turn";
import type { HostTurn, ResolvedDestination, RoleFrameRequest } from "../reasoning/hub";
import type { AccessMode } from "./minds";
import {
  SELF_LOOP_COPY,
  createSelfLoopController,
  dismissEscalation,
  loadEscalations,
  runAbsorbPending,
  runConsolidate,
  selfLoopAccess,
  selfLoopSummaryBadge,
  type AbsorbPendingRunOptions,
  type ConsolidateRunOptions,
  type SelfLoopAccess,
  type SelfLoopController,
  type SelfLoopRunBaseOptions,
  type SelfLoopRunOutcome,
  type SelfLoopRunSummary,
} from "./selfLoop";

const ROOT = `.nsh/mind-viewer-selfloop-test-${Date.now()}-${crypto.randomUUID()}`;
const TENANT = "local";
const PRINCIPAL = "local_viewer";
const SUBJECT = "subject_one";

const DESTINATION: ResolvedDestination = {
  provider: "loopback",
  modelId: "synthetic-model",
  api: "openai-completions",
  baseUrl: "https://first.invalid/v1",
};

const STRUCTURED_TARGET: StructuredShotTarget = {
  tier: "structured_shot",
  harness: "codex",
  model: { provider: "loopback", modelId: "synthetic-model" },
  permissionMode: "denyAll",
};

const PROMOTE_VERDICT = { action: "promote", evidence_ids: [] as string[] };
const FRAGMENT_VERDICT = {
  action: "fragment",
  fragments: [
    { kind: "fact", text: "silver birch bark is medicinal" },
    { kind: "fact", text: "silver birch leaves are astringent" },
  ],
  evidence_ids: [] as string[],
};
const ESCALATE_VERDICT = {
  action: "escalate",
  rationale: "需要人工确认",
  evidence_ids: [] as string[],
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
  "DESTINATION_CHANGED",
  "UPSTREAM_CHANGED",
  "/Users/",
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

function expectCalmReason(reason: string | null | undefined): void {
  expect(typeof reason).toBe("string");
  const text = typeof reason === "string" ? reason : "";
  expect(text.length > 0).toBe(true);
  expectChinese(text);
  expectSanitized(text);
}

function expectOptionalCalmReason(reason: string | null | undefined): void {
  if (reason === null || reason === undefined) return;
  expectCalmReason(reason);
}

function freshRoot(): string {
  return `${ROOT}/${crypto.randomUUID()}`;
}

function owner(root: string) {
  return {
    authorityRoot: root,
    tenant: TENANT,
    principalId: PRINCIPAL,
    journalDir: `${root}/tenants/${TENANT}`,
  };
}

/** One capture/absorb body, anchored as a served caller sends it. */
function captureBody(key: string, text: string) {
  return {
    idempotencyKey: key,
    subject: SUBJECT,
    text,
    extensions: {
      mindcore: {
        source_id: `docs/${key}`,
        quote_span: { start: 0, end: text.length },
      },
    },
  };
}

function distillVerdict(recordId: string) {
  return {
    items: [
      {
        action: "distill_knowledge",
        canonical_name: "Silver birch",
        summary: "silver birch bark is medicinal",
        entry_type: "fact",
        cited_record_ids: [recordId],
      },
    ],
  };
}

interface ScriptedHost extends TurnHost {
  readonly frames: RoleFrameRequest[];
  readonly prepares: number;
  readonly closed: boolean;
}

interface HostScript {
  readonly harness?: string;
  readonly structured?: StructuredShotTarget;
  readonly answer: (request: RoleFrameRequest) => string;
}

/** A host that never spawns anything: it records frames and answers the script. */
function scriptedHost(script: HostScript): ScriptedHost {
  const frames: RoleFrameRequest[] = [];
  let prepares = 0;
  let closed = false;
  return {
    frames,
    ...(script.harness === undefined ? {} : { harness: script.harness }),
    ...(script.structured === undefined ? {} : { structured: script.structured }),
    get prepares() {
      return prepares;
    },
    get closed() {
      return closed;
    },
    async prepare(): Promise<ResolvedDestination> {
      prepares += 1;
      if (script.structured !== undefined) {
        throw new Error("a Tier 2 structured host must not prepare");
      }
      return { ...DESTINATION };
    },
    async prompt(request: RoleFrameRequest): Promise<HostTurn> {
      frames.push(request);
      return {
        text: script.answer(request),
        delivery: "sent",
        stopReason: "end_turn",
        frames: [],
      };
    },
    async close(): Promise<void> {
      closed = true;
    },
  };
}

async function seedMemoryRecord(handle: MindHandle, key: string, text: string): Promise<string> {
  const captured = await handle.capture(captureBody(key, text));
  const candidateId = captured.candidateIds[0];
  if (!candidateId) throw new Error("expected a captured candidate");
  const reviewed = await handle.review({
    idempotencyKey: `review-${key}`,
    candidateId,
    decision: { action: "promote" },
  });
  const recordId = reviewed.recordIds[0];
  if (!recordId) throw new Error("expected a promoted record");
  return recordId;
}

/** One pending candidate escalated directly through the real bridged sweep. */
async function seedAbsorbEscalation(
  handle: MindHandle,
  key: string,
): Promise<{ escalationId: string; candidateId: string }> {
  const absorbed = await handle.absorb(captureBody(`${key}-absorb`, "hazel bark"));
  const outcome = absorbed.outcomes[0];
  const candidateId = outcome?.candidateId ?? "";
  if (!outcome || outcome.state !== "pending" || candidateId.length === 0) {
    throw new Error("expected a pending candidate");
  }
  const step = await handle.absorbPendingStep({
    idempotencyKey: key,
    subject: SUBJECT,
    maxCandidates: 1,
  });
  expect(step.kind).toBe("needs");
  const request = step.request;
  if (!request) throw new Error("expected a reasoner request");
  const finished = await handle.absorbPendingAnswer({
    callId: request.callId,
    verdict: ESCALATE_VERDICT,
  });
  expect(finished.kind).toBe("finished");
  const listed = await handle.listEscalations();
  const found = listed.find((item) => item.kind === "absorb" && item.candidateId === candidateId);
  if (!found) throw new Error("expected the absorb escalation");
  return { escalationId: found.escalationId, candidateId };
}

function fakeHandle(methods: Record<string, unknown>): MindHandle {
  return { close: () => {}, ...methods } as unknown as MindHandle;
}

function fakeClient(mode: AccessMode, open: () => MindHandle): MindcoreClient {
  return {
    accessMode: () => mode,
    openMind: async (_mindId: string) => open(),
    principalId: PRINCIPAL,
    tenant: TENANT,
    isClosed: false,
  } as unknown as MindcoreClient;
}

function refusalError(code: string, message: string): Error {
  const error = new Error(message) as Error & { code: string; details?: unknown };
  error.code = code;
  error.details = { reason: code };
  return error;
}

function escalationView(id: string): MindEscalationView {
  return {
    escalationId: id,
    kind: "absorb",
    subjectId: SUBJECT,
    candidateId: "cand_shared_1",
    candidateRevision: 1,
    rationale: "需要人工确认",
    citedIds: [],
    proposedDraft: null,
  };
}

test("real read_write runAbsorbPending settles one pending candidate with honest provenance", async () => {
  const client = await MindcoreClient.open(owner(freshRoot()));
  let handle: MindHandle | null = null;
  try {
    expect(client.accessMode()).toBe("read_write");
    const mind = await client.createMind({ displayName: "SelfLoop absorb" });
    const mindId = mind.id;
    handle = await client.openMind(mindId);
    await handle.ensureSubject({ subjectId: SUBJECT });

    const absorbed = await handle.absorb(captureBody("absorb-pending-1", "silver birch bark is medicinal"));
    expect(absorbed.outcomes.length).toBe(1);
    expect(absorbed.outcomes[0]?.state).toBe("pending");
    const candidateId = absorbed.outcomes[0]?.candidateId ?? "";
    expect(candidateId.length > 0).toBe(true);

    const consents: SelfLoopConsentRequest[] = [];
    const host = scriptedHost({ harness: "omp", answer: () => JSON.stringify(PROMOTE_VERDICT) });
    const base: SelfLoopRunBaseOptions = {
      mindId,
      subject: SUBJECT,
      access: { client },
      host,
      approve: (request: SelfLoopConsentRequest) => {
        consents.push(request);
        return true;
      },
      idempotencyKey: "selfloop-absorb-run-1",
    };
    const options: AbsorbPendingRunOptions = { ...base, maxCandidates: 4 };
    const summary: SelfLoopRunSummary = await runAbsorbPending(options);

    expect(consents.length).toBe(1);
    const consent = consents[0];
    if (!consent) throw new Error("expected a consent request");
    expect(consent.kind).toBe("absorb_pending");
    expect(consent.subject).toBe(SUBJECT);
    expect(consent.limit).toBe(4);
    expect(consent.binding.tier).toBe("pure_reasoning");
    expect(consent.binding.batchDigest.length > 0).toBe(true);
    expect(consent.binding.profileDigest.length > 0).toBe(true);
    expectChinese(consent.sentence);
    expectSanitized(consent.sentence);
    expect(host.frames.length >= 1).toBe(true);
    expect(host.closed).toBe(true);

    expect(summary.kind).toBe("absorb_pending");
    const outcome: SelfLoopRunOutcome = summary.outcome;
    expect(outcome).toBe("finished");
    expect(summary.promoted).toBe(1);
    expect(summary.updated).toBe(0);
    expect(summary.fragmented).toBe(0);
    expect(summary.dropped).toBe(0);
    expect(summary.escalated).toBe(0);
    expect(summary.skipped).toBe(0);
    expect(summary.tier).toBe("pure_reasoning");
    expect(typeof summary.harness === "string" && summary.harness.length > 0).toBe(true);
    expect(typeof summary.model === "string" && summary.model.length > 0).toBe(true);
    expect(summary.embedderEnabled).toBe(false);
    expect(summary.hasMore).toBe(false);
    expect(summary.nextCursor ?? null).toBeNull();

    const pendingAfter = await handle.listCandidates({
      subjectId: SUBJECT,
      status: "pending",
      limit: 100,
    });
    expect(pendingAfter.candidates.some((item) => item.candidateId === candidateId)).toBe(false);
    const records = await handle.recordsList({ subjectId: SUBJECT, limit: 100 });
    expect(records.records.length > 0).toBe(true);
  } finally {
    handle?.close();
    await client.close();
  }
}, 120_000);

test("real read_write runAbsorbPending counts a fragment settlement as fragmented", async () => {
  const client = await MindcoreClient.open(owner(freshRoot()));
  let handle: MindHandle | null = null;
  try {
    const mind = await client.createMind({ displayName: "SelfLoop fragment" });
    const mindId = mind.id;
    handle = await client.openMind(mindId);
    await handle.ensureSubject({ subjectId: SUBJECT });

    const absorbed = await handle.absorb(
      captureBody("fragment-pending-1", "silver birch bark and leaves"),
    );
    expect(absorbed.outcomes[0]?.state).toBe("pending");

    const host = scriptedHost({
      harness: "omp",
      answer: () => JSON.stringify(FRAGMENT_VERDICT),
    });
    const summary: SelfLoopRunSummary = await runAbsorbPending({
      mindId,
      subject: SUBJECT,
      access: { client },
      host,
      approve: () => true,
      idempotencyKey: "selfloop-fragment-run-1",
      maxCandidates: 1,
    });

    expect(summary.kind).toBe("absorb_pending");
    expect(summary.outcome).toBe("finished");
    expect(summary.fragmented).toBe(1);
    expect(summary.promoted).toBe(0);
    expect(summary.updated).toBe(0);
    expect(summary.escalated).toBe(0);
    expect(summary.skipped).toBe(0);
    expect(host.closed).toBe(true);

    const records = await handle.recordsList({ subjectId: SUBJECT, limit: 100 });
    expect(records.records.length >= 2).toBe(true);
  } finally {
    handle?.close();
    await client.close();
  }
}, 120_000);

test("real read_write runConsolidate distills Memory through a Tier 1 host while Tier 2 fails honestly", async () => {
  const client = await MindcoreClient.open(owner(freshRoot()));
  let handle: MindHandle | null = null;
  try {
    const mind = await client.createMind({ displayName: "SelfLoop consolidate" });
    const mindId = mind.id;
    handle = await client.openMind(mindId);
    await handle.ensureSubject({ subjectId: SUBJECT });
    const recordId = await seedMemoryRecord(handle, "consolidate-seed-1", "silver birch bark");

    const consents: SelfLoopConsentRequest[] = [];
    const host = scriptedHost({
      harness: "omp",
      answer: () => JSON.stringify(distillVerdict(recordId)),
    });
    const options: ConsolidateRunOptions = {
      mindId,
      subject: SUBJECT,
      access: { client },
      host,
      approve: (request: SelfLoopConsentRequest) => {
        consents.push(request);
        return true;
      },
      idempotencyKey: "selfloop-consolidate-run-1",
      maxRecords: 8,
      target: "both",
    };
    const summary: SelfLoopRunSummary = await runConsolidate(options);

    expect(host.prepares >= 1).toBe(true);
    expect(host.frames.length >= 1).toBe(true);
    expect(host.closed).toBe(true);
    expect(consents.length).toBe(1);
    const consent = consents[0];
    if (!consent) throw new Error("expected a consent request");
    expect(consent.kind).toBe("consolidate");
    expect(consent.subject).toBe(SUBJECT);
    expect(consent.limit).toBe(8);
    expect(consent.binding.tier).toBe("pure_reasoning");
    expectChinese(consent.sentence);
    expectSanitized(consent.sentence);

    expect(summary.kind).toBe("consolidate");
    expect(summary.outcome).toBe("finished");
    expect(summary.promoted).toBe(1);
    expect(summary.updated).toBe(0);
    expect(summary.fragmented).toBe(0);
    expect(summary.dropped).toBe(0);
    expect(summary.escalated).toBe(0);
    expect(summary.skipped).toBe(0);
    expect(summary.tier).toBe("pure_reasoning");
    expect(summary.harness).toBe("omp");
    expect(summary.model).toBe("synthetic-model");
    expect(summary.hasMore).toBe(false);

    const page = await handle.knowledgeListPage({ limit: 100 });
    const entry = page.entries.find(
      (item) =>
        item.canonicalName.toLowerCase() === "silver birch" &&
        JSON.stringify(item.body ?? "").toLowerCase().includes("silver birch bark is medicinal"),
    );
    expect(entry !== undefined).toBe(true);
    const knowledgeBefore = page.entries.map((item) => item.entryId);

    const tier2Host = scriptedHost({
      structured: STRUCTURED_TARGET,
      answer: () => JSON.stringify(distillVerdict(recordId)),
    });
    const tier2Options: ConsolidateRunOptions = {
      mindId,
      subject: SUBJECT,
      access: { client },
      host: tier2Host,
      approve: () => true,
      idempotencyKey: "selfloop-consolidate-run-2",
      maxRecords: 8,
      target: "both",
    };
    const tier2Summary: SelfLoopRunSummary = await runConsolidate(tier2Options);

    expect(tier2Host.prepares).toBe(0);
    expect(tier2Host.frames.length).toBe(0);
    expect(tier2Host.closed).toBe(true);
    expect(tier2Summary.kind).toBe("consolidate");
    expect(tier2Summary.outcome !== "finished").toBe(true);
    expect(["interrupted", "refused"].includes(tier2Summary.outcome)).toBe(true);
    expect(tier2Summary.promoted).toBe(0);
    expect(tier2Summary.updated).toBe(0);
    expect(tier2Summary.fragmented).toBe(0);
    expect(tier2Summary.dropped).toBe(0);
    expect(tier2Summary.escalated).toBe(0);
    expect(tier2Summary.skipped).toBe(0);
    expectCalmReason(tier2Summary.reason);

    const after = await handle.knowledgeListPage({ limit: 100 });
    expect(after.entries.map((item) => item.entryId)).toEqual(knowledgeBefore);
  } finally {
    handle?.close();
    await client.close();
  }
}, 180_000);

test("escalated sweeps persist durable escalations that load, dismiss and stay dismissed", async () => {
  const client = await MindcoreClient.open(owner(freshRoot()));
  let handle: MindHandle | null = null;
  try {
    const mind = await client.createMind({ displayName: "SelfLoop escalations" });
    const mindId = mind.id;
    handle = await client.openMind(mindId);
    await handle.ensureSubject({ subjectId: SUBJECT });
    const absorbed = await handle.absorb(captureBody("escalate-pending-1", "rowan bark"));
    expect(absorbed.outcomes[0]?.state).toBe("pending");

    const host = scriptedHost({
      harness: "omp",
      answer: () => JSON.stringify(ESCALATE_VERDICT),
    });
    const options: AbsorbPendingRunOptions = {
      mindId,
      subject: SUBJECT,
      access: { client },
      host,
      approve: () => true,
      idempotencyKey: "selfloop-escalate-run-1",
      maxCandidates: 1,
    };
    const summary = await runAbsorbPending(options);
    expect(summary.kind).toBe("absorb_pending");
    expect(summary.outcome).toBe("finished");
    expect(summary.escalated).toBe(1);
    expect(summary.promoted).toBe(0);
    expect(summary.skipped).toBe(0);

    const listed = await loadEscalations(mindId, { client });
    expect(listed.outcome).toBe("ok");
    expect(listed.restricted).toBe(false);
    const escalation = listed.items.find((item) => item.kind === "absorb");
    expect(escalation !== undefined).toBe(true);
    if (!escalation) throw new Error("expected an absorb escalation");
    expect(escalation.rationale).toBe("需要人工确认");
    expect(typeof escalation.candidateId === "string" && escalation.candidateId.length > 0).toBe(true);
    const escalationId = escalation.escalationId;
    expect(typeof escalationId === "string" && escalationId.length > 0).toBe(true);

    const dismissed = await dismissEscalation(mindId, escalationId, { client });
    expect(dismissed.outcome).toBe("dismissed");
    expectOptionalCalmReason(dismissed.reason);

    const after = await loadEscalations(mindId, { client });
    expect(after.outcome).toBe("ok");
    expect(after.restricted).toBe(false);
    expect(after.items.some((item) => item.escalationId === escalationId)).toBe(false);
  } finally {
    handle?.close();
    await client.close();
  }
}, 120_000);

test("read_only refuses runs and dismissal cleanly while listing still works", async () => {
  const root = freshRoot();
  const writer = await MindcoreClient.open(owner(root));
  let handle: MindHandle | null = null;
  let readOnly: MindcoreClient | null = null;
  try {
    const mind = await writer.createMind({ displayName: "SelfLoop read only" });
    const mindId = mind.id;
    handle = await writer.openMind(mindId);
    await handle.ensureSubject({ subjectId: SUBJECT });
    const absorbed = await handle.absorb(captureBody("ro-pending-1", "rowan bark"));
    expect(absorbed.outcomes[0]?.state).toBe("pending");
    handle.close();
    handle = null;
    await writer.close();

    readOnly = await MindcoreClient.open({ ...owner(root), mode: "read_only" });
    expect(readOnly.accessMode()).toBe("read_only");

    const host = scriptedHost({ harness: "omp", answer: () => JSON.stringify(PROMOTE_VERDICT) });
    let approvals = 0;
    const options: AbsorbPendingRunOptions = {
      mindId,
      subject: SUBJECT,
      access: { client: readOnly },
      host,
      approve: () => {
        approvals += 1;
        return true;
      },
      idempotencyKey: "readonly-run-1",
    };
    const summary = await runAbsorbPending(options);
    expect(summary.kind).toBe("absorb_pending");
    expect(summary.outcome).toBe("refused");
    expectCalmReason(summary.reason);
    expect(approvals).toBe(0);
    expect(host.prepares).toBe(0);
    expect(host.frames.length).toBe(0);
    expect(host.closed).toBe(true);

    const dismissed = await dismissEscalation(mindId, "esc-read-only", { client: readOnly });
    expect(dismissed.outcome).toBe("refused");
    expectCalmReason(dismissed.reason);

    const listed = await loadEscalations(mindId, { client: readOnly });
    expect(listed.outcome).toBe("ok");
    expect(listed.restricted).toBe(false);
    expect(Array.isArray(listed.items)).toBe(true);
  } finally {
    handle?.close();
    await writer.close();
    if (readOnly) await readOnly.close();
  }
}, 120_000);

test("shared_sqlite refuses runs without starting a bridged sweep while list and dismiss stay allowed", async () => {
  const readWrite: SelfLoopAccess = selfLoopAccess("read_write");
  expect(readWrite.canRun).toBe(true);
  expect(readWrite.canDismiss).toBe(true);
  expect(readWrite.canList).toBe(true);

  const readOnlyAccess: SelfLoopAccess = selfLoopAccess("read_only");
  expect(readOnlyAccess.canRun).toBe(false);
  expect(readOnlyAccess.canDismiss).toBe(false);
  expect(readOnlyAccess.canList).toBe(true);

  const sharedAccess: SelfLoopAccess = selfLoopAccess("shared_sqlite");
  expect(sharedAccess.canRun).toBe(false);
  expect(sharedAccess.canDismiss).toBe(true);
  expect(sharedAccess.canList).toBe(true);
  expectCalmReason(sharedAccess.note);

  const stepCalls: string[] = [];
  const dismissedIds: string[] = [];
  const view = escalationView("esc_shared_1");
  const handle = fakeHandle({
    listEscalations: async () => [view],
    dismissEscalation: async (escalationId: string) => {
      dismissedIds.push(escalationId);
      return view;
    },
    absorbPendingStep: async () => {
      stepCalls.push("absorbPendingStep");
      throw new Error("a shared_sqlite client must not start a bridged sweep");
    },
    absorbPendingAnswer: async () => {
      stepCalls.push("absorbPendingAnswer");
      throw new Error("a shared_sqlite client must not answer a bridged sweep");
    },
    consolidateStep: async () => {
      stepCalls.push("consolidateStep");
      throw new Error("a shared_sqlite client must not start a bridged consolidation");
    },
    consolidateAnswer: async () => {
      stepCalls.push("consolidateAnswer");
      throw new Error("a shared_sqlite client must not answer a bridged consolidation");
    },
  });
  const shared = fakeClient("shared_sqlite", () => handle);
  const mindId = "mind_shared_sqlite";

  const host = scriptedHost({ harness: "omp", answer: () => JSON.stringify(PROMOTE_VERDICT) });
  let approvals = 0;
  const summary = await runAbsorbPending({
    mindId,
    subject: SUBJECT,
    access: { client: shared },
    host,
    approve: () => {
      approvals += 1;
      return true;
    },
    idempotencyKey: "shared-sqlite-refused-1",
  });
  expect(summary.kind).toBe("absorb_pending");
  expect(summary.outcome).toBe("refused");
  expectCalmReason(summary.reason);
  expect(approvals).toBe(0);
  expect(host.prepares).toBe(0);
  expect(host.frames.length).toBe(0);
  expect(host.closed).toBe(true);
  expect(stepCalls).toEqual([]);

  const listed = await loadEscalations(mindId, { client: shared });
  expect(listed.outcome).toBe("ok");
  expect(listed.restricted).toBe(false);
  expect(listed.items.some((item) => item.escalationId === "esc_shared_1")).toBe(true);

  const dismissed = await dismissEscalation(mindId, "esc_shared_1", { client: shared });
  expect(dismissed.outcome).toBe("dismissed");
  expect(dismissedIds).toEqual(["esc_shared_1"]);
  expectOptionalCalmReason(dismissed.reason);
}, 30_000);

test("listed and dismissed refusals return calm structured results instead of raw errors", async () => {
  const refusalClient = fakeClient("read_write", () =>
    fakeHandle({
      listEscalations: async () => {
        throw refusalError("NOT_AUTHORIZED", "secret /Users/bibi/authority.db");
      },
      dismissEscalation: async () => {
        throw refusalError("NOT_AUTHORIZED", "secret /Users/bibi/authority.db");
      },
    }),
  );
  const listRefused = await loadEscalations("mind_refused", { client: refusalClient });
  expect(listRefused.outcome === "refused" || listRefused.restricted === true).toBe(true);
  expectCalmReason(listRefused.reason);
  const dismissRefused = await dismissEscalation("mind_refused", "esc_1", { client: refusalClient });
  expect(dismissRefused.outcome).toBe("refused");
  expectCalmReason(dismissRefused.reason);

  const brokenClient = fakeClient("read_write", () =>
    fakeHandle({
      listEscalations: async () => {
        throw new Error("failed at /Users/bibi/secret/authority.db\n    at handler (secret.ts:1:1)");
      },
      dismissEscalation: async () => {
        throw new Error("failed at /Users/bibi/secret/authority.db\n    at handler (secret.ts:1:1)");
      },
    }),
  );
  const listBroken = await loadEscalations("mind_broken", { client: brokenClient });
  expect(listBroken.outcome === "refused" || listBroken.restricted === true).toBe(true);
  expectCalmReason(listBroken.reason);
  const dismissBroken = await dismissEscalation("mind_broken", "esc_2", { client: brokenClient });
  expect(dismissBroken.outcome).toBe("refused");
  expectCalmReason(dismissBroken.reason);
}, 30_000);

test("copy, summary badge and reactive controller update state around loads and runs", async () => {
  const copyValues: string[] = Object.values(SELF_LOOP_COPY);
  expect(copyValues.length >= 4).toBe(true);
  for (const value of copyValues) {
    expect(typeof value).toBe("string");
    expectChinese(value);
    expectSanitized(value);
  }
  expect(copyValues).toContain("自动晋升待审候选");
  expect(copyValues).toContain("整合沉淀");
  expect(copyValues).toContain("需人工裁决");
  expect(copyValues).toContain("忽略");

  const sampleSummary: SelfLoopRunSummary = {
    kind: "absorb_pending",
    promoted: 17,
    updated: 23,
    fragmented: 13,
    dropped: 31,
    escalated: 47,
    skipped: 59,
    harness: "omp",
    tier: "pure_reasoning",
    model: "synthetic-model",
    embedderEnabled: false,
    outcome: "finished",
    reason: null,
    hasMore: false,
    nextCursor: null,
  };
  const badge = selfLoopSummaryBadge(sampleSummary);
  expectChinese(badge);
  expectSanitized(badge);
  for (const count of ["17", "23", "13", "31", "47", "59"]) {
    expect(badge.includes(count)).toBe(true);
  }

  const client = await MindcoreClient.open(owner(freshRoot()));
  let handle: MindHandle | null = null;
  try {
    const mind = await client.createMind({ displayName: "SelfLoop controller" });
    const mindId = mind.id;
    handle = await client.openMind(mindId);
    await handle.ensureSubject({ subjectId: SUBJECT });
    const seeded = await seedAbsorbEscalation(handle, "controller-escalate-1");

    const controller: SelfLoopController = createSelfLoopController({ client });
    expect(typeof controller.runAbsorbPending).toBe("function");
    expect(typeof controller.runConsolidate).toBe("function");
    const initial = controller.state();
    expect(Array.isArray(initial.escalations)).toBe(true);
    expect(initial.lastSummary ?? null).toBeNull();
    expect(initial.running).toBe(false);

    const loaded = await controller.loadEscalations(mindId);
    expect(loaded.outcome).toBe("ok");
    expect(loaded.restricted).toBe(false);
    expect(
      controller.state().escalations.some((item) => item.escalationId === seeded.escalationId),
    ).toBe(true);

    const dismissed = await controller.dismissEscalation(mindId, seeded.escalationId);
    expect(dismissed.outcome).toBe("dismissed");
    expect(
      controller.state().escalations.some((item) => item.escalationId === seeded.escalationId),
    ).toBe(false);

    let sawRunning = false;
    const host = scriptedHost({
      harness: "omp",
      answer: () => {
        sawRunning = controller.state().running;
        return JSON.stringify(PROMOTE_VERDICT);
      },
    });
    const summary = await controller.runAbsorbPending({
      mindId,
      subject: SUBJECT,
      host,
      approve: () => true,
      idempotencyKey: "controller-run-1",
      maxCandidates: 1,
      skipEscalated: false,
    });
    expect(summary.kind).toBe("absorb_pending");
    expect(summary.outcome).toBe("finished");
    expect(summary.promoted).toBe(1);
    expect(sawRunning).toBe(true);

    const afterRun = controller.state();
    expect(afterRun.running).toBe(false);
    const lastSummary = afterRun.lastSummary ?? null;
    expect(lastSummary !== null).toBe(true);
    if (lastSummary !== null) {
      expect(lastSummary.kind).toBe("absorb_pending");
      expect(lastSummary.outcome).toBe("finished");
      expect(lastSummary.promoted).toBe(1);
    }
  } finally {
    handle?.close();
    await client.close();
  }
}, 120_000);
