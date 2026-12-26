// Workbench state layer for Mind Viewer: deterministic Agent Context Preview, pending candidate
// review queue (supporting Option 2a pure-SQLite review in `shared_sqlite`), and Knowledge
// supersede/revoke with a durable local withdrawn disclosure ledger.
import { MindcoreClient } from "mindcore";
import type {
  EvidenceRef,
  FrameProcedureView,
  FrameRuleView,
  MemoryCandidateView,
  MindHandle,
} from "mindcore";
import { Storage } from "nsh";
import {
  quoteDate,
  withMindHandle,
  type PriorKnowledgeVersion,
  type ReadingAccess,
  type ReadingItem,
} from "./reading";

export type { PriorKnowledgeVersion };

/** Budget preset for the Agent Context Preview panel. */
export type ContextBudgetPreset = "compact" | "standard";

/** Source family label for one item admitted into the context preview. */
export type ContextPreviewSource = "memory" | "knowledge" | "rule" | "procedure";

/** One readable item admitted into an Agent Context Preview (no raw IDs, scores, or cursors). */
export interface ContextPreviewItem {
  key: string;
  text: string;
  source: ContextPreviewSource;
  path: string | null;
  date: string | null;
}

/** What the Agent Context Preview renders for one Mind, query, and budget preset. */
export interface ContextPreviewView {
  preset: ContextBudgetPreset;
  hardConstraints: ContextPreviewItem[];
  budgetedHits: ContextPreviewItem[];
  truncated: boolean;
  empty: boolean;
}

/** One pending Memory candidate awaiting review. */
export interface PendingCandidate {
  id: string;
  text: string;
  kind: string | null;
  date: string | null;
  path: string | null;
  sourceExcerpt: string | null;
  revision: number;
  occurredAt: string | null;
  createdAt: string;
  evidence: EvidenceRef[];
}

/** Result of reading a Mind's pending candidate queue. */
export interface PendingCandidatesResult {
  items: PendingCandidate[];
  restricted: boolean;
}

/** One Knowledge entry recorded locally after an explicit revoke so its withdrawal stays visible. */
export interface WithdrawnKnowledgeItem {
  entryId: string;
  text: string;
  date: string | null;
  path: string | null;
  withdrawnAt: string;
  revision: number;
  evidence: EvidenceRef[];
}

/** Result of replacing one Knowledge fact with a newer statement. */
export interface SupersedeKnowledgeResult {
  entryId: string;
  revision: number;
  priorVersions: PriorKnowledgeVersion[];
}

/** Result of revoking one Knowledge fact. */
export interface RevokeKnowledgeResult {
  entryId: string;
  revision: number;
  withdrawn: WithdrawnKnowledgeItem;
}

interface ContextBudgetConfig {
  maxTokens: number;
  maxItems: number;
  k: number;
  perDocumentCap: number;
}

// Token budgets are metered in UTF-8 bytes of serialized SPOKE records/entries (one settled fact
// or memory record is typically ~0.9–1.4 KB on disk, plus carrier overhead in `recallContext`).
const CONTEXT_BUDGETS: Record<ContextBudgetPreset, ContextBudgetConfig> = {
  compact: { maxTokens: 2048, maxItems: 4, k: 4, perDocumentCap: 2 },
  standard: { maxTokens: 8192, maxItems: 12, k: 8, perDocumentCap: 4 },
};

const CANDIDATE_PAGE_LIMIT = 100;
const WITHDRAWN_KEY_PREFIX = "withdrawnKnowledge";
const DEFAULT_LEDGER_NAMESPACE = "default";
const DEFAULT_COUNTERPARTY = "viewer_preview";
const DEFAULT_SCENE_CTX = "";
const RECALL_SELECTION_ALL = { mode: "subject_all" };

// Mirrors the durable local withdrawn ledger for immediate consistency and safe fallback when
// host `Storage` throws or is unavailable in isolated unit tests.
const memoryWithdrawnLedger = new Map<string, WithdrawnKnowledgeItem[]>();

