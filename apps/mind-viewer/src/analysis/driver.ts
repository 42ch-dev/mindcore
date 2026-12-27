// The one host path from an agreed document set to a finished run: the
// destination the process resolves, the consent that covers this batch and this
// definition, one import of what the Mind does not hold, one ordered selection
// for everything eligible, and one role call at a time until the library
// answers its own status.
//
// Nothing here is a second source of method: the payloads, the prompts, the
// schemas and the terminal states are the library's. The driver only decides
// what leaves, re-reads the destination and the definition before every send,
// and stops at the first call it cannot answer instead of retrying on its own.
import type {
  DocumentImportRequest,
  DocumentImportResult,
  IngestAnswerInput,
  IngestRunSummary,
  IngestStatusView,
  IngestStep,
  ProfileView,
  SourceDocumentView,
  SourceIdentity,
  SourceIdentityQuery,
  SourcePin,
  StartIngestRequest,
} from "mindcore";

import { DestinationChanged, HubRefusal, type Delivery, type TurnFailureCause } from "../reasoning/hub";
import {
  batchDigest,
  bindConsent,
  consentSentence,
  pinnedDigest,
  sameBinding,
  type AgreedDocument,
  type ConsentBinding,
} from "./consent";
import { sanitizeDestination } from "./destination";
import {
  structuredShotTarget,
  type PureReasoningTarget,
  type StructuredShotTarget,
} from "./tiers";
import {
  answerRequest,
  roleFailure,
  type TurnHost,
} from "./turn";

/**
 * What one drive needs of the Mind handle: the generated methods, and nothing
 * of its own. `MindHandle` satisfies this as it stands, and the app opens one
 * client for its authority root and keeps it.
 */
export interface RunMind {
  /** This Mind's content identity for each source, in declared order. */
  sourceIdentities(input: SourceIdentityQuery): Promise<SourceIdentity[]>;
  /** One path-carrying source batch, admitted under the caller's own batch key. */
  importDocuments(input: DocumentImportRequest): Promise<DocumentImportResult>;
  /** One run's first step, from the import's identity or the ordered pins. */
  startIngest(input: StartIngestRequest): Promise<IngestStep>;
  /** The next call one run needs, or its finished status. */
  ingestStep(runId: string): Promise<IngestStep>;
  /** Checkpoints one answer and answers the next step. */
  ingestAnswer(input: IngestAnswerInput): Promise<IngestStep>;
  /** One run's own progress, documents and counts. */
  ingestStatus(runId: string): Promise<IngestStatusView>;
  /** This caller's runs on this Mind, newest first. */
  listIngestRuns(): Promise<IngestRunSummary[]>;
  /** One pinned source version, or the current head. */
  readSource(entryId: string, version: number | null): Promise<SourceDocumentView>;
  /** The saved definition, or `null` while the setup is unfinished. */
  profile(): Promise<ProfileView | null>;
}

/** What the sheet shows before anything is imported or sent. */
export interface ConsentRequest {
  /** The destination, batch and definition this consent would cover. */
  binding: ConsentBinding;
  /** The sentence the user agrees to. */
  sentence: string;
  /** How many documents this batch sends. */
  documents: number;
}

/** How this drive starts: a freshly agreed batch, or the same caller's unfinished run. */
export type DrivePlan =
  | {
      kind: "fresh";
      /** The agreed documents in reviewed order, as the preview answered them. */
      documents: readonly AgreedDocument[];
      /** The batch's optional note, at most 500 characters. */
      sourceNote: string | null;
    }
  | { kind: "resume" };

/** What one drive needs. The caller owns the client; the drive owns the host process. */
export interface DriveOptions {
  /** The Mind handle the run writes through; never a second client. */
  mind: RunMind;
  /** The started reasoning process; the drive closes it on every path. */
  host: TurnHost;
  /** The run id this caller chooses for a fresh batch, or continues for a resume. */
  runId: string;
  /** How this drive starts. */
  plan: DrivePlan;
  /** Asked once before the import and the first prompt; `false` is 关闭. */
  approve: (request: ConsentRequest) => boolean | Promise<boolean>;
  /** Observe a pending step without changing the driver's write or retry decisions. */
  onStep?: (status?: IngestStatusView | null) => Promise<void>;
  /** The longest one role call may take; the host's own default otherwise. */
  deadlineMs?: number;
}

