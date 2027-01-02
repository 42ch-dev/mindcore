// Pure-function contracts for the viewer-local library state adapter. Nothing
// here touches the native module, the filesystem or `process`.
import { expect, test } from "nsh/test";

import { MAX_DOCUMENTS, REASONS } from "../intake/normalize";
import {
  buildRunProvenance,
  compareLibraryToMind,
  libraryRootForDataDir,
  normalizeLibraryIntake,
  summarizeCorpusMatch,
  type LibraryRecord,
  type LibraryRunInput,
  type MindIdentityLike,
} from "./libraries";

function bytes(text: string): Uint8Array {
  return new TextEncoder().encode(text);
}

function recordOf(documents: LibraryRecord["documents"]): LibraryRecord {
  return {
    id: "lib-1",
    name: "Field notes",
    description: "",
    documents,
    excluded: [],
    createdAt: "2027-01-02T00:00:00Z",
    updatedAt: "2027-01-02T00:00:00Z",
  };
}

test("normalizeLibraryIntake admits md and txt UTF-8, keeps exact text and content duplicates", () => {
  const bom = new Uint8Array([0xef, 0xbb, 0xbf, 0x68, 0x69]);
  const result = normalizeLibraryIntake([
    { path: "z/last.txt", bytes: bytes("same content") },
    { path: "a/First.md", bytes: bom },
    { path: "middle.md", bytes: bytes("same content") },
  ]);
  expect(result.excluded).toEqual([]);
  expect(result.documents).toEqual([
    { path: "a/First.md", text: "\uFEFFhi" },
    { path: "middle.md", text: "same content" },
    { path: "z/last.txt", text: "same content" },
  ]);
});

test("normalizeLibraryIntake sorts by code point, not UTF-16 code unit", () => {
  const result = normalizeLibraryIntake([
    { path: "a\u{1F600}.md", bytes: bytes("astral") },
    { path: "a\uE000.md", bytes: bytes("private use") },
  ]);
  expect(result.excluded).toEqual([]);
  expect(result.documents.map((document) => document.path)).toEqual([
    "a\uE000.md",
    "a\u{1F600}.md",
  ]);
});

test("normalizeLibraryIntake excludes with the shared reasons, sentences and code-point order", () => {
  const result = normalizeLibraryIntake([
    { path: "z-photo.png", bytes: bytes("png") },
    { path: "draft.md~", bytes: bytes("tmp") },
    { path: "sub/.DS_Store", bytes: bytes("sys") },
    { path: "empty.md", bytes: new Uint8Array(0) },
    { path: "bad.md", bytes: new Uint8Array([0xff, 0xfe, 0xfd]) },
    { path: "../escape.md", bytes: bytes("out") },
    { path: "/abs.md", bytes: bytes("abs") },
    { path: "notes.md", bytes: bytes("ok") },
  ]);
  expect(result.documents).toEqual([{ path: "notes.md", text: "ok" }]);
  expect(result.excluded).toEqual([
    { path: "../escape.md", bytes: 3, reason: "unsafe_path", sentence: REASONS.unsafe_path },
    { path: "/abs.md", bytes: 3, reason: "unsafe_path", sentence: REASONS.unsafe_path },
    { path: "bad.md", bytes: 3, reason: "not_utf8", sentence: REASONS.not_utf8 },
    { path: "draft.md~", bytes: 3, reason: "temp", sentence: REASONS.temp },
    { path: "empty.md", bytes: 0, reason: "empty", sentence: REASONS.empty },
    { path: "sub/.DS_Store", bytes: 3, reason: "system", sentence: REASONS.system },
    { path: "z-photo.png", bytes: 3, reason: "not_text", sentence: REASONS.not_text },
  ]);
});

test("normalizeLibraryIntake marks a repeated path duplicate and keeps the first entry", () => {
  const result = normalizeLibraryIntake([
    { path: "dup.md", bytes: bytes("aaa") },
    { path: "dup.md", bytes: bytes("bbb") },
    { path: "other.md", bytes: bytes("same") },
    { path: "other-copy.md", bytes: bytes("same") },
  ]);
  expect(result.documents).toEqual([
    { path: "dup.md", text: "aaa" },
    { path: "other-copy.md", text: "same" },
    { path: "other.md", text: "same" },
  ]);
  expect(result.excluded).toEqual([
    { path: "dup.md", bytes: 3, reason: "duplicate", sentence: REASONS.duplicate },
  ]);
});

test("normalizeLibraryIntake keeps MAX_DOCUMENTS documents and excludes the overflow as entries", () => {
  const total = MAX_DOCUMENTS + 1;
  const unit = bytes("x");
  const entries = Array.from({ length: total }, (_, index) => ({
    path: `doc-${String(index).padStart(5, "0")}.md`,
    bytes: unit,
  }));
  const result = normalizeLibraryIntake(entries);
  expect(result.documents.length).toBe(MAX_DOCUMENTS);
  expect(result.documents[0]).toEqual({ path: "doc-00000.md", text: "x" });
  expect(result.documents[MAX_DOCUMENTS - 1]?.path).toBe("doc-01999.md");
  expect(result.excluded).toEqual([
    { path: "doc-02000.md", bytes: 1, reason: "entries", sentence: REASONS.entries },
  ]);
});