/** Whether `error` is a Knowledge optimistic-concurrency conflict (`STORED_REVISION_STALE` or `REVISION_CONFLICT`). */
export function isRevisionConflict(error: unknown): boolean {
  const code = MindcoreClient.parseRefusal(error)?.code;
  return code === "STORED_REVISION_STALE" || code === "REVISION_CONFLICT";
}

function isNotAuthorized(error: unknown): boolean {
  return MindcoreClient.parseRefusal(error)?.code === "NOT_AUTHORIZED";
}

function isProfileAbsent(error: unknown): boolean {
  const refusal = MindcoreClient.parseRefusal(error);
  if (!refusal) return false;
  if (refusal.code !== "INVALID_INPUT") return false;
  const details = bag(refusal.details);
  return textMember(details, "reason") === "PROFILE_ABSENT";
}

/**
 * Loads a deterministic Agent Context Preview using both `assembleMindFrame` (hard constraints and
 * completeness flags) and `recallContext` (ranked Memory records and Knowledge facts).
 */
export async function loadContextPreview(
  mindId: string,
  query: string,
  preset: ContextBudgetPreset,
  access: ReadingAccess = {},
): Promise<ContextPreviewView> {
  const config = CONTEXT_BUDGETS[preset];
  const trimmedQuery = query.trim();

  return withMindHandle(mindId, async (handle) => {
    const subject = await resolvePreviewSubject(handle, mindId);
    const now = new Date().toISOString();
    const recallInput = {
      subject,
      selection: RECALL_SELECTION_ALL,
      maxItems: config.maxItems,
      maxBytes: config.maxTokens,
      ...(trimmedQuery.length > 0 ? { query: trimmedQuery } : {}),
    };

    const [frame, pack] = await Promise.all([
      handle.assembleMindFrame({
        recall: recallInput,
        counterpartyId: DEFAULT_COUNTERPARTY,
        sceneCtx: DEFAULT_SCENE_CTX,
        retrieval: {
          text: trimmedQuery,
          k: config.k,
          perDocumentCap: config.perDocumentCap,
        },
        budget: config.maxTokens,
        now,
      }),
      handle.recallContext({
        recall: recallInput,
        maxTokens: config.maxTokens,
      }),
    ]);

    const hardConstraints: ContextPreviewItem[] = [];
    for (const rule of frame.m1) {
      const text = ruleText(rule);
      if (text !== null) {
        hardConstraints.push({
          key: `rule:${rule.entryId}:${rule.sectionId ?? ""}`,
          text,
          source: "rule",
          path: null,
          date: null,
        });
      }
    }
    for (const proc of frame.m1Proc) {
      const text = procedureText(proc);
      if (text !== null) {
        hardConstraints.push({
          key: `proc:${proc.entryId}:${proc.sectionId}`,
          text,
          source: "procedure",
          path: null,
          date: null,
        });
      }
    }

    const paths = new Map<string, string | null>();
    const budgetedHits: ContextPreviewItem[] = [];

    for (const entry of pack.knowledge) {
      // Exclude carrier entries, spec documents, and anything that is not a readable fact.
      if (entry.entryType !== "fact") continue;
      const text = textMember(bag(entry.body), "summary");
      if (text === null || text.trim().length === 0) continue;
      const path = await resolveFirstPath(handle, paths, entry.evidence ?? []);
      budgetedHits.push({
        key: `knowledge:${entry.entryId}`,
        text,
        source: "knowledge",
        path,
        date: quoteDate(entry.sourceAnchor),
      });
    }

    for (const record of pack.records) {
      const text = textMember(bag(record.content), "text");
      if (text === null || text.trim().length === 0) continue;
      const path = await resolveFirstPath(handle, paths, record.evidence ?? []);
      budgetedHits.push({
        key: `memory:${record.recordId}`,
        text,
        source: "memory",
        path,
        date: quoteDate(record.provenance),
      });
    }

    const truncatedEntries = frame.completenessFlags.truncated.filter(
      (entry) => !entry.startsWith("unavailable:"),
    );
    const truncated =
      truncatedEntries.length > 0 ||
      frame.completenessFlags.overflowHalt;
    const empty = hardConstraints.length === 0 && budgetedHits.length === 0;

    return {
      preset,
      hardConstraints,
      budgetedHits,
      truncated,
      empty,
    };
  }, access);
}