/** How one drive ended, in the states the product names. */
export type RunOutcome =
  /** The library finished the run; its own status is the terminal state. */
  | { kind: "finished"; status: IngestStatusView }
  /** 关闭: nothing was imported, nothing was sent, the Mind is as it was. */
  | { kind: "declined" }
  /** Close only. A run already in progress retains its checkpoint. */
  | { kind: "unknown_destination"; status?: IngestStatusView; delivery?: Delivery }
  /** A stable refusal stopped the drive before any prompt byte was written. */
  | { kind: "refused"; code: "HOST_AUTH_UNAVAILABLE" | "UNTRUSTED_FILE" | "INVALID_INPUT"; delivery: "blocked"; status?: IngestStatusView }
  /** 创建未完成: the Mind has no saved definition, so it cannot import. */
  | { kind: "no_profile" }
  /** 已分析过: every agreed document already settled, so nothing is imported. */
  | { kind: "already_analyzed" }
  /** The destination, definition or batch changed: ask again before sending. */
  | { kind: "needs_consent"; reason: string; code?: "DESTINATION_CHANGED" | "UPSTREAM_CHANGED"; status: IngestStatusView | null; delivery?: Delivery }
  /** 分析中断: settled documents stay, 继续分析 asks only for the rest. */
  | {
      kind: "interrupted";
      reason: string;
      status: IngestStatusView;
      written: boolean;
      timedOut: boolean;
      cause?: TurnFailureCause;
      delivery: Delivery;
    };

/**
 * Drives one run from the agreed documents to its terminal state.
 *
 * The consent is taken before the import and revalidated before every send: the
 * definition's digest, the destination the process reports and the batch itself
 * must still be the ones agreed to. A call whose answer cannot be confirmed is
 * reported to the library once and the drive stops, so the next 继续分析 asks
 * the same call again rather than a silent loop retrying it.
 */
export async function driveRun(options: DriveOptions): Promise<RunOutcome> {
  const { host } = options;
  try {
    return await drive({ ...options });
  } finally {
    await host.close();
  }
}

/** The tier target a host currently proves, or why it cannot send under the consent. */
type HostTarget =
  | { kind: "pure"; target: PureReasoningTarget }
  | { kind: "structured"; target: StructuredShotTarget }
  | { kind: "destination_changed"; code: "DESTINATION_CHANGED" | "UPSTREAM_CHANGED" }
  | { kind: "refused"; code: "HOST_AUTH_UNAVAILABLE" | "UNTRUSTED_FILE" | "INVALID_INPUT" }
  | { kind: "unknown" };

async function readHostTarget(host: TurnHost): Promise<HostTarget> {
  if (host.structured !== undefined) {
    const target = structuredShotTarget(host.structured);
    return target === null ? { kind: "refused", code: "INVALID_INPUT" } : { kind: "structured", target };
  }
  try {
    const safe = sanitizeDestination(await host.prepare());
    if (safe === null) return { kind: "unknown" };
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
      if (error.code === "HOST_AUTH_UNAVAILABLE" || error.code === "UNTRUSTED_FILE") {
        return { kind: "refused", code: error.code };
      }
      if (error.code === "DESTINATION_CHANGED" || error.code === "UPSTREAM_CHANGED") {
        return { kind: "destination_changed", code: error.code };
      }
    }
    return { kind: "unknown" };
  }
}

/** The batch note's bound, the library's own: no consent is taken for a note it refuses. */
const MAX_SOURCE_NOTE_CHARS = 500;

