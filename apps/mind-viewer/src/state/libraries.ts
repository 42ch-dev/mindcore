// The viewer-local library state adapter: one typed wrapper over the
// `library-store` native module, plus the pure normalization, comparison and
// provenance helpers the workbench consumes. Nothing here imports `process`,
// touches the filesystem directly, or reaches an LLM.
import {
  LibraryStore,
  type LibraryHandle,
  type LibraryRunProvenance as NativeRunProvenance,
} from "library-store";

import {
  MAX_DOCUMENTS,
  REASONS,
  comparePaths,
  decodeSource,
  pathRefusal,
  type ExclusionReason,
} from "../intake/normalize";

/** One document in a library: its primary path, digest, size and aliases. */
export interface LibraryDocument {
  /** The first path the content appeared under. */
  path: string;
  /** The lowercase hex SHA-256 of the exact UTF-8 bytes. */
  digest: string;
  /** The exact byte size of the content. */
  bytes: number;
  /** Later paths the same content appeared under. */
  aliases: string[];
}

/** One item kept out of a library's admitted documents. */
export interface LibraryExcluded {
  /** The path the container named it by. */
  path: string;
  /** The declared size in bytes. */
  bytes: number;
  /** The exclusion reason code. */
  reason: string;
  /** The sentence a user reads for that reason. */
  sentence: string;
}

/** One library record: metadata, documents and excluded records. */
export interface LibraryRecord {
  id: string;
  name: string;
  description: string;
  documents: LibraryDocument[];
  excluded: LibraryExcluded[];
  createdAt: string;
  updatedAt: string;
}

/** One exact document text read from a library. */
export interface LibraryDocumentText {
  path: string;
  digest: string;
  text: string;
}

/** One search hit inside a library document. */
export interface LibrarySearchHit {
  path: string;
  digest: string;
  line: number;
  snippet: string;
}

/** One document handed to an upsert. */
export interface LibraryDocumentInput {
  path: string;
  text: string;
}

/** The documents and excluded records one upsert carries. */
export interface LibraryUpsertInput {
  documents: LibraryDocumentInput[];
  excluded: LibraryExcluded[];
}

/** The provenance one experiment run records. */
export interface LibraryRunInput {
  libraryId: string;
  mindId: string;
  runId: string;
  docDigests: string[];
  harness: string;
  tier: string;
  model: string;
  embedderConfig: Record<string, unknown>;
  selfLoopSummary?: string;
  note?: string;
}

/** One stored run record. */
export interface LibraryRunProvenance extends LibraryRunInput {
  id: string;
  createdAt: string;
}

/** The optional filters `listLibraryRuns` accepts; both given is an AND. */
export interface LibraryRunFilter {
  libraryId?: string;
  mindId?: string;
}

/** One Mind identity answer compared against a library document. */
export interface MindIdentityLike {
  digest: string;
  present: boolean;
  analyzed: boolean;
}

/** One library document's comparison with the Mind's identities. */
export interface LibraryDocComparison {
  path: string;
  digest: string;
  status: "alreadyAnalyzed" | "pending";
}

/** How a run's pinned corpus relates to its library's current documents. */
export interface CorpusMatchSummary {
  kind: "same" | "subset" | "diff";
  matched: number;
  total: number;
  sentence: string;
}

export type { LibraryHandle };

/** The viewer-local library root under one app data directory. */
export function libraryRootForDataDir(dataDir: string): string {
  const root = dataDir.replace(/\/+$/, "");
  if (root.length === 0) {
    throw new Error("the data directory cannot be empty");
  }
  return `${root}/libraries`;
}

/** Opens the viewer-local library store under `root`. */
export async function openLibraryStore(root: string): Promise<LibraryHandle> {
  return await LibraryStore.open(root);
}

/**
 * Admits the UTF-8 markdown and text files of one intake in the shared path
 * order, keeping exact content duplicates (the native store deduplicates by
 * digest). Every item kept out carries the shared reason and sentence.
 */
export function normalizeLibraryIntake(
  entries: readonly { path: string; bytes: Uint8Array }[],
): { documents: LibraryDocumentInput[]; excluded: LibraryExcluded[] } {
  const sorted = [...entries].sort((left, right) => comparePaths(left.path, right.path));
  const seen = new Set<string>();
  const documents: LibraryDocumentInput[] = [];
  const excluded: LibraryExcluded[] = [];
  const exclude = (path: string, bytes: number, reason: ExclusionReason) => {
    excluded.push({ path, bytes, reason, sentence: REASONS[reason] });
  };
  for (const entry of sorted) {
    const { path, bytes } = entry;
    if (seen.has(path)) {
      exclude(path, bytes.length, "duplicate");
      continue;
    }
    seen.add(path);
    const refusal = pathRefusal(path);
    if (refusal !== null) {
      exclude(path, bytes.length, refusal);
      continue;
    }
    if (bytes.length === 0) {
      exclude(path, bytes.length, "empty");
      continue;
    }
    const text = decodeSource(bytes);
    if (text === null) {
      exclude(path, bytes.length, "not_utf8");
      continue;
    }
    if (documents.length >= MAX_DOCUMENTS) {
      exclude(path, bytes.length, "entries");
      continue;
    }
    documents.push({ path, text });
  }
  return { documents, excluded };
}

/**
 * Compares a library's documents against the Mind's identities in library
 * order: a document is `alreadyAnalyzed` only when an identity with its digest
 * is both present and analyzed.
 */