/**
 * Loads pending Memory candidates for `mindId`.
 *
 * Returns `{ items: [], restricted: true }` when the caller lacks live `review` authorization so
 * restricted access is never disguised as an empty queue.
 */
export async function loadPendingCandidates(
  mindId: string,
  access: ReadingAccess = {},
): Promise<PendingCandidatesResult> {
  return withMindHandle(mindId, async (handle) => {
    const collected = new Map<string, MemoryCandidateView>();
    let profileSucceeded = false;

    try {
      await collectPendingPages(handle, { profileSubject: true }, collected);
      profileSucceeded = true;
    } catch (error) {
      if (isNotAuthorized(error)) {
        return { items: [], restricted: true };
      }
      if (!isProfileAbsent(error)) {
        throw error;
      }
    }

    // Also include pending candidates filed under the authenticated caller's default subject.
    try {
      await collectPendingPages(handle, {}, collected);
    } catch (error) {
      if (isNotAuthorized(error)) {
        if (!profileSucceeded) {
          return { items: [], restricted: true };
        }
      } else {
        throw error;
      }
    }

    const paths = new Map<string, string | null>();
    const items: PendingCandidate[] = [];
    for (const candidate of collected.values()) {
      const parsed = candidateViewToItem(candidate);
      if (parsed.evidence.length > 0 && parsed.path === null) {
        parsed.path = await resolveFirstPath(handle, paths, parsed.evidence);
      }
      items.push(parsed);
    }

    return { items, restricted: false };
  }, access);
}

/**
 * Applies a review decision (`"adopt"` -> SPOKE `"promote"`, `"dismiss"` -> SPOKE `"drop"`).
 *
 * Prefers `access.useClient.review` when present so pure-SQLite candidate review succeeds in
 * `shared_sqlite` mode without attaching `journalDir`.
 */
export async function reviewCandidate(
  mindId: string,
  candidate: PendingCandidate,
  action: "adopt" | "dismiss",
  access: ReadingAccess = {},
): Promise<{ outcome: string; recordIds: string[] }> {
  const reviewAccess: ReadingAccess = access.client
    ? access
    : access.useClient?.review
      ? { useClient: access.useClient.review }
      : access;

  return withMindHandle(mindId, async (handle) => {
    const decision = action === "adopt" ? { action: "promote" } : { action: "drop" };
    const result = await handle.review({
      idempotencyKey: `viewer-review-${crypto.randomUUID()}`,
      candidateId: candidate.id,
      decision,
    });
    return {
      outcome: result.outcome,
      recordIds: result.recordIds,
    };
  }, reviewAccess);
}

/**
 * Replaces one live Knowledge fact with `newStatement`, preserving its `sourceAnchor` and chaining
 * its previous text into `extensions.mindcore.prior_versions`.
 *
 * If the server-side `supersedeKnowledge` CAS check fails (for example with
 * `STORED_REVISION_STALE`), the newly created draft entry is best-effort revoked so no duplicate
 * live row lingers in `知识`, and the original refusal is rethrown.
 */
