// Workbench state layer for Mind Viewer: deterministic three-layer Agent Context Preview,
// pending candidate review queue (supporting Option 2a pure-SQLite review in `shared_sqlite`),
// kernel-backed Knowledge history/withdrawn lists and quiet Memory/Knowledge corrections.
import { MindcoreClient } from "mindcore";
import type {
  EvidenceRef,
  FrameProcedureView,
  FrameRuleView,
  KnowledgeEntryView,
  MemoryCandidateView,
  MemoryRecordView,
  MindHandle,
} from "mindcore";
import {
  quoteDate,
  withMindHandle,
  type PriorKnowledgeVersion,
  type ReadingAccess,
  type ReadingItem,
} from "./reading";
import { normalizeAccessMode } from "./minds";
import type { EmbedderBridge, FrameVectorQueryLike } from "./embedder";

export type { PriorKnowledgeVersion };

/** Budget preset for the Agent Context Preview panel. */
export type ContextBudgetPreset = "compact" | "standard";

/** Source family label for one item admitted into the context preview. */
export type ContextPreviewSource =
  | "memory"
  | "knowledge"
  | "rule"
  | "procedure"
  | "cognition";

/** One readable item admitted into an Agent Context Preview (no raw IDs, scores, or cursors). */
export interface ContextPreviewItem {
  key: string;
  text: string;
  source: ContextPreviewSource;
  path: string | null;
  date: string | null;
  /** True when the item came from a `manual_note` provenance. */
  manual?: boolean;
}

/** Honest retrieval channel readiness and mode shown beside the preview. */
export interface ContextPreviewRetrieval {
  mode: "hybrid" | "keyword";
  enabled: boolean;
  fallback: boolean;
  fallbackReason: "unreachable" | "vector-unavailable" | null;
  endpoint: string | null;
  readiness: { lexical: string; vector: string; truncated: number } | null;
  reindexed: "done" | "failed" | "skipped";
}

/** What the Agent Context Preview renders for one Mind, query, and budget preset. */
export interface ContextPreviewView {
  preset: ContextBudgetPreset;
  hardConstraints: ContextPreviewItem[];
  cognition: ContextPreviewItem[];
  budgetedHits: ContextPreviewItem[];
  truncated: boolean;
  empty: boolean;
  retrieval: ContextPreviewRetrieval;
}

