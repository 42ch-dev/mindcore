// v0.4 workbench state: three-layer preview with an injected semantic bridge, kernel-backed
// history/withdrawn lists, manual Memory/Knowledge notes, Memory edit/delete conflicts and the
// Option 2a shared-SQLite journal-less settlement path.
import { expect, test } from "nsh/test";
import { MindcoreClient } from "mindcore";
import {
  addKnowledgeNote,
  addMemoryNote,
  deleteMemoryRecord,
  isRevisionConflict,
  loadContextPreview,
  loadKnowledgeHistory,
  loadWithdrawnKnowledge,
  loadWithdrawnMemory,
  updateMemoryRecord,
} from "./workbench";
import { openClient } from "./minds";
import { createEmbedderStore, DEFAULT_EMBEDDER_ENDPOINT, DEFAULT_EMBEDDER_MODEL } from "./embedder";
import { loadFamily, type ReadingItem } from "./reading";
import { reindexStatusCopy } from "../ui/ContextPreview";

const VECTOR = {
  vector: [1, 0, 0],
  identity: { providerId: "openai-compat", modelId: "openai-compatible", modelVersion: "1", dim: 3 },
};

function fakeHandle(options: {
  vectorServed?: boolean;
  omitReadiness?: boolean;
  capture?: (input: unknown) => Promise<unknown>;
  knowledgePut?: (input: Record<string, unknown>) => Promise<unknown>;
  updateRecord?: (input: unknown) => Promise<unknown>;
  deleteRecord?: (input: unknown) => Promise<unknown>;
  recordsList?: (input: unknown) => Promise<unknown>;
  knowledgeHistory?: (entryId: string) => Promise<unknown>;
  listRetiredKnowledge?: (limit: number, cursor?: string | null) => Promise<unknown>;
  m2?: unknown[];
  facts?: unknown[];
  reindexVectors?: () => Promise<unknown>;
  knowledgeGet?: (entryId: string) => Promise<unknown>;
}) {
  const frames: Record<string, unknown>[] = [];
  const stats = { reindexCalls: 0, events: [] as string[] };
  const handle = {
    principalId: "local_viewer",
    frames,
    stats,
    async recordsList(input: unknown) {
      if (options.recordsList) return options.recordsList(input);
      const scope = input as { profileSubject?: boolean; limit?: number };
      if (scope.profileSubject && scope.limit === 1) {
        return { records: [{ subjectId: "subj_preview" }], nextCursor: null };
      }
      return { records: [], nextCursor: null };
    },
    async profile() {
      return { name: "白湖科考站", tags: [], aliases: [], description: null, savedAt: "2026-12-28T00:00:00Z" };
    },
    async assembleMindFrame(input: Record<string, unknown>) {
      stats.events.push("assembleMindFrame");
      frames.push(input);
      const retrieval = input["retrieval"] as { query?: unknown };
      const vector = retrieval?.query != null && options.vectorServed !== false ? "served" : "unavailable";
      return {
        m0: "mind_1",
        m1: [
          { collection: "c", entryId: "rule_1", sectionId: "r", kind: "rule", body: { text: "始终保留的规则。" } },
        ],
        m1Proc: [
          { collection: "c", entryId: "proc_1", sectionId: "p", kind: "procedure", body: { text: "软流程。" } },
        ],
        m2: options.m2 ?? [
          {
            source: "memory",
            record_id: "rec_1",
            body: { text: "记忆一。" },
            version: 2,
            anchor: { quote_span: { as_of: "10 月 24 日" } },
          },
        ],
        mDelta: "",
        modHints: [],
        completenessFlags: {
          ruleOverflow: false,
          overflowHalt: false,
          overflowedRuleIds: [],
          overflowNeededTokens: 0,
          overflowBudget: 0,
          conflictPending: false,
          conflictIds: [],
          suppressed: [],
          unanchored: [],
          truncated: [],
          tokenMeter: {
            total: 1, minReserve: 0, m0: 0, m1Hard: 0, m1Proc: 0, m2: 0, mDelta: 0, m2Remain: 0,
          },
          retrievalReadiness: options.omitReadiness
            ? null
            : { lexical: "served", vector, truncated: 0 },
        },
        watermark: null,
        hostExtKeys: [],
        cognition: {
          cognition: {
            items: [
              {
                selection: { selected_record_id: "cog_1" },
                assessments: [
                  {
                    record_id: "cog_0",
                    extensions: { mindcore: { statement: "旧判断。", as_of: "10 月 1 日" } },
                  },
                  {
                    record_id: "cog_1",
                    extensions: { mindcore: { statement: "当前判断。", as_of: "10 月 22 日" } },
                  },
                ],
              },
            ],
          },
        },
        facts: options.facts ?? [
          { source: "knowledge", entry_id: "ke_1", section_id: "", source_id: "a.md", version: 1 },
          { source: "knowledge", entry_id: "ke_2", section_id: "", source_id: "b.md", version: 1 },
        ],
      };
    },
    async reindexVectors() {
      stats.reindexCalls++;
      stats.events.push("reindexVectors");
      if (options.reindexVectors) return options.reindexVectors();
      return { documentSections: 0, knowledgeEntries: 0, memoryRecords: 0, batches: 0 };
    },
    async knowledgeGet(entryId: string) {
      if (options.knowledgeGet) return options.knowledgeGet(entryId);
      throw new Error(`unexpected knowledgeGet for ${entryId}`);
    },
    async recallContext() {
      return {
        tokensUsed: 10,
        knowledge: [
          {
            entryId: "ke_1",
            entryType: "fact",
            canonicalName: "record",
            status: "confirmed",
            body: { summary: "知识一。" },
            sourceAnchor: { extensions: { mindcore: { quote_span: { as_of: "10 月 22 日" } } } },
            extensions: { mindcore: { provenance_kind: "manual_note" } },
            modules: {},
            evidence: [],
          },
          {
            entryId: "ke_2",
            entryType: "fact",
            canonicalName: "record",
            status: "confirmed",
            body: { summary: "知识二。" },
            sourceAnchor: { extensions: { mindcore: { quote_span: { as_of: "10 月 23 日" } } } },
            extensions: {},
            modules: {},
            evidence: [],
          },
          {
            entryId: "ke_pack_only",
            entryType: "fact",
            canonicalName: "record",
            status: "confirmed",
            body: { summary: "包外知识不应出现。" },
            sourceAnchor: null,
            extensions: {},
            modules: {},
            evidence: [],
          },
        ],
        records: [
          {
            recordId: "rec_1",
            subjectId: "subj_preview",
            kind: "fact",
            revision: 2,
            content: { text: "记忆一。" },
            provenance: { extensions: { mindcore: { quote_span: { as_of: "10 月 24 日" } } } },
            extensions: { mindcore: { provenance_kind: "manual_note" } },
            evidence: [],
          },
          {
            recordId: "rec_unanchored",
            subjectId: "subj_preview",
            kind: "fact",
            revision: 1,
            content: { text: "未入帧记忆补充。" },
            provenance: { extensions: { mindcore: { quote_span: { as_of: "10 月 26 日" } } } },
            extensions: {},
            evidence: [],
          },
        ],
      };
    },
    async sourcePassage() {
      return { path: "docs/a.md", text: "..." };
    },
    async capture(input: unknown) {
      if (options.capture) return options.capture(input);
      return { candidateIds: ["cnd_1"], classified: 1, receipt: {} };
    },
    async review() {
      return { outcome: "promoted", recordIds: ["rec_new"], receipt: {} };
    },
    async updateRecord(input: unknown) {
      if (options.updateRecord) return options.updateRecord(input);
      return { recordId: "rec_1", revision: 3, receipt: {} };
    },
    async deleteRecord(input: unknown) {
      if (options.deleteRecord) return options.deleteRecord(input);
      return { recordId: "rec_1", tombstoned: true, receipt: {} };
    },
    async knowledgePut(input: Record<string, unknown>) {
      if (options.knowledgePut) return options.knowledgePut(input);
      const entry = input["entry"] as { entry_id: string };
      return { entry: { entryId: entry.entry_id, revision: 1 }, receipt: {} };
    },
    async knowledgeHistory(entryId: string) {
      if (options.knowledgeHistory) return options.knowledgeHistory(entryId);
      return { entryId, nodes: [], cycle: false, truncated: false };
    },
    async listRetiredKnowledge(limit: number, cursor?: string | null) {
      if (options.listRetiredKnowledge) return options.listRetiredKnowledge(limit, cursor);
      return { entries: [], nextCursor: null };
    },
    close() {},
  };
  return handle;
}

