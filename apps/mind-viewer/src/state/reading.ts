// The reading path of one Mind: its three families, the passages behind each item and the
// judgment history. Every load reads MindCore again; nothing outlives the view that asked for it.
import type {
  CognitionView,
  EvidenceRef,
  MindHandle,
  MindcoreClient,
  PassageView,
  ProductionStateView,
  RunContributions,
} from "mindcore";
import type { UseClient } from "./minds";

/** The three families the reading column shows, in the order of its segments. */
export type FamilyKind = "memory" | "knowledge" | "cognition";

export const FAMILY_LABELS: Record<FamilyKind, string> = {
  memory: "记忆",
  knowledge: "知识",
  cognition: "认知",
};

/** What each family's valid-empty sentence calls it. A judgment is not a 认知. */
const EMPTY_NOUN: Record<FamilyKind, string> = {
  memory: "记忆",
  knowledge: "知识",
  cognition: "判断",
};

/** The largest page each family read answers; this reader never asks for more. */
const MEMORY_PAGE = 100;
const KNOWLEDGE_PAGE = 512;

/** The mark the latest run puts on the item it settled or revised. */
export type ItemTag = "new" | "revised";

/** One passage, cut from the exact bytes of a pinned document version. */
export interface Passage {
  path: string | null;
  text: string;
}

/** The earlier judgment a current one revises. */
export interface PriorJudgment {
  statement: string;
  date: string;
  evidence: EvidenceRef[];
}

/** One earlier version of a superseded Knowledge fact, stored under `extensions.mindcore.prior_versions`. */
export interface PriorKnowledgeVersion {
  text: string;
  date: string | null;
  path: string | null;
  evidence: EvidenceRef[];
  entryId?: string;
}

/** One item of a family as the column shows it. */
export interface ReadingItem {
  /** The stored identity: a key and the run lookup, never shown on the reading path. */
  id: string;
  text: string;
  /** The date settlement wrote, or null for a record settled before the reference set. */
  date: string | null;
  /** The path of its first passage, or null when it has none to show. */
  path: string | null;
  /** The fact references settlement stored; empty for a record without any. */
  evidence: EvidenceRef[];
  /** Set when the latest run settled or revised this item. */
  tag: ItemTag | null;
  /** The judgment this one revises; only a current judgment carries one. */
  prior: PriorJudgment | null;
  /** Optimistic-concurrency revision of a Knowledge entry; never rendered on the reading path. */
  revision?: number | null;
  /** Stored provenance anchor of a Knowledge entry, preserved across supersede. */
  sourceAnchor?: unknown | null;
  /** Stored entry type of a Knowledge entry (e.g. `"fact"`). */
  entryType?: string;
  /** Stored canonical name of a Knowledge entry. */
  canonicalName?: string;
  /** Earlier versions recorded when a Knowledge fact superseded previous ones. */
  priorVersions?: PriorKnowledgeVersion[];
}

/** What one family read answered. */
export interface FamilyView {
  items: ReadingItem[];
  production: ProductionStateView;
}

/** The sentence a failed read shows instead of an empty family. */
export const READING_FAILED = "现在无法读取这个 Mind 的内容，请再试一次。";

/** The family's own valid-empty sentence: an analysed Mind that holds nothing in it. */
export function emptySentence(kind: FamilyKind, name: string): string {
  return `已分析的文档里没有属于${name}视角的${EMPTY_NOUN[kind]}。`;
}

/** Whether an item belongs to the latest run's own scope. */
export function belongsToLatestRun(item: ReadingItem): boolean {
  return item.tag !== null;
}

/** The count a status line names: 等 N 处 for an item, 依据 N 处 for a judgment. */
export function evidenceCount(kind: FamilyKind, item: ReadingItem): string | null {
  if (item.evidence.length === 0) {
    return null;
  }
  if (kind === "cognition") {
    return `依据 ${item.evidence.length} 处`;
  }
  return item.evidence.length > 1 ? `等 ${item.evidence.length} 处` : null;
}