/** Optional embedder inputs for the context preview. */
export interface ContextPreviewOptions {
  embedder?: EmbedderBridge;
  embedderEndpoint?: string | null;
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

/** One revoked Knowledge entry read from the kernel's retired list. */
export interface WithdrawnKnowledgeItem {
  entryId: string;
  text: string;
  date: string | null;
  path: string | null;
  withdrawnAt: string;
  revision: number;
  evidence: EvidenceRef[];
}

/** One tombstoned Memory record read from the kernel's tombstone-inclusive list. */
export interface WithdrawnMemoryItem {
  recordId: string;
  text: string;
  withdrawnAt: string;
  revision: number;
}

/** Result of replacing one Knowledge fact with a newer statement. */
export interface SupersedeKnowledgeResult {
  entryId: string;
  revision: number;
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
const WITHDRAWN_MEMORY_PAGE_LIMIT = 100;
const RETIRED_KNOWLEDGE_PAGE_LIMIT = 512;
const WITHDRAWN_MEMORY_FALLBACK_TEXT = "已撤回的记忆";
const MANUAL_NOTE_FALLBACK = "手动补充";
const DEFAULT_COUNTERPARTY = "viewer_preview";
const DEFAULT_SCENE_CTX = "";
const RECALL_SELECTION_ALL = { mode: "subject_all" };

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

/** Settled record writes and reviews use the journal-less runner when the client would journal. */
function settleAccess(access: ReadingAccess): ReadingAccess {
  const review = access.useClient?.review;
  if (!review) return access;
  const client = access.client;
  if (!client) return { useClient: review };
  return normalizeAccessMode(client.accessMode()) === "shared_sqlite" ? { useClient: review } : access;
}

/**
 * Loads a deterministic Agent Context Preview with Knowledge ordered by `frame.facts` and Memory
 * from `frame.m2` supplemented by `recallContext` records (frame m2 omits unanchored Memory).
 */
export async function loadContextPreview(
  mindId: string,
  query: string,
  preset: ContextBudgetPreset,
  access: ReadingAccess = {},
  options: ContextPreviewOptions = {},
): Promise<ContextPreviewView> {
  const config = CONTEXT_BUDGETS[preset];
  const trimmedQuery = query.trim();
  const embedder = options.embedder;
  const enabled = Boolean(embedder);
  const accessMode = normalizeAccessMode(access.client?.accessMode() ?? "");

  let vectorQuery: FrameVectorQueryLike | null = null;
  let embedFailed = false;
  if (embedder && trimmedQuery.length > 0) {
    try {
      vectorQuery = await embedder.embedQuery(trimmedQuery);
    } catch {
      vectorQuery = null;
    }
    embedFailed = vectorQuery === null;
  }

  return withMindHandle(mindId, async (handle) => {
    let reindexed: ContextPreviewRetrieval["reindexed"] = "skipped";
    if (embedder && trimmedQuery.length > 0 && accessMode !== "read_only") {
      try {
        await handle.reindexVectors();
        reindexed = "done";
      } catch {
        reindexed = "failed";
      }
    }

    const subject = await resolvePreviewSubject(handle, mindId);
    const now = new Date().toISOString();
    const recallInput = {
      subject,
      selection: RECALL_SELECTION_ALL,
      maxItems: config.maxItems,
      maxBytes: config.maxTokens,
      ...(trimmedQuery.length > 0 ? { query: trimmedQuery } : {}),
    };
    const retrieval = vectorQuery
      ? {
          text: trimmedQuery,
          query: { vector: vectorQuery.vector, identity: vectorQuery.identity },
          k: config.k,
          perDocumentCap: config.perDocumentCap,
        }
      : {
          text: trimmedQuery,
          k: config.k,
          perDocumentCap: config.perDocumentCap,
        };

    const [frame, pack] = await Promise.all([
      handle.assembleMindFrame({
        recall: recallInput,
        counterpartyId: DEFAULT_COUNTERPARTY,
        sceneCtx: DEFAULT_SCENE_CTX,
        retrieval,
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

    const cognition = parseFrameCognition(frame.cognition);

    const paths = new Map<string, string | null>();
    const budgetedHits: ContextPreviewItem[] = [];
    const packRecords = new Map<string, MemoryRecordView>();
    for (const record of pack.records) {
      if (!packRecords.has(record.recordId)) packRecords.set(record.recordId, record);
    }
    const packKnowledge = new Map<string, KnowledgeEntryView>();
    for (const entry of pack.knowledge) {
      if (!packKnowledge.has(entry.entryId)) packKnowledge.set(entry.entryId, entry);
    }

    async function pushMemoryHit(
      key: string,
      recordId: string,
      frameItem: Record<string, unknown> | null,
      record: MemoryRecordView | undefined,
    ): Promise<void> {
      const text =
        (frameItem ? textMember(bag(frameItem["body"]), "text") : null) ??
        (record ? textMember(bag(record.content), "text") : null);
      if (text === null || text.trim().length === 0) return;
      const anchor = frameItem?.["anchor"];
      const path = record ? await resolveFirstPath(handle, paths, record.evidence ?? []) : null;
      const manual = record
        ? isManualMemoryRecord(record)
        : isManualProvenance(bag(anchor)?.["extensions"]);
      budgetedHits.push({
        key,
        text,
        source: "memory",
        path,
        date: quoteDate(record?.provenance) ?? quoteDate(anchor),
        ...(manual ? { manual: true } : {}),
      });
      seenMemoryIds.add(recordId);
    }

    // `frame.m2` omits unanchored Memory: emit frame Memory first, then ranked pack.records.
    const seenMemoryIds = new Set<string>();
    for (const rawItem of frame.m2) {
      const item = bag(rawItem);
      if (textMember(item, "source") !== "memory") continue;
      const recordId = textMember(item, "record_id") ?? textMember(item, "recordId");
      if (recordId === null || seenMemoryIds.has(recordId)) continue;
      await pushMemoryHit(`memory:${recordId}`, recordId, item, packRecords.get(recordId));
    }
    for (const record of pack.records) {
      if (seenMemoryIds.has(record.recordId)) continue;
      await pushMemoryHit(`memory:${record.recordId}`, record.recordId, null, record);
    }

    // Knowledge hits follow `frame.facts` order; never append pack-external Knowledge entries.
    const seenKnowledge = new Set<string>();
    for (const rawFact of frame.facts) {
      const fact = bag(rawFact);
      const entryId = textMember(fact, "entry_id") ?? textMember(fact, "entryId");
      if (entryId !== null) {
        const key = `knowledge:${entryId}`;
        if (seenKnowledge.has(key)) continue;
        let entry = packKnowledge.get(entryId);
        if (entry === undefined) {
          try {
            entry = await handle.knowledgeGet(entryId);
          } catch {
            entry = undefined;
          }
        }
        const text =
          (entry ? textMember(bag(entry.body), "summary") : null) ??
          textMember(fact, "summary") ??
          textMember(bag(fact?.["body"]), "summary");
        if (text === null || text.trim().length === 0) continue;
        seenKnowledge.add(key);
        const path = entry ? await resolveFirstPath(handle, paths, entry.evidence ?? []) : null;
        const manual = entry ? isManualKnowledgeEntry(entry) : isManualFact(fact);
        budgetedHits.push({
          key,
          text,
          source: "knowledge",
          path,
          date: quoteDate(entry?.sourceAnchor) ?? quoteDate(fact),
          ...(manual ? { manual: true } : {}),
        });
        continue;
      }
      const text =
        textMember(fact, "summary") ??
        textMember(bag(fact?.["body"]), "summary") ??
        textMember(fact, "text");
      if (text === null || text.trim().length === 0) continue;
      const key = `knowledge:${textMember(fact, "source_id") ?? text}`;
      if (seenKnowledge.has(key)) continue;
      seenKnowledge.add(key);
      budgetedHits.push({
        key,
        text,
        source: "knowledge",
        path: null,
        date: quoteDate(fact),
        ...(isManualFact(fact) ? { manual: true } : {}),
      });
    }

    const truncatedEntries = frame.completenessFlags.truncated.filter(
      (entry) => !entry.startsWith("unavailable:"),
    );
    const truncated =
      truncatedEntries.length > 0 ||
      frame.completenessFlags.overflowHalt;
    const empty =
      hardConstraints.length === 0 &&
      cognition.length === 0 &&
      budgetedHits.length === 0;
    const rawReadiness = frame.completenessFlags.retrievalReadiness ?? null;
    const readiness = rawReadiness === null
      ? null
      : {
          lexical: rawReadiness.lexical,
          vector: rawReadiness.vector,
          truncated: rawReadiness.truncated,
        };
    const mode = readiness?.vector === "served" ? "hybrid" : "keyword";
    const fallback = enabled && trimmedQuery.length > 0 && mode !== "hybrid";
    const fallbackReason = fallback ? (embedFailed ? "unreachable" : "vector-unavailable") : null;

    return {
      preset,
      hardConstraints,
      cognition,
      budgetedHits,
      truncated,
      empty,
      retrieval: {
        mode,
        enabled,
        fallback,
        fallbackReason,
        endpoint: options.embedderEndpoint ?? null,
        readiness,
        reindexed,
      },
    };
  }, access);
}

/** Parses the selected current judgment of each frame cognition item into preview items. */
function parseFrameCognition(value: unknown): ContextPreviewItem[] {
  const items = bag(bag(value)?.["cognition"])?.["items"];
  if (!Array.isArray(items)) return [];
  const out: ContextPreviewItem[] = [];
  for (const item of items) {
    const itemBag = bag(item);
    const selectedId = textMember(bag(itemBag?.["selection"]), "selected_record_id");
    if (selectedId === null) continue;
    const assessments = itemBag?.["assessments"];
    if (!Array.isArray(assessments)) continue;
    const assessment = assessments
      .map(bag)
      .find((candidate) => textMember(candidate, "record_id") === selectedId);
    if (assessment === null || assessment === undefined) continue;
    const metadata = bag(bag(assessment["extensions"])?.["mindcore"]);
    const statement = textMember(metadata, "statement");
    if (statement === null || statement.trim().length === 0) continue;
    out.push({
      key: `cognition:${selectedId}`,
      text: statement,
      source: "cognition",
      path: null,
      date: textMember(metadata, "as_of"),
    });
  }
  return out;
}

function isManualProvenance(value: unknown): boolean {
  const mindcore = bag(value)?.["mindcore"];
  return textMember(mindcore, "provenance_kind") === "manual_note";
}

function isManualKnowledgeEntry(entry: KnowledgeEntryView): boolean {
  if (isManualProvenance(entry.extensions)) return true;
  const anchor = bag(entry.sourceAnchor);
  return isManualProvenance(anchor?.["extensions"]);
}

function isManualFact(fact: Record<string, unknown> | null): boolean {
  return isManualProvenance(fact?.["extensions"]);
}

function isManualMemoryRecord(record: MemoryRecordView): boolean {
  if (isManualProvenance(record.extensions)) return true;
  const provenance = bag(record.provenance);
  if (isManualProvenance(provenance?.["extensions"])) return true;
  const anchors = provenance?.["anchors"];
  if (!Array.isArray(anchors)) return false;
  return anchors.some((anchor) => isManualProvenance(bag(anchor)?.["extensions"]));
}

/**
 * Loads one Knowledge fact's persisted supersession history (newest predecessor first), read
 * from the kernel chain. A cycle or truncated walk returns the available predecessors as-is.
 */
export async function loadKnowledgeHistory(
  mindId: string,
  entryId: string,
  access: ReadingAccess = {},
): Promise<PriorKnowledgeVersion[]> {
  return withMindHandle(mindId, async (handle) => {
    const chain = await handle.knowledgeHistory(entryId);
    const paths = new Map<string, string | null>();
    const predecessors = chain.nodes.filter((node) => node.entryId !== entryId).reverse();
    const versions: PriorKnowledgeVersion[] = [];
    for (const node of predecessors) {
      const entry = node.entry;
      const text = textMember(bag(entry.body), "summary");
      if (text === null) continue;
      const evidence = entry.evidence ?? [];
      const path = await resolveFirstPath(handle, paths, evidence);
      versions.push({
        text,
        date: quoteDate(entry.sourceAnchor),
        path,
        evidence,
        entryId: node.entryId,
      });
    }
    return versions;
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
 * Replaces one live Knowledge fact with `newStatement`, preserving its `sourceAnchor`.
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
    const newEntryId = `ke_fact_${crypto.randomUUID().replace(/-/g, "")}`;
    const entry = {
      schema_version: 1,
      entry_id: newEntryId,
      entry_type: target.entryType ?? "fact",
      canonical_name: target.canonicalName ?? "record",
      status: "confirmed",
      body: { summary: trimmed },
      extensions: {},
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
    };
  }, access);
}

/** Revokes one live Knowledge fact; the kernel's retired list carries it afterwards. */
export async function revokeKnowledgeItem(
  mindId: string,
  target: ReadingItem,
  access: ReadingAccess = {},
): Promise<RevokeKnowledgeResult> {
  return withMindHandle(mindId, async (handle) => {
    const result = await handle.revokeKnowledge({
      idempotencyKey: `viewer-revoke-${crypto.randomUUID()}`,
      entryId: target.id,
      expectedBaseRevision: target.revision ?? undefined,
    });

    return {
      entryId: result.entryId,
      revision: result.revision,
      withdrawn: {
        entryId: target.id,
        text: target.text,
        date: target.date,
        path: target.path,
        withdrawnAt: new Date().toISOString(),
        revision: result.revision,
        evidence: target.evidence,
      },
    };
  }, access);
}

/**
 * Reads the kernel's retired Knowledge entries and keeps only explicitly revoked ones
 * (`revokedAt != null`), in the authority's ascending entry-id retired order.
 */
export async function loadWithdrawnKnowledge(
  mindId: string,
  access: ReadingAccess = {},
): Promise<WithdrawnKnowledgeItem[]> {
  return withMindHandle(mindId, async (handle) => {
    const paths = new Map<string, string | null>();
    const items: WithdrawnKnowledgeItem[] = [];
    let cursor: string | null = null;
    do {
      const page = await handle.listRetiredKnowledge(RETIRED_KNOWLEDGE_PAGE_LIMIT, cursor);
      for (const retired of page.entries) {
        if (retired.revokedAt === null || retired.revokedAt === undefined) continue;
        const entry = retired.entry;
        const text = textMember(bag(entry.body), "summary") ?? "";
        const evidence = entry.evidence ?? [];
        const path = await resolveFirstPath(handle, paths, evidence);
        items.push({
          entryId: retired.entryId,
          text,
          date: null,
          path,
          withdrawnAt: retired.revokedAt,
          revision: retired.revision,
          evidence,
        });
      }
      cursor = page.nextCursor ?? null;
    } while (cursor !== null);
    return items;
  }, access);
}

/**
 * Reads tombstoned Memory records from the kernel's tombstone-inclusive list.
 *
 * A missing admin grant answers `{ items: [], restricted: true }` instead of an empty list.
 */
export async function loadWithdrawnMemory(
  mindId: string,
  access: ReadingAccess = {},
): Promise<{ items: WithdrawnMemoryItem[]; restricted: boolean }> {
  return withMindHandle(mindId, async (handle) => {
    const items: WithdrawnMemoryItem[] = [];
    let cursor: string | null = null;
    try {
      do {
        const page = await handle.recordsList({
          profileSubject: true,
          includeTombstoned: true,
          limit: WITHDRAWN_MEMORY_PAGE_LIMIT,
          cursor,
        });
        for (const record of page.records) {
          const tombstone = bag(record.tombstone);
          if (tombstone === null) continue;
          const contentText = textMember(bag(record.content), "text");
          const text =
            contentText !== null && contentText.trim().length > 0
              ? contentText
              : WITHDRAWN_MEMORY_FALLBACK_TEXT;
          const withdrawnAt =
            textMember(tombstone, "deleted_at") ??
            textMember(tombstone, "deletedAt") ??
            record.updatedAt;
          items.push({
            recordId: record.recordId,
            text,
            withdrawnAt,
            revision: record.revision,
          });
        }
        cursor = page.nextCursor ?? null;
      } while (cursor !== null);
    } catch (error) {
      if (isNotAuthorized(error)) {
        return { items: [], restricted: true };
      }
      throw error;
    }
    return { items, restricted: false };
  }, access);
}

/** Updates one Memory record's text under optimistic concurrency; conflicts rethrow raw. */
export async function updateMemoryRecord(
  mindId: string,
  target: ReadingItem,
  newText: string,
  access: ReadingAccess = {},
): Promise<{ recordId: string; revision: number }> {
  const trimmed = newText.trim();
  if (trimmed.length === 0) {
    throw new Error("memory text must not be empty");
  }
  if (target.revision === undefined || target.revision === null) {
    throw new Error("target memory item is missing its revision");
  }
  const expectedRevision = target.revision;
  return withMindHandle(mindId, async (handle) => {
    const result = await handle.updateRecord({
      idempotencyKey: `viewer-memory-update-${crypto.randomUUID()}`,
      recordId: target.id,
      expectedRevision,
      content: { text: trimmed },
    });
    return { recordId: result.recordId, revision: result.revision };
  }, settleAccess(access));
}

/** Tombstones one Memory record under optimistic concurrency; conflicts rethrow raw. */
export async function deleteMemoryRecord(
  mindId: string,
  target: ReadingItem,
  access: ReadingAccess = {},
): Promise<{ recordId: string }> {
  if (target.revision === undefined || target.revision === null) {
    throw new Error("target memory item is missing its revision");
  }
  const expectedRevision = target.revision;
  return withMindHandle(mindId, async (handle) => {
    const result = await handle.deleteRecord({
      idempotencyKey: `viewer-memory-delete-${crypto.randomUUID()}`,
      recordId: target.id,
      expectedRevision,
      reason: "在 Mind Viewer 中撤回",
    });
    return { recordId: result.recordId };
  }, settleAccess(access));
}

/**
 * Adds one manual Memory note through `capture` with `manual_note` provenance (zero byte spans)
 * and promotes each returned candidate into a live Memory record.
 */
export async function addMemoryNote(
  mindId: string,
  text: string,
  note: string,
  access: ReadingAccess = {},
): Promise<{ candidateIds: string[]; recordIds: string[] }> {
  const trimmed = text.trim();
  if (trimmed.length === 0) {
    throw new Error("memory note text must not be empty");
  }
  return withMindHandle(mindId, async (handle) => {
    const subject = await resolvePreviewSubject(handle, mindId);
    const authorId = handle.principalId;
    const noteText = note.trim() || MANUAL_NOTE_FALLBACK;
    const captured = await handle.capture({
      idempotencyKey: `viewer-manual-capture-${crypto.randomUUID()}`,
      subject,
      text: trimmed,
      kindHint: "fact",
      extensions: {
        mindcore: {
          provenance_kind: "manual_note",
          author_id: authorId,
          note: noteText,
        },
      },
    });
    const recordIds: string[] = [];
    for (const candidateId of captured.candidateIds) {
      const reviewed = await handle.review({
        idempotencyKey: `viewer-manual-review-${crypto.randomUUID()}`,
        candidateId,
        decision: { action: "promote" },
      });
      recordIds.push(...reviewed.recordIds);
    }
    return { candidateIds: captured.candidateIds, recordIds };
  }, settleAccess(access));
}

/** Adds one manual Knowledge fact with `manual_note` provenance and zero byte spans. */
export async function addKnowledgeNote(
  mindId: string,
  text: string,
  note: string,
  access: ReadingAccess = {},
): Promise<{ entryId: string; revision: number }> {
  const trimmed = text.trim();
  if (trimmed.length === 0) {
    throw new Error("knowledge note text must not be empty");
  }
  return withMindHandle(mindId, async (handle) => {
    const authorId = handle.principalId;
    const noteText = note.trim() || MANUAL_NOTE_FALLBACK;
    const entryId = `ke_fact_${crypto.randomUUID().replace(/-/g, "")}`;
    const provenance = {
      mindcore: {
        provenance_kind: "manual_note",
        author_id: authorId,
        note: noteText,
      },
    };
    const created = await handle.knowledgePut({
      idempotencyKey: `viewer-knowledge-note-${crypto.randomUUID()}`,
      entry: {
        schema_version: 1,
        entry_id: entryId,
        entry_type: "fact",
        canonical_name: "record",
        status: "confirmed",
        body: { summary: trimmed },
        source_anchor: {
          schema_version: 1,
          source_id: `manual:${authorId}`,
          extensions: provenance,
        },
        extensions: provenance,
      },
    });
    return {
      entryId: created.entry.entryId,
      revision: created.entry.revision ?? 1,
    };
  }, access);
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