function fakeClient(handle: unknown, mode = "read_write"): MindcoreClient {
  return {
    accessMode: () => mode,
    async openMind() {
      return handle;
    },
  } as unknown as MindcoreClient;
}

test("loadContextPreview injects retrieval.query on bridge success and reports hybrid readiness", async () => {
  const handle = fakeHandle({});
  const preview = await loadContextPreview(
    "mind_1",
    "  夜间值守  ",
    "standard",
    { client: fakeClient(handle) },
    {
      embedder: { embedQuery: async (text) => (text === "夜间值守" ? VECTOR : null) },
      embedderEndpoint: "http://127.0.0.1:11434/v1/embeddings",
    },
  );

  const retrieval = handle.frames[0]?.["retrieval"] as Record<string, unknown>;
  expect(retrieval["text"]).toBe("夜间值守");
  expect(retrieval["query"]).toEqual(VECTOR);
  // retrieval.query is typed as unknown on the fake handle's captured input.
  const query = retrieval["query"] as { identity: { providerId: string; modelId: string; modelVersion: string; dim: number } };
  expect(query.identity.providerId).toBe(VECTOR.identity.providerId);
  expect(query.identity.modelId).toBe(VECTOR.identity.modelId);
  expect(query.identity.modelVersion).toBe(VECTOR.identity.modelVersion);
  expect(query.identity.dim).toBe(VECTOR.identity.dim);
  expect(preview.retrieval).toEqual({
    mode: "hybrid",
    enabled: true,
    fallback: false,
    fallbackReason: null,
    endpoint: "http://127.0.0.1:11434/v1/embeddings",
    readiness: { lexical: "served", vector: "served", truncated: 0 },
    reindexed: "done",
  });

  // Three layers: hard constraints (rule + procedure), cognition selection, deduped hits.
  expect(preview.hardConstraints.map((item) => item.source)).toEqual(["rule", "procedure"]);
  expect(preview.hardConstraints.map((item) => item.text)).toEqual(["始终保留的规则。", "软流程。"]);
  expect(preview.cognition).toEqual([
    { key: "cognition:cog_1", text: "当前判断。", source: "cognition", path: null, date: "10 月 22 日" },
  ]);
  const keys = preview.budgetedHits.map((item) => item.key);
  expect(keys).toEqual([
    "memory:rec_1",
    "memory:rec_unanchored",
    "knowledge:ke_1",
    "knowledge:ke_2",
  ]);
  expect(new Set(keys).size).toBe(keys.length);
  expect(preview.budgetedHits.find((item) => item.key === "knowledge:ke_1")?.manual).toBe(true);
  expect(preview.budgetedHits.find((item) => item.key === "memory:rec_1")?.manual).toBe(true);
  expect(preview.budgetedHits.find((item) => item.key === "knowledge:ke_2")?.manual).toBeUndefined();
  expect(preview.empty).toBe(false);
});