test("compareLibraryToMind preserves order and marks only present and analyzed digests", () => {
  const library = recordOf([
    { path: "zeta.md", digest: "d1", bytes: 1, aliases: [] },
    { path: "alpha.md", digest: "d2", bytes: 1, aliases: ["alpha-alias.md"] },
    { path: "mid.md", digest: "d3", bytes: 1, aliases: [] },
    { path: "late.md", digest: "d4", bytes: 1, aliases: [] },
  ]);
  const identities: MindIdentityLike[] = [
    { digest: "d1", present: true, analyzed: true },
    { digest: "d2", present: true, analyzed: false },
    { digest: "d3", present: false, analyzed: true },
    { digest: "d9", present: true, analyzed: true },
  ];
  const librarySnapshot = JSON.parse(JSON.stringify(library));
  const identitySnapshot = JSON.parse(JSON.stringify(identities));

  expect(compareLibraryToMind(library, identities)).toEqual([
    { path: "zeta.md", digest: "d1", status: "alreadyAnalyzed" },
    { path: "alpha.md", digest: "d2", status: "pending" },
    { path: "mid.md", digest: "d3", status: "pending" },
    { path: "late.md", digest: "d4", status: "pending" },
  ]);
  expect(library).toEqual(librarySnapshot);
  expect(identities).toEqual(identitySnapshot);
});

test("buildRunProvenance dedupes digests in first-seen order and omits blank optional text", () => {
  const config = {
    provider: "local",
    model: "bge",
    dims: 384,
    nested: { values: [1, 2], flag: true },
  };
  const input: LibraryRunInput = {
    libraryId: "lib-1",
    mindId: "mind-1",
    runId: "run-1",
    docDigests: ["d2", "d1", "d2", "d3", "d1"],
    harness: "claude-code",
    tier: "standard",
    model: "model-y",
    embedderConfig: config,
    selfLoopSummary: " \n\t ",
    note: "",
  };
  const snapshot = JSON.parse(JSON.stringify(input));

  const result = buildRunProvenance(input);
  expect(result).toEqual({
    libraryId: "lib-1",
    mindId: "mind-1",
    runId: "run-1",
    docDigests: ["d2", "d1", "d3"],
    harness: "claude-code",
    tier: "standard",
    model: "model-y",
    embedderConfig: config,
  });
  expect("note" in result).toBe(false);
  expect("selfLoopSummary" in result).toBe(false);
  expect(result.embedderConfig).toEqual(config);
  expect(input).toEqual(snapshot);
});

test("buildRunProvenance keeps provided note and selfLoopSummary and omits absent ones", () => {
  const kept = buildRunProvenance({
    libraryId: "lib-1",
    mindId: "mind-1",
    runId: "run-2",
    docDigests: ["d1", "d1"],
    harness: "h",
    tier: "t",
    model: "m",
    embedderConfig: {},
    selfLoopSummary: "loop",
    note: "kept note",
  });
  expect(kept.docDigests).toEqual(["d1"]);
  expect(kept.note).toBe("kept note");
  expect(kept.selfLoopSummary).toBe("loop");

  const omitted = buildRunProvenance({
    libraryId: "lib-1",
    mindId: "mind-1",
    runId: "run-3",
    docDigests: [],
    harness: "h",
    tier: "t",
    model: "m",
    embedderConfig: {},
  });
  expect(omitted.docDigests).toEqual([]);
  expect("note" in omitted).toBe(false);
  expect("selfLoopSummary" in omitted).toBe(false);
});

test("summarizeCorpusMatch reports same, subset and diff against the library digest set", () => {
  const library = recordOf([
    { path: "a.md", digest: "d1", bytes: 1, aliases: [] },
    { path: "b.md", digest: "d2", bytes: 1, aliases: [] },
    { path: "c.md", digest: "d3", bytes: 1, aliases: [] },
  ]);
  const librarySnapshot = JSON.parse(JSON.stringify(library));
  const sameRun = { docDigests: ["d3", "d1", "d2"] };
  const runSnapshot = JSON.parse(JSON.stringify(sameRun));

  const same = summarizeCorpusMatch(library, sameRun);
  expect(same).toEqual({
    kind: "same",
    matched: 3,
    total: 3,
    sentence: "同源语料 100% 一致",
  });
  expect(summarizeCorpusMatch(library, sameRun)).toEqual(same);

  expect(summarizeCorpusMatch(library, { docDigests: ["d1", "d3"] })).toEqual({
    kind: "subset",
    matched: 2,
    total: 3,
    sentence: "同源语料子集（2/3 篇）",
  });

  expect(
    summarizeCorpusMatch(library, { docDigests: ["d1", "d2", "d3", "d4"] }),
  ).toEqual({
    kind: "diff",
    matched: 3,
    total: 3,
    sentence: "语料与来源存在差异",
  });

  expect(summarizeCorpusMatch(library, { docDigests: ["d9"] })).toEqual({
    kind: "diff",
    matched: 0,
    total: 3,
    sentence: "语料与来源存在差异",
  });

  expect(library).toEqual(librarySnapshot);
  expect(sameRun).toEqual(runSnapshot);
});

test("libraryRootForDataDir trims trailing slashes and rejects empty roots", () => {
  expect(libraryRootForDataDir("/Users/viewer/data")).toBe(
    "/Users/viewer/data/libraries",
  );
  expect(libraryRootForDataDir("/Users/viewer/data/")).toBe(
    "/Users/viewer/data/libraries",
  );
  expect(libraryRootForDataDir("/Users/viewer/data///")).toBe(
    "/Users/viewer/data/libraries",
  );
  expect(libraryRootForDataDir("relative/data/")).toBe(
    "relative/data/libraries",
  );
  expect(() => libraryRootForDataDir("")).toThrow();
  expect(() => libraryRootForDataDir("/")).toThrow();
  expect(() => libraryRootForDataDir("///")).toThrow();
});