export function compareLibraryToMind(
  library: LibraryRecord,
  identities: readonly MindIdentityLike[],
): LibraryDocComparison[] {
  const analyzed = new Set(
    identities
      .filter((identity) => identity.present && identity.analyzed)
      .map((identity) => identity.digest),
  );
  return library.documents.map((document): LibraryDocComparison => ({
    path: document.path,
    digest: document.digest,
    status: analyzed.has(document.digest) ? "alreadyAnalyzed" : "pending",
  }));
}

/**
 * Builds the provenance record sent with a run: digests deduplicated in
 * first-seen order, blank optional text omitted, and the embedder config kept
 * as given.
 */
export function buildRunProvenance(input: LibraryRunInput): LibraryRunInput {
  const provenance: LibraryRunInput = {
    libraryId: input.libraryId,
    mindId: input.mindId,
    runId: input.runId,
    docDigests: [...new Set(input.docDigests)],
    harness: input.harness,
    tier: input.tier,
    model: input.model,
    embedderConfig: input.embedderConfig,
  };
  if (input.selfLoopSummary !== undefined && input.selfLoopSummary.trim() !== "") {
    provenance.selfLoopSummary = input.selfLoopSummary;
  }
  if (input.note !== undefined && input.note.trim() !== "") {
    provenance.note = input.note;
  }
  return provenance;
}

/**
 * Summarizes how a run's pinned corpus relates to the library's current
 * digest set: identical, a proper subset, or different.
 */
export function summarizeCorpusMatch(
  library: LibraryRecord,
  run: Pick<LibraryRunProvenance, "docDigests">,
): CorpusMatchSummary {
  const libraryDigests = new Set(library.documents.map((document) => document.digest));
  const runDigests = new Set(run.docDigests);
  let matched = 0;
  for (const digest of runDigests) {
    if (libraryDigests.has(digest)) matched += 1;
  }
  const total = libraryDigests.size;
  const subset = runDigests.size <= total && matched === runDigests.size;
  if (subset && runDigests.size === total) {
    return { kind: "same", matched, total, sentence: "同源语料 100% 一致" };
  }
  if (subset) {
    return {
      kind: "subset",
      matched,
      total,
      sentence: `同源语料子集（${matched}/${total} 篇）`,
    };
  }
  return { kind: "diff", matched, total, sentence: "语料与来源存在差异" };
}

export async function listLibraries(store: LibraryHandle): Promise<LibraryRecord[]> {
  return await store.list();
}

export async function getLibrary(store: LibraryHandle, id: string): Promise<LibraryRecord> {
  return await store.get(id);
}

export async function createLibrary(
  store: LibraryHandle,
  name: string,
  description?: string,
): Promise<LibraryRecord> {
  return await store.create(name, description ?? null);
}

export async function updateLibraryMeta(
  store: LibraryHandle,
  id: string,
  meta: { name?: string; description?: string },
): Promise<LibraryRecord> {
  return await store.updateMeta(id, meta.name ?? null, meta.description ?? null);
}

export async function deleteLibrary(store: LibraryHandle, id: string): Promise<void> {
  await store.delete(id);
}

export async function upsertLibraryDocuments(
  store: LibraryHandle,
  id: string,
  input: LibraryUpsertInput,
): Promise<LibraryRecord> {
  return await store.upsertDocuments(id, input);
}

export async function removeLibraryDocuments(
  store: LibraryHandle,
  id: string,
  paths: string[],
): Promise<LibraryRecord> {
  return await store.removeDocuments(id, paths);
}

export async function readLibraryDocument(
  store: LibraryHandle,
  id: string,
  path: string,
): Promise<LibraryDocumentText> {
  return await store.readDocument(id, path);
}

export async function searchLibraryDocuments(
  store: LibraryHandle,
  id: string,
  query: string,
): Promise<LibrarySearchHit[]> {
  return await store.search(id, query);
}

export async function recordLibraryRun(
  store: LibraryHandle,
  input: LibraryRunInput,
): Promise<LibraryRunProvenance> {
  return toRunProvenance(await store.recordRun(input));
}

export async function listLibraryRuns(
  store: LibraryHandle,
  filter: LibraryRunFilter = {},
): Promise<LibraryRunProvenance[]> {
  const nativeFilter: { libraryId?: string; mindId?: string } = {};
  if (filter.libraryId !== undefined) nativeFilter.libraryId = filter.libraryId;
  if (filter.mindId !== undefined) nativeFilter.mindId = filter.mindId;
  return (await store.listRuns(nativeFilter)).map(toRunProvenance);
}

export async function deleteLibraryRuns(store: LibraryHandle, libraryId: string): Promise<void> {
  await store.deleteRunsForLibrary(libraryId);
}

function toRunProvenance(record: NativeRunProvenance): LibraryRunProvenance {
  const provenance: LibraryRunProvenance = {
    id: record.id,
    libraryId: record.libraryId,
    mindId: record.mindId,
    runId: record.runId,
    docDigests: record.docDigests,
    harness: record.harness,
    tier: record.tier,
    model: record.model,
    embedderConfig: record.embedderConfig,
    createdAt: record.createdAt,
  };
  if (record.selfLoopSummary != null) provenance.selfLoopSummary = record.selfLoopSummary;
  if (record.note != null) provenance.note = record.note;
  return provenance;
}