test("loadContextPreview passes the store bridge cached embedder identity for the configured model on retrieval.query", async () => {
  const embedCalls: string[] = [];
  const store = createEmbedderStore({
    probe: async () => true,
    embed: async (config, text) => {
      embedCalls.push(text);
      return {
        vector: [0.25, -0.5, 0.75],
        identity: {
          providerId: "openai-compat",
          modelId: config.model,
          modelVersion: "2026-12-28",
          dim: 3,
        },
      };
    },
  });
  try {
    store.setDraft(DEFAULT_EMBEDDER_ENDPOINT);
    store.setModel(DEFAULT_EMBEDDER_MODEL);
    await store.setEnabled(true);
    expect(store.status()).toBe("reachable");

    const handle = fakeHandle({});
    await loadContextPreview(
      "mind_1",
      "夜间值守",
      "standard",
      { client: fakeClient(handle) },
      { embedder: store.bridge(), embedderEndpoint: DEFAULT_EMBEDDER_ENDPOINT },
    );
    expect(embedCalls).toEqual(["夜间值守"]);
    const retrieval = handle.frames[0]?.["retrieval"] as Record<string, unknown>;
    const query = retrieval["query"] as { vector: number[]; identity: Record<string, unknown> };
    expect(query.vector).toEqual([0.25, -0.5, 0.75]);
    expect(query.identity).toEqual({
      providerId: "openai-compat",
      modelId: "nomic-embed-text",
      modelVersion: "2026-12-28",
      dim: 3,
    });
    expect(query.identity["modelId"]).toBe(DEFAULT_EMBEDDER_MODEL);
  } finally {
    await store.disable();
  }
});

test("loadContextPreview falls back to keyword when the bridge fails or returns null, and reports no fallback without a bridge", async () => {
  const failedHandle = fakeHandle({});
  const failed = await loadContextPreview(
    "mind_1",
    "夜间",
    "compact",
    { client: fakeClient(failedHandle) },
    { embedder: { embedQuery: async () => null }, embedderEndpoint: "http://127.0.0.1:1/e" },
  );
  const failedRetrieval = failedHandle.frames[0]?.["retrieval"] as Record<string, unknown>;
  expect(failedRetrieval["query"]).toBeUndefined();
  expect(failed.retrieval).toEqual({
    mode: "keyword",
    enabled: true,
    fallback: true,
    fallbackReason: "unreachable",
    endpoint: "http://127.0.0.1:1/e",
    readiness: { lexical: "served", vector: "unavailable", truncated: 0 },
    reindexed: "done",
  });
  // The content still arrives on fallback.
  expect(failed.budgetedHits.length).toBe(4);

  const throwingHandle = fakeHandle({});
  const thrown = await loadContextPreview(
    "mind_1",
    "夜间",
    "compact",
    { client: fakeClient(throwingHandle) },
    { embedder: { embedQuery: async () => { throw new Error("unreachable"); } } },
  );
  expect(thrown.retrieval).toEqual({
    mode: "keyword",
    enabled: true,
    fallback: true,
    fallbackReason: "unreachable",
    endpoint: null,
    readiness: { lexical: "served", vector: "unavailable", truncated: 0 },
    reindexed: "done",
  });

  // No bridge: keyword mode without claiming a fallback.
  const quietHandle = fakeHandle({});
  const quiet = await loadContextPreview("mind_1", "夜间", "compact", { client: fakeClient(quietHandle) });
  expect(quietHandle.stats.reindexCalls).toBe(0);
  expect(quiet.retrieval).toEqual({
    mode: "keyword",
    enabled: false,
    fallback: false,
    fallbackReason: null,
    endpoint: null,
    readiness: { lexical: "served", vector: "unavailable", truncated: 0 },
    reindexed: "skipped",
  });

  // Empty query never calls the bridge and never claims a fallback.
  let calls = 0;
  const emptyHandle = fakeHandle({});
  const empty = await loadContextPreview(
    "mind_1",
    "   ",
    "compact",
    { client: fakeClient(emptyHandle) },
    { embedder: { embedQuery: async () => { calls++; return VECTOR; } } },
  );
  expect(calls).toBe(0);
  expect(emptyHandle.stats.reindexCalls).toBe(0);
  expect(empty.retrieval).toEqual({
    mode: "keyword",
    enabled: true,
    fallback: false,
    fallbackReason: null,
    endpoint: null,
    readiness: { lexical: "served", vector: "unavailable", truncated: 0 },
    reindexed: "skipped",
  });
  expect((emptyHandle.frames[0]?.["retrieval"] as Record<string, unknown>)["query"]).toBeUndefined();
});