/** One family of `handle`'s Mind, with the completed latest run's marks when `runId` names it. */
export async function readFamily(
  handle: MindHandle,
  kind: FamilyKind,
  runId: string | null,
): Promise<ReadingItem[]> {
  const contributions = runId === null ? null : await handle.runContributions(runId);
  const items = await readers[kind](handle, contributions);
  // Many rows can cite one document. Its display path is stable for that pinned version.
  const paths = new Map<string, string | null>();
  for (const item of items) {
    const first = item.evidence[0];
    if (!first) continue;
    const key = `${first.documentId}:${first.version}`;
    let path = paths.get(key);
    if (path === undefined) {
      path = (await passageFor(handle, first)).path ?? null;
      paths.set(key, path);
    }
    item.path = path;
  }
  return items;
}

/** How a load reaches its Mind: the window's own open client, or one it opens for this call. */
export interface ReadingAccess {
  /** The client the window already holds, so reading never competes with a running analysis. */
  client?: MindcoreClient | null;
  useClient?: UseClient;
}

// Each native engine mounts one window; its lists and disclosures borrow the same owner.
let windowSession: UseClient | undefined;

export function attachReader(session: UseClient) {
  windowSession = session;
}

/** Case-insensitive trimmed multi-token AND match across statement text, path, and date. */
export function matchesReadingQuery(item: ReadingItem, query: string): boolean {
  const trimmed = query.trim().toLowerCase();
  if (trimmed.length === 0) return true;
  const tokens = trimmed.split(/\s+/).filter((token) => token.length > 0);
  const haystack = [item.text, item.path ?? "", item.date ?? ""].join("\n").toLowerCase();
  return tokens.every((token) => haystack.includes(token));
}

/** Filters items in one family with `matchesReadingQuery`. */
export function filterReadingItems(items: ReadingItem[], query: string): ReadingItem[] {
  if (query.trim().length === 0) return items;
  return items.filter((item) => matchesReadingQuery(item, query));
}

/** Counts matching items in the other families while searching. */
export function countCrossTabHits(
  byFamily: Record<FamilyKind, ReadingItem[]>,
  active: FamilyKind,
  query: string,
): { family: FamilyKind; label: string; count: number }[] {
  if (query.trim().length === 0) return [];
  const order: FamilyKind[] = ["memory", "knowledge", "cognition"];
  const hits: { family: FamilyKind; label: string; count: number }[] = [];
  for (const family of order) {
    if (family === active) continue;
    const count = filterReadingItems(byFamily[family] ?? [], query).length;
    if (count > 0) {
      hits.push({ family, label: FAMILY_LABELS[family], count });
    }
  }
  return hits;
}

/**
 * Runs `work` on one handle of `mindId`.
 *
 * A client the caller already holds is reused, so a window whose analysis owns the store keeps
 * reading; without one, this call opens the client and closes it afterwards.
 */
export async function withMindHandle<T>(
  mindId: string,
  work: (handle: MindHandle) => Promise<T>,
  access: ReadingAccess,
): Promise<T> {
  async function read(client: MindcoreClient) {
    const handle = await client.openMind(mindId);
    try {
      return await work(handle);
    } finally {
      handle.close();
    }
  }
  if (access.client) return read(access.client);
  const borrow = access.useClient ?? windowSession;
  if (!borrow) throw new Error("The reader has no window session");
  return borrow(read);
}

/** One family of `mindId`'s Mind, read over `access` and closed within this call. */
export async function loadFamily(
  mindId: string,
  kind: FamilyKind,
  runId: string | null,
  access: ReadingAccess = {},
): Promise<FamilyView> {
  return withMindHandle(mindId, async (handle) => {
    // Each load opens a fresh handle; its summary is authorized for the same principal as the list.
    const { production } = handle.info();
    if (production.kind === "unavailable") throw new ReadingShapeError("production is unavailable");
    // Run marks belong only to the completed latest run.
    const latest = production.run;
    const completedRun = runId !== null && latest?.state === "completed" && latest.runId === runId
      ? runId
      : null;
    return { production, items: await readFamily(handle, kind, completedRun) };
  }, access);
}

/** The passages of one reference set, each cut from its own pinned bytes. */
export async function readPassages(
  handle: MindHandle,
  evidence: EvidenceRef[],
): Promise<Passage[]> {
  const passages: Passage[] = [];
  for (const reference of evidence) {
    const passage = await passageFor(handle, reference);
    passages.push({ path: passage.path ?? null, text: passage.text });
  }
  return passages;
}