export async function supersedeKnowledgeItem(
  mindId: string,
  target: ReadingItem,
  newStatement: string,
  access: ReadingAccess = {},
): Promise<SupersedeKnowledgeResult> {
  const trimmed = newStatement.trim();
  if (trimmed.length === 0) {
    throw new Error("replacement statement must not be empty");
  }
  const expectedBaseRevision = target.revision;
  if (expectedBaseRevision === undefined || expectedBaseRevision === null) {
    throw new Error("target knowledge item is missing its revision");
  }

  return withMindHandle(mindId, async (handle) => {
    const priorEntry: PriorKnowledgeVersion = {
      text: target.text,
      date: target.date,
      path: target.path,
      evidence: target.evidence,
      entryId: target.id,
    };
    const priorVersions: PriorKnowledgeVersion[] = [
      priorEntry,
      ...(target.priorVersions ?? []),
    ];
    const newEntryId = `ke_fact_${crypto.randomUUID().replace(/-/g, "")}`;
    const entry = {
      schema_version: 1,
      entry_id: newEntryId,
      entry_type: target.entryType ?? "fact",
      canonical_name: target.canonicalName ?? "record",
      status: "confirmed",
      body: { summary: trimmed },
      extensions: {
        mindcore: {
          prior_versions: priorVersions,
        },
      },
      source_anchor: buildReplacementAnchor(target, newEntryId),
    };

    const created = await handle.knowledgePut({
      idempotencyKey: `viewer-supersede-put-${crypto.randomUUID()}`,
      entry,
    });

    try {
      await handle.supersedeKnowledge({
        idempotencyKey: `viewer-supersede-${crypto.randomUUID()}`,
        entryId: target.id,
        expectedBaseRevision,
        supersedingEntryId: created.entry.entryId,
      });
    } catch (error) {
      // Best-effort cleanup so a failed CAS check never leaves an orphan duplicate live fact.
      try {
        await handle.revokeKnowledge({
          idempotencyKey: `viewer-supersede-rollback-${crypto.randomUUID()}`,
          entryId: created.entry.entryId,
          expectedBaseRevision: created.entry.revision ?? undefined,
        });
      } catch {
        // Ignore cleanup failure and preserve the original supersede refusal.
      }
      throw error;
    }

    return {
      entryId: created.entry.entryId,
      revision: created.entry.revision ?? 1,
      priorVersions,
    };
  }, access);
}

/**
 * Revokes one live Knowledge fact and appends it to the durable local withdrawn disclosure ledger.
 */
export async function revokeKnowledgeItem(
  mindId: string,
  target: ReadingItem,
  access: ReadingAccess = {},
  ledgerNamespace = DEFAULT_LEDGER_NAMESPACE,
): Promise<RevokeKnowledgeResult> {
  return withMindHandle(mindId, async (handle) => {
    const result = await handle.revokeKnowledge({
      idempotencyKey: `viewer-revoke-${crypto.randomUUID()}`,
      entryId: target.id,
      expectedBaseRevision: target.revision ?? undefined,
    });

    const withdrawn: WithdrawnKnowledgeItem = {
      entryId: target.id,
      text: target.text,
      date: target.date,
      path: target.path,
      withdrawnAt: new Date().toISOString(),
      revision: result.revision,
      evidence: target.evidence,
    };
    await recordWithdrawnKnowledge(mindId, withdrawn, ledgerNamespace);

    return {
      entryId: result.entryId,
      revision: result.revision,
      withdrawn,
    };
  }, access);
}

/** Derives a compact non-display storage namespace for one authority root. */
export function ledgerNamespaceFor(authorityRoot: string): string {
  // Two independent 32-bit FNV-1a lanes keep the key distinct without storing host paths.
  let h1 = 0x811c9dc5;
  let h2 = 0x01000193;
  for (let i = 0; i < authorityRoot.length; i++) {
    const code = authorityRoot.charCodeAt(i);
    h1 ^= code;
    h1 = Math.imul(h1, 0x01000193);
    h2 ^= code ^ (i & 0xff);
    h2 = Math.imul(h2, 0x85ebca6b);
  }
  return `${(h1 >>> 0).toString(16).padStart(8, "0")}${(h2 >>> 0).toString(16).padStart(8, "0")}`;
}

function withdrawnStorageKey(mindId: string, namespace: string): string {
  return namespace === DEFAULT_LEDGER_NAMESPACE
    ? `${WITHDRAWN_KEY_PREFIX}:${mindId}`
    : `${WITHDRAWN_KEY_PREFIX}:${namespace}:${mindId}`;
}