test("loadContextPreview reports vector-unavailable fallback when the embed succeeds but the vector channel does not serve", async () => {
  const unavailableHandle = fakeHandle({ vectorServed: false });
  const unavailable = await loadContextPreview(
    "mind_1",
    "夜间",
    "compact",
    { client: fakeClient(unavailableHandle) },
    { embedder: { embedQuery: async () => VECTOR }, embedderEndpoint: "http://127.0.0.1:11434/v1/embeddings" },
  );
  expect((unavailableHandle.frames[0]?.["retrieval"] as Record<string, unknown>)["query"]).toEqual(VECTOR);
  expect(unavailable.retrieval).toEqual({
    mode: "keyword",
    enabled: true,
    fallback: true,
    fallbackReason: "vector-unavailable",
    endpoint: "http://127.0.0.1:11434/v1/embeddings",
    readiness: { lexical: "served", vector: "unavailable", truncated: 0 },
    reindexed: "done",
  });

  const omittedHandle = fakeHandle({ omitReadiness: true });
  const omitted = await loadContextPreview(
    "mind_1",
    "夜间",
    "compact",
    { client: fakeClient(omittedHandle) },
    { embedder: { embedQuery: async () => VECTOR } },
  );
  expect(omitted.retrieval).toEqual({
    mode: "keyword",
    enabled: true,
    fallback: true,
    fallbackReason: "vector-unavailable",
    endpoint: null,
    readiness: null,
    reindexed: "done",
  });
});

test("loadContextPreview backfills vectors before assembly, supplements unanchored Memory, and keeps frame Knowledge order", async () => {
  const knowledgeGets: string[] = [];
  const handle = fakeHandle({
    m2: [
      {
        source: "memory",
        record_id: "rec_2",
        body: { text: "记忆二来自帧。" },
        version: 1,
        anchor: { quote_span: { as_of: "10 月 25 日" } },
      },
      {
        source: "memory",
        record_id: "rec_1",
        body: { text: "记忆一来自帧。" },
        version: 2,
        anchor: { quote_span: { as_of: "10 月 24 日" } },
      },
    ],
    facts: [
      { source: "knowledge", entry_id: "ke_2" },
      { source: "knowledge", entry_id: "ke_1" },
      { source: "knowledge", entry_id: "ke_unpacked" },
    ],
    knowledgeGet: async (entryId) => {
      knowledgeGets.push(entryId);
      return {
        entryId,
        entryType: "fact",
        canonicalName: "record",
        status: "confirmed",
        body: { summary: "内核直读的知识摘要。" },
        sourceAnchor: { quote_span: { as_of: "10 月 20 日" } },
        extensions: { mindcore: { provenance_kind: "manual_note" } },
        modules: {},
        evidence: [],
      };
    },
  });

  const preview = await loadContextPreview(
    "mind_1",
    "夜间",
    "standard",
    { client: fakeClient(handle) },
    { embedder: { embedQuery: async () => VECTOR }, embedderEndpoint: "http://127.0.0.1:11434/v1/embeddings" },
  );

  expect(handle.stats.reindexCalls).toBe(1);
  expect(handle.stats.events.indexOf("reindexVectors")).toBeLessThan(handle.stats.events.indexOf("assembleMindFrame"));
  expect(knowledgeGets).toEqual(["ke_unpacked"]);
  expect(preview.retrieval).toEqual({
    mode: "hybrid",
    enabled: true,
    fallback: false,
    fallbackReason: null,
    endpoint: "http://127.0.0.1:11434/v1/embeddings",
    readiness: { lexical: "served", vector: "served", truncated: 0 },
    reindexed: "done",
  });
  const hits = preview.budgetedHits;
  // m2 Memory (rec_2, rec_1) then pack.records supplement (rec_unanchored), then frame.facts order.
  expect(hits.map((item) => item.key)).toEqual([
    "memory:rec_2",
    "memory:rec_1",
    "memory:rec_unanchored",
    "knowledge:ke_2",
    "knowledge:ke_1",
    "knowledge:ke_unpacked",
  ]);
  expect(hits.some((item) => item.key === "knowledge:ke_pack_only")).toBe(false);
  expect(hits.map((item) => item.text)).not.toContain("包外知识不应出现。");
  expect(hits[0]).toMatchObject({ text: "记忆二来自帧。", date: "10 月 25 日" });
  expect(hits[1]).toMatchObject({ text: "记忆一来自帧。", date: "10 月 24 日", manual: true });
  expect(hits[2]).toMatchObject({ text: "未入帧记忆补充。", date: "10 月 26 日" });
  expect(hits[5]).toMatchObject({
    text: "内核直读的知识摘要。",
    date: "10 月 20 日",
    manual: true,
  });
});