/** The passages of one item, read over `access` and closed within this call. */
export async function loadPassages(
  mindId: string,
  evidence: EvidenceRef[],
  access: ReadingAccess = {},
): Promise<Passage[]> {
  return withMindHandle(mindId, (handle) => readPassages(handle, evidence), access);
}

const readers = { memory: readMemory, knowledge: readKnowledge, cognition: readCognition };

async function readMemory(
  handle: MindHandle,
  contributions: RunContributions | null,
): Promise<ReadingItem[]> {
  const items: ReadingItem[] = [];
  let cursor: string | null = null;
  do {
    const page = await handle.recordsList({ profileSubject: true, limit: MEMORY_PAGE, cursor });
    for (const record of page.records) {
      items.push({
        id: record.recordId,
        text: requiredText(record.content, "text", "a memory record"),
        date: quoteDate(record.provenance),
        path: null,
        evidence: record.evidence ?? [],
        tag: contributions?.memoryRecordIds.includes(record.recordId) ? "new" : null,
        prior: null,
      });
    }
    cursor = page.nextCursor ?? null;
  } while (cursor !== null);
  return items;
}

async function readKnowledge(
  handle: MindHandle,
  contributions: RunContributions | null,
): Promise<ReadingItem[]> {
  const items: ReadingItem[] = [];
  let cursor: string | null = null;
  do {
    const page = await handle.knowledgeListPage({ limit: KNOWLEDGE_PAGE, cursor });
    for (const entry of page.entries) {
      // The collection also holds the cognition carrier; only a settled perspective fact is 知识.
      if (entry.entryType !== "fact") {
        continue;
      }
      items.push({
        id: entry.entryId,
        text: requiredText(entry.body, "summary", "a knowledge entry"),
        date: quoteDate(entry.sourceAnchor),
        path: null,
        evidence: entry.evidence ?? [],
        tag: contributions?.knowledgeEntryIds.includes(entry.entryId) ? "new" : null,
        prior: null,
        revision: entry.revision ?? null,
        sourceAnchor: entry.sourceAnchor ?? null,
        entryType: entry.entryType,
        canonicalName: entry.canonicalName,
        priorVersions: priorVersionsOf(entry.extensions),
      });
    }
    cursor = page.nextCursor ?? null;
  } while (cursor !== null);
  return items;
}

async function readCognition(
  handle: MindHandle,
  contributions: RunContributions | null,
): Promise<ReadingItem[]> {
  const cognition: CognitionView | null = await handle.cognitionRead();
  if (cognition === null) {
    return [];
  }
  // MindState selects the current records. Only the history supplies evidence and append positions.
  const groups = bag(bag(cognition.mindState)?.["cognition"])?.["items"];
  if (!Array.isArray(groups)) {
    throw new ReadingShapeError("the current cognition projection is missing");
  }
  const history = new Map<string, number>();
  cognition.records.forEach((record, index) => {
    history.set(requiredText(record, "record_id", "a cognition record"), index);
  });
  const items: ReadingItem[] = [];
  for (const group of groups) {
    const id = requiredText(bag(group)?.["selection"], "selected_record_id", "a current selection");
    const index = history.get(id);
    if (index === undefined) {
      throw new ReadingShapeError("the selected record is missing from the authorized history");
    }
    const entry = judgment(cognition.records[index]);
    if (entry === null) {
      continue;
    }
    let earlier = null;
    if (entry.supersedes !== null) {
      const previous = history.get(entry.supersedes);
      if (previous === undefined || previous >= index) {
        throw new ReadingShapeError("the superseded judgment is missing from earlier history");
      }
      earlier = judgment(cognition.records[previous]);
      if (earlier === null || earlier.target !== entry.target) {
        throw new ReadingShapeError("the superseded record is not a judgment about this target");
      }
    }
    items.push({
      id: entry.id,
      text: entry.statement,
      date: entry.date,
      path: null,
      evidence: entry.evidence,
      tag: tagOf(contributions, index),
      prior: earlier,
    });
  }
  return items;
}

/** One stored judgment, narrowed from the carrier's record at this position. */
interface Judgment {
  id: string;
  target: string;
  statement: string;
  date: string;
  evidence: EvidenceRef[];
  supersedes: string | null;
}