/** Reads the local withdrawn Knowledge disclosure ledger for `mindId`. */
export async function loadWithdrawnKnowledge(
  mindId: string,
  namespace = DEFAULT_LEDGER_NAMESPACE,
): Promise<WithdrawnKnowledgeItem[]> {
  const key = withdrawnStorageKey(mindId, namespace);
  try {
    const raw = await Storage.getItem(key);
    if (raw === null) {
      memoryWithdrawnLedger.set(key, []);
      return [];
    }
    if (typeof raw === "string" && raw.length > 0) {
      const parsed = JSON.parse(raw) as unknown;
      if (Array.isArray(parsed)) {
        const items = parsed
          .map(parseWithdrawnItem)
          .filter((item): item is WithdrawnKnowledgeItem => item !== null);
        memoryWithdrawnLedger.set(key, items);
        return items;
      }
    }
    if (typeof raw === "string" && raw.length === 0) {
      memoryWithdrawnLedger.set(key, []);
      return [];
    }
  } catch {
    // Fall back to the in-memory ledger when host Storage is unavailable.
  }
  return [...(memoryWithdrawnLedger.get(key) ?? [])];
}

/** Appends one withdrawn Knowledge entry to the local disclosure ledger, deduplicated by `entryId`. */
export async function recordWithdrawnKnowledge(
  mindId: string,
  item: WithdrawnKnowledgeItem,
  namespace = DEFAULT_LEDGER_NAMESPACE,
): Promise<void> {
  const key = withdrawnStorageKey(mindId, namespace);
  const existing = await loadWithdrawnKnowledge(mindId, namespace);
  const next = [item, ...existing.filter((entry) => entry.entryId !== item.entryId)];
  memoryWithdrawnLedger.set(key, next);
  try {
    await Storage.setItem(key, JSON.stringify(next));
  } catch {
    // In-memory mirror already holds the item when host Storage is unavailable.
  }
}

async function resolvePreviewSubject(handle: MindHandle, mindId: string): Promise<string> {
  try {
    const page = await handle.recordsList({ profileSubject: true, limit: 1 });
    if (page.records.length > 0) {
      return page.records[0].subjectId;
    }
  } catch (error) {
    if (!isProfileAbsent(error)) {
      throw error;
    }
  }
  const profile = await handle.profile();
  if (profile !== null) {
    return `subj_${mindId}`;
  }
  return handle.principalId;
}

async function collectPendingPages(
  handle: MindHandle,
  scope: { profileSubject?: boolean },
  out: Map<string, MemoryCandidateView>,
): Promise<void> {
  let cursor: string | null = null;
  do {
    const page = await handle.listCandidates({
      ...scope,
      status: "pending",
      limit: CANDIDATE_PAGE_LIMIT,
      cursor,
    });
    for (const candidate of page.candidates) {
      if (!out.has(candidate.candidateId)) {
        out.set(candidate.candidateId, candidate);
      }
    }
    cursor = page.nextCursor ?? null;
  } while (cursor !== null);
}

function candidateViewToItem(candidate: MemoryCandidateView): PendingCandidate {
  const proposed = bag(candidate.proposed);
  const proposedContent = bag(proposed?.["content"]);
  const text =
    textMember(proposedContent, "text") ??
    textMember(proposed, "text") ??
    textMember(proposed, "summary") ??
    "";
  const kind = textMember(proposed, "kind");
  const mindcoreExt = bag(bag(candidate.extensions)?.["mindcore"]);
  const quoteSpan = bag(mindcoreExt?.["quote_span"]);
  const sourceExcerpt =
    textMember(quoteSpan, "text") ??
    textMember(quoteSpan, "excerpt") ??
    textMember(bag(candidate.provenance), "source_excerpt") ??
    null;
  const date =
    textMember(quoteSpan, "as_of") ??
    quoteDate(candidate.provenance) ??
    candidate.occurredAt ??
    candidate.createdAt;
  const evidence = parseEvidenceList(quoteSpan?.["facts"]);

  return {
    id: candidate.candidateId,
    text,
    kind,
    date: date ?? null,
    path: null,
    sourceExcerpt,
    revision: candidate.revision,
    occurredAt: candidate.occurredAt ?? null,
    createdAt: candidate.createdAt,
    evidence,
  };
}