test("loadContextPreview tolerates reindexVectors failure and preserves keyword fallback", async () => {
  const handle = fakeHandle({
    vectorServed: false,
    reindexVectors: async () => {
      throw new Error("reindex write refused");
    },
  });
  const preview = await loadContextPreview(
    "mind_1",
    "夜间",
    "standard",
    { client: fakeClient(handle) },
    { embedder: { embedQuery: async () => VECTOR } },
  );

  expect(handle.stats.reindexCalls).toBe(1);
  expect(preview.retrieval).toEqual({
    mode: "keyword",
    enabled: true,
    fallback: true,
    fallbackReason: "vector-unavailable",
    endpoint: null,
    readiness: { lexical: "served", vector: "unavailable", truncated: 0 },
    reindexed: "failed",
  });
  expect(preview.budgetedHits.length).toBe(4);
  expect(reindexStatusCopy(preview.retrieval)).toBe("语义向量回填失败，当前按关键词匹配");

  const cachedHandle = fakeHandle({
    vectorServed: true,
    reindexVectors: async () => {
      throw new Error("reindex transient failure");
    },
  });
  const cached = await loadContextPreview(
    "mind_1",
    "夜间",
    "standard",
    { client: fakeClient(cachedHandle) },
    { embedder: { embedQuery: async () => VECTOR } },
  );
  expect(cachedHandle.stats.reindexCalls).toBe(1);
  expect(cached.retrieval).toEqual({
    mode: "hybrid",
    enabled: true,
    fallback: false,
    fallbackReason: null,
    endpoint: null,
    readiness: { lexical: "served", vector: "served", truncated: 0 },
    reindexed: "failed",
  });
  expect(reindexStatusCopy(cached.retrieval)).toBe("语义向量回填失败，当前继续使用已有向量");
  expect(reindexStatusCopy({ ...cached.retrieval, reindexed: "done" })).toBe("语义向量已回填");
  expect(reindexStatusCopy({ ...cached.retrieval, reindexed: "skipped" })).toBe(null);

  const unreachableHandle = fakeHandle({
    reindexVectors: async () => {
      throw new Error("reindex unreachable");
    },
  });
  const unreachable = await loadContextPreview(
    "mind_1",
    "夜间",
    "standard",
    { client: fakeClient(unreachableHandle) },
    { embedder: { embedQuery: async () => { throw new Error("embed unreachable"); } } },
  );
  expect(unreachable.retrieval.reindexed).toBe("failed");
  expect(unreachable.retrieval.mode).toBe("keyword");
  expect(unreachable.retrieval.fallbackReason).toBe("unreachable");
});

test("loadContextPreview skips reindexVectors for read_only clients and still backfills writable modes", async () => {
  const readOnlyHandle = fakeHandle({});
  const readOnly = await loadContextPreview(
    "mind_1",
    "夜间",
    "standard",
    { client: fakeClient(readOnlyHandle, "read_only") },
    { embedder: { embedQuery: async () => VECTOR } },
  );
  expect(readOnlyHandle.stats.reindexCalls).toBe(0);
  expect(readOnlyHandle.stats.events).not.toContain("reindexVectors");
  expect(readOnly.retrieval.reindexed).toBe("skipped");
  expect(reindexStatusCopy(readOnly.retrieval)).toBe(null);

  for (const mode of ["read_write", "shared_sqlite"]) {
    const writableHandle = fakeHandle({});
    const writable = await loadContextPreview(
      "mind_1",
      "夜间",
      "standard",
      { client: fakeClient(writableHandle, mode) },
      { embedder: { embedQuery: async () => VECTOR } },
    );
    expect(writableHandle.stats.reindexCalls).toBe(1);
    expect(writable.retrieval.reindexed).toBe("done");
  }
});

test("loadContextPreview skips reindexVectors when useClient borrows a read_only client", async () => {
  const readOnlyHandle = fakeHandle({});
  const readOnly = await loadContextPreview(
    "mind_1",
    "夜间",
    "standard",
    { useClient: async (work) => work(fakeClient(readOnlyHandle, "read_only")) },
    { embedder: { embedQuery: async () => VECTOR } },
  );
  expect(readOnlyHandle.stats.reindexCalls).toBe(0);
  expect(readOnlyHandle.stats.events).not.toContain("reindexVectors");
  expect(readOnly.retrieval.reindexed).toBe("skipped");

  const sharedHandle = fakeHandle({});
  const shared = await loadContextPreview(
    "mind_1",
    "夜间",
    "standard",
    { useClient: async (work) => work(fakeClient(sharedHandle, "shared_sqlite")) },
    { embedder: { embedQuery: async () => VECTOR } },
  );
  expect(sharedHandle.stats.reindexCalls).toBe(1);
  expect(shared.retrieval.reindexed).toBe("done");
});