/** The run mark of the judgment at `index`, one of the carrier positions `runContributions` names. */
function tagOf(contributions: RunContributions | null, index: number): ItemTag | null {
  if (contributions === null) {
    return null;
  }
  if (contributions.revisedCognitionAppendSeqs.includes(index)) {
    return "revised";
  }
  return contributions.cognitionAppendSeqs.includes(index) ? "new" : null;
}

/** One carrier record as a judgment, or null for a record that is not one. */
function judgment(record: unknown): Judgment | null {
  const object = bag(record);
  const metadata = bag(bag(object?.["extensions"])?.["mindcore"]);
  // Settlement marks a perspective judgment with its date reference; nothing else is 认知.
  if (object === null || metadata === null || bag(metadata["as_of_span"]) === null) {
    return null;
  }
  const id = textMember(object, "record_id");
  const target = textMember(bag(object["target"]), "target_id");
  const statement = textMember(metadata, "statement");
  const date = textMember(metadata, "as_of");
  if (id === null || target === null || statement === null || date === null) {
    throw new ReadingShapeError("a judgment record carries no id, target, statement or date");
  }
  return {
    id,
    target,
    statement,
    date,
    evidence: evidenceOf(object["evidence"]),
    supersedes: textMember(metadata, "supersedes"),
  };
}

function passageFor(handle: MindHandle, reference: EvidenceRef): Promise<PassageView> {
  return handle.sourcePassage({
    entryId: reference.documentId,
    version: reference.version,
    byteStart: reference.byteStart,
    byteEnd: reference.byteEnd,
  });
}

/** A stored record this reader cannot narrow: a failure to show, never an empty family. */
class ReadingShapeError extends Error {}

/** One bag of a stored JSON value, or null for anything else. */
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

function requiredText(value: unknown, key: string, what: string): string {
  const found = textMember(value, key);
  if (found === null) {
    throw new ReadingShapeError(`${what} carries no textual ${key}`);
  }
  return found;
}

/** The settlement's date reference, wherever the record nests it. */
function quoteSpan(value: unknown): Record<string, unknown> | null {
  if (Array.isArray(value)) {
    for (const nested of value) {
      const found = quoteSpan(nested);
      if (found !== null) {
        return found;
      }
    }
    return null;
  }
  const object = bag(value);
  if (object === null) {
    return null;
  }
  const own = bag(object["quote_span"]);
  if (own !== null) {
    return own;
  }
  for (const nested of Object.values(object)) {
    const found = quoteSpan(nested);
    if (found !== null) {
      return found;
    }
  }
  return null;
}

/** The date settlement wrote into a record's reference set, if it carries one. */
export function quoteDate(value: unknown): string | null {
  const span = quoteSpan(value);
  return span === null ? null : textMember(span, "as_of");
}

/** Parses `extensions.mindcore.prior_versions` safely, ignoring malformed entries. */
function priorVersionsOf(extensions: unknown): PriorKnowledgeVersion[] {
  const raw = bag(bag(extensions)?.["mindcore"])?.["prior_versions"];
  if (!Array.isArray(raw)) return [];
  const versions: PriorKnowledgeVersion[] = [];
  for (const item of raw) {
    const object = bag(item);
    const text = textMember(object, "text");
    if (object === null || text === null) continue;
    const entryId = textMember(object, "entryId") ?? undefined;
    let evidence: EvidenceRef[] = [];
    try {
      evidence = evidenceOf(object["evidence"]);
    } catch {
      evidence = [];
    }
    versions.push({
      text,
      date: textMember(object, "date"),
      path: textMember(object, "path"),
      evidence,
      ...(entryId !== undefined ? { entryId } : {}),
    });
  }
  return versions;
}

/** A projected reference set, narrowed to its five members. */
function evidenceOf(value: unknown): EvidenceRef[] {
  if (value === null || value === undefined) {
    return [];
  }
  if (!Array.isArray(value)) {
    throw new ReadingShapeError("a reference set is not a list");
  }
  return value.map((reference) => {
    const object = bag(reference);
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
      throw new ReadingShapeError("a reference carries no document, version, span or digest");
    }
    return { documentId, version, byteStart, byteEnd, digest };
  });
}