async function drive(options: DriveOptions): Promise<RunOutcome> {
  const { mind, host, runId, plan } = options;
  const status = plan.kind === "resume" ? await mind.ingestStatus(runId) : null;
  if (status && ["completed", "partial", "failed"].includes(status.state)) {
    return { kind: "finished", status };
  }
  const sourceNote = plan.kind === "fresh" ? plan.sourceNote : undefined;
  if (sourceNote && sourceNote.length > MAX_SOURCE_NOTE_CHARS) {
    let count = 0;
    for (const _ of sourceNote) {
      if (++count > MAX_SOURCE_NOTE_CHARS) {
        return { kind: "needs_consent", reason: "the batch note exceeds 500 characters", status: null };
      }
    }
  }
  const profile = await mind.profile();
  if (profile === null) {
    return { kind: "no_profile" };
  }

  // Keep only immutable values, never the preview's mutable document references.
  const eligible = [];
  if (plan.kind === "fresh") {
    for (const { eligible: included, path, digest, text } of plan.documents) {
      if (included) eligible.push({ path, digest, text });
    }
    if (eligible.length === 0) return { kind: "already_analyzed" };
  }
  if (status) {
    const summary = (await mind.listIngestRuns()).find((run) => run.runId === runId);
    if (summary?.profileDigest != null && summary.profileDigest !== profile.profileDigest) {
      return { kind: "needs_consent", reason: "the definition changed", status };
    }
  }
  const read = await readHostTarget(host);
  if (read.kind === "destination_changed") {
    return {
      kind: "needs_consent",
      reason: read.code === "UPSTREAM_CHANGED" ? "the upstream changed" : "the destination changed",
      code: read.code,
      status,
      delivery: "blocked",
    };
  }
  if (read.kind === "refused") {
    return {
      kind: "refused",
      code: read.code,
      delivery: "blocked",
      ...(status === null ? {} : { status }),
    };
  }
  if (read.kind === "unknown") {
    return status === null
      ? { kind: "unknown_destination", delivery: "blocked" }
      : { kind: "unknown_destination", status, delivery: "blocked" };
  }
  const batch = status ? pinnedDigest(status.documents) : batchDigest(eligible, sourceNote ?? null);
  const binding = bindConsent(read.target, batch, profile.profileDigest);
  const documents = status?.documents.length ?? eligible.length;
  const accepted = await options.approve({
    binding,
    sentence: consentSentence(read.target, { documents, name: profile.name, sourceNote }),
    documents,
  });
  if (!accepted) return { kind: "declined" };
  if (plan.kind === "resume") return advance(options, binding, await mind.ingestStep(runId));

  const identities = await mind.sourceIdentities({
    documents: eligible.map(({ text, path }) => ({ bytes: text, path })),
  });
  // Recheck after the last asynchronous read and before any write.
  let index = 0;
  for (const document of plan.documents) {
    if (!document.eligible) continue;
    const approved = eligible[index];
    const identity = identities[index++];
    if (
      !approved || !identity || identity.analyzed || identity.digest !== approved.digest ||
      document.path !== approved.path || document.text !== approved.text ||
      document.digest !== approved.digest
    ) {
      return { kind: "needs_consent", reason: "the batch changed", status: null };
    }
  }
  if (index !== eligible.length || plan.sourceNote !== sourceNote) {
    return { kind: "needs_consent", reason: "the batch changed", status: null };
  }

  const fresh = eligible.filter((_, index) => !identities[index].present);
  const imported =
    fresh.length === 0
      ? null
      : await mind.importDocuments({
          batchId: runId,
          documents: fresh.map((document) => ({ bytes: document.text, path: document.path })),
        });

  // A batch of fresh documents starts from the import's own identity; anything
  // that the Mind already held starts from the ordered pins, fresh documents
  // included, so one selection covers the whole batch in reviewed order.
  const allFresh = fresh.length === eligible.length;
  const sources = allFresh ? null : await selectionOf(mind, identities, imported, eligible);
  if (!allFresh && !sources) {
    return { kind: "needs_consent", reason: "the batch changed", status: null };
  }
  const step = await mind.startIngest({
    runId,
    import: allFresh ? imported : null,
    sources,
    sourceNote,
  });
  return advance(options, binding, step);
}

/** The whole batch as ordered pins: committed documents by their import, the rest by a head read. */
async function selectionOf(
  mind: RunMind,
  identities: readonly SourceIdentity[],
  imported: DocumentImportResult | null,
  approved: readonly { text: string }[],
): Promise<SourcePin[] | null> {
  const admitted = new Map<string, DocumentImportResult["documents"][number]>();
  for (const document of imported?.documents ?? []) {
    admitted.set(document.entryId, document);
  }
  const pins: SourcePin[] = [];
  for (const [index, identity] of identities.entries()) {
    const committed = admitted.get(identity.entryId);
    if (committed !== undefined) {
      pins.push({
        entryId: committed.entryId,
        version: committed.version,
        digest: committed.digest,
      });
      continue;
    }
    const document = approved[index];
    if (document === undefined) return null;
    const head = await mind.readSource(identity.entryId, null);
    // Display paths can be aliases. Only the exact approved bytes justify this version.
    if (head.entryId !== identity.entryId || head.bytes !== document.text) return null;
    pins.push({ entryId: identity.entryId, version: head.version, digest: identity.digest });
  }
  return pins;
}