test("loadContextPreview short-circuits an unreachable store bridge to keyword fallback without native embed", async () => {
  let embedCalls = 0;
  const store = createEmbedderStore({
    probe: async () => false,
    embed: async () => {
      embedCalls++;
      return VECTOR;
    },
  });
  await store.load();
  store.setDraft(DEFAULT_EMBEDDER_ENDPOINT);
  store.setModel(DEFAULT_EMBEDDER_MODEL);
  await store.setEnabled(true);
  expect(store.status()).toBe("unreachable");

  const handle = fakeHandle({});
  const preview = await loadContextPreview(
    "mind_1",
    "夜间值守",
    "standard",
    { client: fakeClient(handle) },
    { embedder: store.bridge(), embedderEndpoint: DEFAULT_EMBEDDER_ENDPOINT },
  );
  expect(embedCalls).toBe(0);
  expect(preview.retrieval).toMatchObject({
    mode: "keyword",
    enabled: true,
    fallback: true,
    fallbackReason: "unreachable",
    reindexed: "done",
  });
  expect((handle.frames[0]?.["retrieval"] as Record<string, unknown>)["query"]).toBeUndefined();
});

test("loadKnowledgeHistory returns predecessors newest-first and maps text, date, path and evidence", async () => {
  const evidence = [{ documentId: "doc_1", version: 1, byteStart: 0, byteEnd: 3, digest: "d" }];
  const handle = fakeHandle({
    knowledgeHistory: async (entryId) => ({
      entryId,
      cycle: false,
      truncated: false,
      nodes: [
        {
          entryId: "ke_old",
          revision: 2,
          supersededBy: "ke_mid",
          entry: {
            entryId: "ke_old",
            revision: 2,
            body: { summary: "最初的说法。" },
            sourceAnchor: { extensions: { mindcore: { quote_span: { as_of: "10 月 1 日" } } } },
            evidence,
          },
        },
        {
          entryId: "ke_mid",
          revision: 3,
          supersededBy: "ke_new",
          entry: {
            entryId: "ke_mid",
            revision: 3,
            body: { summary: "中间的说法。" },
            sourceAnchor: { extensions: { mindcore: { quote_span: { as_of: "10 月 10 日" } } } },
            evidence,
          },
        },
        {
          entryId: "ke_new",
          revision: 4,
          entry: { entryId: "ke_new", revision: 4, body: { summary: "现在的说法。" }, evidence: [] },
        },
      ],
    }),
  });
  const history = await loadKnowledgeHistory("mind_1", "ke_new", { client: fakeClient(handle) });
  expect(history.map((item) => item.text)).toEqual(["中间的说法。", "最初的说法。"]);
  expect(history.map((item) => item.entryId)).toEqual(["ke_mid", "ke_old"]);
  expect(history[0]?.date).toBe("10 月 10 日");
  expect(history[0]?.path).toBe("docs/a.md");
  expect(history[0]?.evidence).toEqual(evidence);
});

test("loadWithdrawnKnowledge paginates retired entries and keeps only revoked ones", async () => {
  const pages = [
    {
      entries: [
        {
          entryId: "ke_superseded",
          revision: 2,
          supersededBy: "ke_new",
          revokedAt: null,
          entry: { entryId: "ke_superseded", body: { summary: "被替代的。" }, extensions: {}, evidence: [] },
        },
        {
          entryId: "ke_revoked",
          revision: 3,
          revokedAt: "2026-12-28T01:00:00Z",
          entry: { entryId: "ke_revoked", body: { summary: "被撤回的。" }, extensions: {}, evidence: [] },
        },
      ],
      nextCursor: "cursor_2",
    },
    {
      entries: [
        {
          entryId: "ke_revoked_2",
          revision: 4,
          revokedAt: "2026-12-28T02:00:00Z",
          entry: { entryId: "ke_revoked_2", body: { summary: "第二条撤回。" }, extensions: {}, evidence: [] },
        },
      ],
      nextCursor: null,
    },
  ];
  const cursors: (string | null | undefined)[] = [];
  const handle = fakeHandle({
    listRetiredKnowledge: async (_limit, cursor) => {
      cursors.push(cursor);
      return pages[cursor === "cursor_2" ? 1 : 0];
    },
  });
  const items = await loadWithdrawnKnowledge("mind_1", { client: fakeClient(handle) });
  expect(cursors).toEqual([null, "cursor_2"]);
  expect(items.map((item) => item.entryId)).toEqual(["ke_revoked", "ke_revoked_2"]);
  expect(items[0]).toMatchObject({
    text: "被撤回的。",
    date: null,
    withdrawnAt: "2026-12-28T01:00:00Z",
    revision: 3,
  });
});