function buildReplacementAnchor(target: ReadingItem, fallbackSourceId: string): Record<string, unknown> {
  const existing = bag(target.sourceAnchor);
  if (existing !== null) {
    try {
      return JSON.parse(JSON.stringify(existing)) as Record<string, unknown>;
    } catch {
      // Fall through to minimal anchor below.
    }
  }
  return {
    schema_version: 1,
    source_id: fallbackSourceId,
    extensions: {
      mindcore: {},
    },
  };
}

function ruleText(rule: FrameRuleView): string | null {
  const body = bag(rule.body);
  if (body === null) {
    return typeof rule.body === "string" && rule.body.trim().length > 0 ? rule.body.trim() : null;
  }
  return (
    textMember(body, "text") ??
    textMember(body, "summary") ??
    textMember(body, "rule") ??
    textMember(body, "statement") ??
    textMember(body, "title")
  );
}

function procedureText(proc: FrameProcedureView): string | null {
  const body = bag(proc.body);
  if (body === null) {
    return typeof proc.body === "string" && proc.body.trim().length > 0 ? proc.body.trim() : null;
  }
  return (
    textMember(body, "text") ??
    textMember(body, "summary") ??
    textMember(body, "statement") ??
    textMember(body, "title")
  );
}

async function resolveFirstPath(
  handle: MindHandle,
  cache: Map<string, string | null>,
  evidence: EvidenceRef[],
): Promise<string | null> {
  const first = evidence[0];
  if (!first) return null;
  const key = `${first.documentId}:${first.version}`;
  const cached = cache.get(key);
  if (cached !== undefined) return cached;
  try {
    const passage = await handle.sourcePassage({
      entryId: first.documentId,
      version: first.version,
      byteStart: first.byteStart,
      byteEnd: first.byteEnd,
    });
    const path = passage.path ?? null;
    cache.set(key, path);
    return path;
  } catch {
    cache.set(key, null);
    return null;
  }
}

function parseWithdrawnItem(value: unknown): WithdrawnKnowledgeItem | null {
  const object = bag(value);
  const entryId = textMember(object, "entryId");
  const text = textMember(object, "text");
  const withdrawnAt = textMember(object, "withdrawnAt");
  const revision = numberMember(object, "revision");
  if (object === null || entryId === null || text === null || withdrawnAt === null || revision === null) {
    return null;
  }
  return {
    entryId,
    text,
    date: textMember(object, "date"),
    path: textMember(object, "path"),
    withdrawnAt,
    revision,
    evidence: parseEvidenceList(object["evidence"]),
  };
}

function parseEvidenceList(value: unknown): EvidenceRef[] {
  if (!Array.isArray(value)) return [];
  const refs: EvidenceRef[] = [];
  for (const item of value) {
    const object = bag(item);
    const documentId = textMember(object, "documentId");
    const digest = textMember(object, "digest");
    const version = numberMember(object, "version");
    const byteStart = numberMember(object, "byteStart");
    const byteEnd = numberMember(object, "byteEnd");
    if (
      documentId === null ||
      digest === null ||
      version === null ||
      byteStart === null ||
      byteEnd === null
    ) {
      continue;
    }
    refs.push({ documentId, version, byteStart, byteEnd, digest });
  }
  return refs;
}

function bag(value: unknown): Record<string, unknown> | null {
  return typeof value === "object" && value !== null && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : null;
}

function textMember(value: unknown, key: string): string | null {
  const member = bag(value)?.[key];
  return typeof member === "string" ? member : null;
}

function numberMember(value: unknown, key: string): number | null {
  const member = bag(value)?.[key];
  return typeof member === "number" ? member : null;
}