/** Answers the library's calls until it finishes, and stops at the first one it cannot answer. */
async function advance(
  options: DriveOptions,
  binding: ConsentBinding,
  step: IngestStep,
): Promise<RunOutcome> {
  const { mind, host, runId } = options;
  let current = step;
  for (;;) {
    if (current.kind === "finished") {
      return {
        kind: "finished",
        status: current.status ?? (await mind.ingestStatus(runId)),
      };
    }
    const request = current.request;
    if (request == null) {
      throw new Error("a needs step carries no request");
    }

    if (options.onStep) {
      try {
        await options.onStep(current.status);
      } catch {
        // A detached window or a failed progress read must not abort or replay this call.
      }
    }

    // The definition must still be the one the consent named.
    const profile = await mind.profile();
    if (profile === null || profile.profileDigest !== binding.profileDigest) {
      return {
        kind: "needs_consent",
        reason: "the definition changed",
        status: await mind.ingestStatus(runId),
      };
    }

    // The tier target must still be the one the consent named, read from the
    // host itself before this send.
    const read = await readHostTarget(host);
    let preflight: HostTarget | null = read;
    if (read.kind === "pure" || read.kind === "structured") {
      const current = bindConsent(read.target, binding.batchDigest, binding.profileDigest);
      preflight = sameBinding(binding, current)
        ? null
        : { kind: "destination_changed", code: "DESTINATION_CHANGED" };
    }
    const answered = preflight === null
      ? await answerRequest(host, request, options.deadlineMs)
      : null;
    if (answered?.kind !== "reply") {
      let code: "DESTINATION_CHANGED" | "UPSTREAM_CHANGED" | "HOST_AUTH_UNAVAILABLE" |
        "UNTRUSTED_FILE" | "INVALID_INPUT" | "UNKNOWN" = "UNKNOWN";
      let reason = "the destination could not be verified";
      if (preflight !== null) {
        if (preflight.kind === "destination_changed") {
          code = preflight.code;
          reason = code === "UPSTREAM_CHANGED" ? "the upstream changed" : "the destination changed";
        } else if (preflight.kind === "refused") {
          code = preflight.code;
          reason = "the role call was refused";
        }
      } else if (answered?.kind === "destination_changed") {
        code = "DESTINATION_CHANGED";
        reason = "the destination changed";
      } else if (answered?.kind === "upstream_changed") {
        code = "UPSTREAM_CHANGED";
        reason = "the upstream changed";
      } else if (answered?.kind === "refused") {
        code = answered.code;
        reason = "the role call was refused";
      }
      await mind.ingestAnswer({ runId, callId: request.callId, reply: roleFailure(reason) });
      const status = await mind.ingestStatus(runId);
      if (code === "DESTINATION_CHANGED" || code === "UPSTREAM_CHANGED") {
        return { kind: "needs_consent", reason, code, status, delivery: "blocked" };
      }
      if (code === "HOST_AUTH_UNAVAILABLE" || code === "UNTRUSTED_FILE" || code === "INVALID_INPUT") {
        return { kind: "refused", code, delivery: "blocked", status };
      }
      return { kind: "unknown_destination", status, delivery: "blocked" };
    }

    current = await mind.ingestAnswer({
      runId,
      callId: request.callId,
      reply: answered.reply,
    });
    if (answered.reply.kind === "failed") {
      // The library wrote no checkpoint, so the next step asks this call again.
      // Stopping here is what keeps 继续分析 the only retry.
      return {
        kind: "interrupted",
        written: answered.written === true,
        timedOut: answered.timedOut === true,
        cause: answered.cause ?? (answered.timedOut === true ? "timeout" : "request"),
        delivery: answered.delivery,
        reason: answered.reply.detail ?? "the role call failed",
        status: await mind.ingestStatus(runId),
      };
    }
  }
}