test("loadWithdrawnMemory maps tombstones and returns restricted on NOT_AUTHORIZED", async () => {
  const handle = fakeHandle({
    recordsList: async () => ({
      records: [
        {
          recordId: "rec_live",
          revision: 1,
          content: { text: "仍然有效的记忆。" },
          updatedAt: "2026-12-28T00:00:00Z",
          extensions: {},
          provenance: {},
        },
        {
          recordId: "rec_gone",
          revision: 3,
          content: { text: "" },
          tombstone: { deleted_at: "2026-12-28T03:00:00Z", deleted_by: "local_viewer" },
          updatedAt: "2026-12-28T03:00:00Z",
          extensions: {},
          provenance: {},
        },
      ],
      nextCursor: null,
    }),
  });
  const result = await loadWithdrawnMemory("mind_1", { client: fakeClient(handle) });
  expect(result).toEqual({
    restricted: false,
    items: [
      {
        recordId: "rec_gone",
        text: "已撤回的记忆",
        withdrawnAt: "2026-12-28T03:00:00Z",
        revision: 3,
      },
    ],
  });

  const denied = fakeHandle({
    recordsList: async () => {
      const error = new Error("forbidden") as Error & { code: string };
      error.code = "NOT_AUTHORIZED";
      throw error;
    },
  });
  expect(await loadWithdrawnMemory("mind_1", { client: fakeClient(denied) })).toEqual({
    items: [],
    restricted: true,
  });
});

test("memory update/delete keep conflict refusals and route through the journal-less runner in shared_sqlite", async () => {
  const conflict = () => {
    const error = new Error("stale") as Error & { code: string };
    error.code = "STORED_REVISION_STALE";
    return error;
  };
  const target: ReadingItem = {
    id: "rec_1",
    text: "旧内容。",
    date: null,
    path: null,
    evidence: [],
    tag: null,
    prior: null,
    revision: 2,
  };

  // Shared SQLite: the journaled primary client is never used; the review runner is.
  const primaryHandle = fakeHandle({});
  let primaryOpened = 0;
  const primary = {
    accessMode: () => "shared_sqlite",
    async openMind() {
      primaryOpened++;
      return primaryHandle;
    },
  } as unknown as MindcoreClient;
  const reviewHandle = fakeHandle({});
  const reviewRunner = async <T,>(work: (client: MindcoreClient) => Promise<T>): Promise<T> =>
    work(fakeClient(reviewHandle));
  const runnerWithReview = Object.assign(
    async () => {
      throw new Error("the journaled primary client must not be borrowed");
    },
    { review: reviewRunner },
  );
  const updated = await updateMemoryRecord("mind_1", target, "  新内容。 ", {
    client: primary,
    useClient: runnerWithReview,
  });
  expect(updated).toEqual({ recordId: "rec_1", revision: 3 });
  expect(primaryOpened).toBe(0);

  const deleted = await deleteMemoryRecord("mind_1", target, {
    client: primary,
    useClient: runnerWithReview,
  });
  expect(deleted).toEqual({ recordId: "rec_1" });
  expect(primaryOpened).toBe(0);

  // Conflict refusal propagates raw so the UI's isRevisionConflict sees it.
  let caught: unknown = null;
  try {
    await updateMemoryRecord(
      "mind_1",
      target,
      "新内容。",
      { client: fakeClient(fakeHandle({ updateRecord: async () => { throw conflict(); } })) },
    );
  } catch (error) {
    caught = error;
  }
  expect(isRevisionConflict(caught)).toBe(true);

  // Missing revision and empty text are refused locally before any call.
  await expect(updateMemoryRecord("mind_1", { ...target, revision: null }, "新内容。")).rejects.toThrow();
  await expect(updateMemoryRecord("mind_1", target, "   ")).rejects.toThrow();
  await expect(deleteMemoryRecord("mind_1", { ...target, revision: undefined })).rejects.toThrow();
});

test("addMemoryNote captures manual_note without byte spans and promotes candidates; addKnowledgeNote writes manual_note", async () => {
  let capturedInput: Record<string, unknown> | null = null;
  const handle = fakeHandle({
    capture: async (input) => {
      capturedInput = input as Record<string, unknown>;
      return { candidateIds: ["cnd_1"], classified: 1, receipt: {} };
    },
    recordsList: async (input) => {
      const scope = input as { profileSubject?: boolean; limit?: number };
      if (scope.profileSubject && scope.limit === 1) {
        return { records: [{ subjectId: "subj_preview" }], nextCursor: null };
      }
      return { records: [], nextCursor: null };
    },
  });
  const added = await addMemoryNote("mind_1", "  手动补充的记忆。  ", "  ", {
    client: fakeClient(handle),
  });
  expect(added).toEqual({ candidateIds: ["cnd_1"], recordIds: ["rec_new"] });
  expect(capturedInput?.["text"]).toBe("手动补充的记忆。");
  expect(capturedInput?.["kindHint"]).toBe("fact");
  expect(capturedInput?.["subject"]).toBe("subj_preview");
  const captured = capturedInput as unknown as Record<string, unknown>;
  const extensions = captured["extensions"] as { mindcore: Record<string, unknown> };
  expect(extensions.mindcore).toEqual({
    provenance_kind: "manual_note",
    author_id: "local_viewer",
    note: "手动补充",
  });
  const serialized = JSON.stringify(capturedInput);
  expect(serialized.includes("byte_start")).toBe(false);
  expect(serialized.includes("byte_end")).toBe(false);
  await expect(addMemoryNote("mind_1", "   ", "note", { client: fakeClient(handle) })).rejects.toThrow();

  let putInput: Record<string, unknown> | null = null;
  const knowledgeHandle = fakeHandle({
    knowledgePut: async (input) => {
      putInput = input;
      const entry = input["entry"] as { entry_id: string };
      return { entry: { entryId: entry.entry_id, revision: 1 }, receipt: {} };
    },
  });
  const knowledge = await addKnowledgeNote("mind_1", "  手动补充的知识。  ", "来自现场", {
    client: fakeClient(knowledgeHandle),
  });
  expect(knowledge.entryId.startsWith("ke_fact_")).toBe(true);
  expect(knowledge.revision).toBe(1);
  const entry = (putInput as unknown as Record<string, unknown>)["entry"] as Record<string, unknown>;
  expect(entry["entry_type"]).toBe("fact");
  expect(entry["status"]).toBe("confirmed");
  expect(entry["body"]).toEqual({ summary: "手动补充的知识。" });
  expect(entry["extensions"]).toEqual({
    mindcore: { provenance_kind: "manual_note", author_id: "local_viewer", note: "来自现场" },
  });
  expect(entry["source_anchor"]).toEqual({
    schema_version: 1,
    source_id: "manual:local_viewer",
    extensions: {
      mindcore: { provenance_kind: "manual_note", author_id: "local_viewer", note: "来自现场" },
    },
  });
  const putSerialized = JSON.stringify(entry);
  expect(putSerialized.includes("byte_start")).toBe(false);
  expect(putSerialized.includes("byte_end")).toBe(false);
  await expect(addKnowledgeNote("mind_1", "  ", "note", { client: fakeClient(knowledgeHandle) })).rejects.toThrow();
});

test("real authority: manual notes promote and land in memory/knowledge and readMemory exposes revision", async () => {
  const root = `.nsh/mind-viewer-v04-test-${Date.now()}-${crypto.randomUUID()}`;
  const client = await openClient(root);
  try {
    const mind = await client.createMind({ displayName: "白湖科考站" });
    await client.saveProfile(mind.id, {
      name: "白湖科考站",
      tags: ["科考站"],
      description: "手动补充集成站点。",
      aliases: [],
    });
    const memoryNote = await addMemoryNote(mind.id, "手动补充的记忆条目。", "现场记录", { client });
    expect(memoryNote.candidateIds.length).toBe(1);
    expect(memoryNote.recordIds.length).toBe(1);
    const knowledgeNote = await addKnowledgeNote(mind.id, "手动补充的知识条目。", "现场记录", { client });
    expect(knowledgeNote.entryId.startsWith("ke_fact_")).toBe(true);

    const memory = await loadFamily(mind.id, "memory", null, { client });
    const memoryItem = memory.items.find((item) => item.text === "手动补充的记忆条目。");
    expect(memoryItem).toBeDefined();
    expect(typeof memoryItem?.revision).toBe("number");

    const knowledge = await loadFamily(mind.id, "knowledge", null, { client });
    expect(knowledge.items.some((item) => item.text === "手动补充的知识条目。")).toBe(true);

    // Edit the memory item and verify a stale revision refuses with a revision conflict.
    const updated = await updateMemoryRecord(mind.id, memoryItem!, "更新后的记忆条目。", { client });
    expect(updated.recordId).toBe(memoryItem!.id);
    let stale: unknown = null;
    try {
      await updateMemoryRecord(mind.id, memoryItem!, "应被拒绝的旧修订修改。", { client });
    } catch (error) {
      stale = error;
    }
    expect(isRevisionConflict(stale)).toBe(true);

    // Delete the memory item and read the tombstone-inclusive list honestly.
    const removed = await deleteMemoryRecord(mind.id, { ...memoryItem!, revision: updated.revision }, { client });
    expect(removed.recordId).toBe(memoryItem!.id);
    const withdrawn = await loadWithdrawnMemory(mind.id, { client });
    if (withdrawn.restricted) {
      expect(withdrawn.items).toEqual([]);
    } else {
      expect(withdrawn.items.some((item) => item.recordId === memoryItem!.id)).toBe(true);
    }
    const memoryAfter = await loadFamily(mind.id, "memory", null, { client });
    expect(memoryAfter.items.some((item) => item.text === "更新后的记忆条目。")).toBe(false);
  } finally {
    await client.close();
  }
}, 90_000);
