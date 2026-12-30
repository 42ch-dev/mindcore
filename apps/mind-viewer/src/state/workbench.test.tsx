// Mounted UI tests for the Mind Viewer living workbench (AC-3.1~3.4):
// - AC-3.1: EN/ZH live search, empty-state cross-tab jump & clear, Agent Context Preview panel
// - AC-3.2: Pending candidate review queue (adopt/dismiss + refresh) & Option 2a mode gating
// - AC-3.3: Knowledge supersede (kernel history), revoke (kernel retired list), & conflict recovery
// - AC-3.4: Wide (860x760) and narrow (360x680) unclipped layouts, Esc dialog close, zero raw IDs
import { signal } from "nsh";
import { expect, open, test } from "nsh/test";
import type { App } from "nsh/test";
import type { DocumentImportResult, MindHandle, RoleReply, RoleRequest } from "mindcore";
import { createViewer } from "../MindWindow";
import { createFamiliesController } from "../ui/Families";
import { openClient, runCandidateReview } from "./minds";
import type { UseClient } from "./minds";
import { loadFamily, type ReadingItem } from "./reading";
import {
  loadPendingCandidates,
  reviewCandidate,
  revokeKnowledgeItem,
  supersedeKnowledgeItem,
  type PendingCandidate,
} from "./workbench";

const STATION = "白湖科考站";
const DOC_FACT = "白湖站决定夜间由两人轮守。";
const DOC_KNOWLEDGE = "许师傅记录了北坡的鼠类数量。";
const DOC_TEXT = [
  "白湖科考站站务记录",
  "",
  "10 月 22 日，",
  DOC_FACT,
  DOC_KNOWLEDGE,
].join("\n");
const MEMORY_TEXT = "白湖站决定夜间由两人轮守。";
const KNOWLEDGE_TEXT = "许师傅记录了北坡的鼠类数量。";
const KNOWLEDGE_SUPERSEDED = "许师傅确认北坡鼠类数量比九月下降。";
const KNOWLEDGE_EXTERNAL = "许师傅更新：北坡鼠类数量已恢复正常。";
const KNOWLEDGE_CONFLICT_DRAFT = "我的本地草稿：北坡鼠类监测改至每周五。";
const JUDGMENT_TEXT = "夜间由两人轮守。";
const CANDIDATE_ADOPT = "Generator fuel checked at dawn.";
const CANDIDATE_DISMISS = "Temporary unverified wind rumour.";

const FORBIDDEN_RAW_TOKENS = [
  "STORED_REVISION_STALE",
  "REVISION_CONFLICT",
  "READ_ONLY_SECONDARY",
  "NOT_AUTHORIZED",
  "doc_",
  "ke_",
  "cand_",
  "rec_",
] as const;

function testRoot(): string {
  return `.nsh/mind-viewer-test-${Date.now()}-${crypto.randomUUID()}`;
}

function output(value: unknown): RoleReply {
  return { kind: "output", value };
}

function replyFor(request: RoleRequest): RoleReply {
  const payload = JSON.parse(request.payload) as Record<string, unknown>;
  switch (request.role) {
    case "access":
      return output({
        access: "experienced",
        anchors: [DOC_FACT],
        date_quote: "10 月 22 日",
      });
    case "extractor":
      return output({
        claims: [
          {
            family: "memory",
            kind: "decision",
            text: MEMORY_TEXT,
            as_of: "10 月 22 日",
            facts: [DOC_FACT],
            prior: [],
          },
          {
            family: "knowledge",
            kind: "observation",
            text: KNOWLEDGE_TEXT,
            as_of: "10 月 22 日",
            facts: [DOC_KNOWLEDGE],
            prior: [],
          },
        ],
      });
    case "reviewer": {
      if (Array.isArray(payload["claims"])) {
        return output({
          decisions: [
            { index: 0, action: "accept", reason: "quoted from document" },
            { index: 1, action: "accept", reason: "quoted from document" },
          ],
        });
      }
      const judgments = Array.isArray(payload["judgments"]) ? payload["judgments"] : [];
      return output({
        decisions: judgments.map((_item, index) => ({
          index,
          action: "accept",
          reason: "cited by settled items",
        })),
      });
    }
    case "synthesis": {
      const items = Array.isArray(payload["batch_items"])
        ? (payload["batch_items"] as { id?: string }[])
        : [];
      return output({
        judgments: [
          {
            target: "夜间值守",
            statement: JUDGMENT_TEXT,
            as_of: "10 月 22 日",
            supersedes: null,
            evidence: items.map((item) => item.id),
          },
        ],
      });
    }
  }
  throw new Error(`no scripted answer for the ${request.role} role`);
}

async function seedStation(root: string): Promise<{ mindId: string }> {
  const client = await openClient(root);
  try {
    const mind = await client.createMind({ displayName: STATION });
    await client.saveProfile(mind.id, {
      name: STATION,
      tags: ["科考站"],
      description: "工作台 UI 验收站点。",
      aliases: ["白湖站"],
    });
    const handle: MindHandle = await client.openMind(mind.id);
    try {
      const imported: DocumentImportResult = await handle.importDocuments({
        batchId: "workbench-ui-october",
        documents: [{ bytes: DOC_TEXT, path: "logs/october-station.md" }],
      });
      let step = await handle.startIngest({ runId: "workbench-ui-run-1", import: imported });
      while (step.kind === "needs") {
        const request = step.request;
        if (!request) throw new Error("a needs step carries no request");
        step = await handle.ingestAnswer({
          runId: "workbench-ui-run-1",
          callId: request.callId,
          reply: replyFor(request),
        });
      }
      if (step.status?.state !== "completed") {
        throw new Error(`Seed run did not complete: ${JSON.stringify(step.status)}`);
      }
    } finally {
      handle.close();
    }
    return { mindId: mind.id };
  } finally {
    await client.close();
  }
}

async function captureCandidate(
  root: string,
  mindId: string,
  key: string,
  text: string,
): Promise<string> {
  const client = await openClient(root);
  try {
    const handle = await client.openMind(mindId);
    try {
      const subject = `subj_${mindId}`;
      await handle.ensureSubject({ subjectId: subject });
      const captured = await handle.capture({
        idempotencyKey: key,
        subject,
        text,
        extensions: {
          mindcore: {
            source_id: `docs/${key}`,
            quote_span: {
              start: 0,
              end: new TextEncoder().encode(text).length,
            },
          },
        },
      });
      return captured.candidateIds[0];
    } finally {
      handle.close();
    }
  } finally {
    await client.close();
  }
}

function assertNoRawTokens(app: App) {
  const joined = app.texts().join("\n");
  for (const token of FORBIDDEN_RAW_TOKENS) {
    expect(joined).not.toContain(token);
  }
}

function assertInViewport(
  app: App,
  selector: string,
  width: number,
  height: number,
  allowVerticalScroll = false,
) {
  const rect = app.layout(selector);
  if (!rect) throw new Error(`missing layout rect for ${selector}`);
  expect(rect.x).toBeGreaterThanOrEqual(0);
  expect(rect.x + rect.width).toBeLessThanOrEqual(width + 1);
  if (!allowVerticalScroll) {
    expect(rect.clipped).toBe(false);
    expect(rect.y).toBeGreaterThanOrEqual(0);
    expect(rect.y + rect.height).toBeLessThanOrEqual(height + 1);
  }
}

async function replaceInput(app: App, selector: string, next: string) {
  // In nsh/test, `app.type` replaces/types into an Input without needing `app.press` on the input.
  await app.type(selector, next);
  if (app.value(selector) !== next) {
    await app.keyboard.press("cmd+a");
    await app.keyboard.press("backspace");
    if (next.length > 0) {
      await app.type(selector, next);
    }
  }
}

test("AC-3.1 & AC-3.2: search, cross-tab jump, context preview, candidate adopt/dismiss, and live refresh", async () => {
  const root = testRoot();
  const { mindId } = await seedStation(root);
  await captureCandidate(root, mindId, "ui-cap-adopt", CANDIDATE_ADOPT);
  await captureCandidate(root, mindId, "ui-cap-dismiss", CANDIDATE_DISMISS);

  const app = await open("./test-app.tsx", {
    platform: "macos",
    width: 860,
    height: 760,
    storage: { authorityRoot: root },
  });
  try {
    await app.waitFor("id:workbench-search-input", { timeout: 60_000 });
    await app.waitFor("id:item-0");
    await app.waitFor("text:待审候选 2");
    assertNoRawTokens(app);

    // Search matches Chinese text in 记忆 and shows cross-tab jump when active tab misses.
    await app.type("id:workbench-search-input", "北坡");
    await app.waitFor("id:search-empty");
    await app.waitFor("id:search-cross-tab-knowledge");
    await app.press("id:search-cross-tab-knowledge");
    await app.waitFor(`text:${KNOWLEDGE_TEXT}`);
    expect(app.shows("id:search-empty")).toBe(false);

    // Clear search from the empty state button.
    await app.press("id:family-cognition");
    await app.waitFor("id:search-empty");
    await app.press("id:search-empty-clear");
    await app.waitFor(`text:${JUDGMENT_TEXT}`);
    expect(app.value("id:workbench-search-input")).toBe("");

    // Toggle Agent Context Preview, switch presets, and confirm distinct sections.
    await app.press("id:toggle-context-preview");
    await app.waitFor("id:context-preview-panel");
    await app.waitFor("id:context-hard-constraints");
    await app.waitFor("id:context-budgeted-hits");
    await app.waitFor(`text:${KNOWLEDGE_TEXT}`);
    await app.press("id:context-budget-compact");
    await app.waitFor("id:context-preview-panel");
    await app.press("id:context-budget-standard");
    await app.waitFor("id:context-budgeted-hits");
    expect(app.shows("id:context-reindex-status")).toBe(false);

    // Open pending candidate queue, adopt one candidate, dismiss the other.
    await app.press("id:toggle-candidate-queue");
    await app.waitFor("id:candidate-queue-panel");
    await app.waitFor(`text:${CANDIDATE_ADOPT}`);
    expect(app.accessibility("id:candidate-adopt-0")?.disabled).toBe(false);
    expect(app.accessibility("id:candidate-dismiss-0")?.disabled).toBe(false);

    // Expand evidence button when present.
    if (app.shows("id:candidate-toggle-0")) {
      await app.press("id:candidate-toggle-0");
    }

    // Adopt the matching candidate row (order is deterministic by store listing).
    const adoptRow0 = app.texts().includes(CANDIDATE_ADOPT);
    expect(adoptRow0).toBe(true);
    const firstRowText = app.accessibility("id:candidate-row-0")?.name ?? "";
    const adoptIndex = firstRowText.includes(CANDIDATE_DISMISS) ? 1 : 0;
    await app.press(`id:candidate-adopt-${adoptIndex}`);
    await app.waitFor("id:workbench-notice");
    await app.waitFor("text:待审候选 1");

    // Dismiss the remaining candidate.
    await app.press("id:candidate-dismiss-0");
    await app.waitFor("text:待审候选 0");
    await app.waitFor("id:candidate-queue-empty");

    // Return to 记忆 and verify promoted candidate appears in reading list, EN search, & context preview.
    await app.press("id:candidate-queue-close");
    await app.press("id:family-memory");
    await app.waitFor(`text:${CANDIDATE_ADOPT}`);
    await app.type("id:workbench-search-input", "generator");
    await app.waitFor(`text:${CANDIDATE_ADOPT}`);
    await app.waitFor("id:context-budgeted-hits");
    await app.waitUntil(() =>
      app.texts().filter((t) => t === CANDIDATE_ADOPT).length >= 2,
    );
    assertNoRawTokens(app);
  } finally {
    app.dispose();
  }
}, 90_000);

test("AC-3.3: supersede with kernel prior versions, real conflict recovery preserving draft, and revoke into retired list", async () => {
  const root = testRoot();
  const { mindId } = await seedStation(root);

  const app = await open("./test-app.tsx", {
    platform: "macos",
    width: 860,
    height: 760,
    storage: { authorityRoot: root },
  });
  try {
    await app.waitFor("id:family-knowledge", { timeout: 60_000 });
    await app.press("id:family-knowledge");
    await app.waitFor(`text:${KNOWLEDGE_TEXT}`);

    // Expand knowledge item and verify always-visible secondary actions.
    await app.press("id:item-0");
    await app.waitFor("id:item-supersede-0");
    await app.waitFor("id:item-revoke-0");

    // Open supersede dialog and test empty validation (calm non-red message).
    await app.press("id:item-supersede-0");
    await app.waitFor("id:supersede-dialog");
    await replaceInput(app, "id:supersede-input", "   ");
    await app.press("id:supersede-confirm");
    await app.waitFor("id:supersede-error");
    expect(app.texts()).toContain("请先填写新内容。");

    // Trigger a REAL server-side optimistic-concurrency conflict while the dialog stays open!
    const otherClient = await openClient(root);
    try {
      const before = await loadFamily(mindId, "knowledge", null, { client: otherClient });
      await supersedeKnowledgeItem(mindId, before.items[0], KNOWLEDGE_EXTERNAL, { client: otherClient });
    } finally {
      await otherClient.close();
    }

    // Submit the user's edited draft against the stale snapshot -> conflict banner keeps draft intact!
    await replaceInput(app, "id:supersede-input", KNOWLEDGE_CONFLICT_DRAFT);
    await app.press("id:supersede-confirm");
    await app.waitFor("id:knowledge-conflict-notice");
    expect(app.value("id:supersede-input")).toBe(KNOWLEDGE_CONFLICT_DRAFT);
    expect(app.accessibility("id:supersede-confirm")?.disabled).toBe(true);
    assertNoRawTokens(app);

    // Refresh latest content -> clears conflict notice, updates current snapshot, preserves draft!
    await app.press("id:knowledge-conflict-refresh");
    await app.waitFor("id:knowledge-conflict-notice", { state: "gone" });
    expect(app.texts()).toContain(KNOWLEDGE_EXTERNAL);
    expect(app.value("id:supersede-input")).toBe(KNOWLEDGE_CONFLICT_DRAFT);
    expect(app.accessibility("id:supersede-confirm")?.disabled).toBe(false);

    // Retry supersede against refreshed revision -> succeeds!
    await replaceInput(app, "id:supersede-input", KNOWLEDGE_SUPERSEDED);
    await app.press("id:supersede-confirm");
    await app.waitFor("id:supersede-dialog", { state: "gone" });
    await app.waitFor(`text:${KNOWLEDGE_SUPERSEDED}`);

    // Verify context preview and collapsed 知识/search exclude old superseded statements.
    await app.press("id:toggle-context-preview");
    await app.waitFor("id:context-budgeted-hits");
    await app.type("id:workbench-search-input", "北坡");
    await app.waitFor(`text:${KNOWLEDGE_SUPERSEDED}`);
    expect(app.texts().filter((t) => t === KNOWLEDGE_TEXT).length).toBe(0);
    expect(app.texts().filter((t) => t === KNOWLEDGE_EXTERNAL).length).toBe(0);

    // Close preview so the list sits near the top; expand replacement row and load kernel history.
    await app.press("id:context-preview-close");
    await app.waitFor("id:context-preview-panel", { state: "gone" });
    await app.press("id:item-0");
    await app.waitFor("id:item-revoke-0");
    await app.waitFor("id:prior-versions-toggle-0");
    expect(app.texts()).toContain("此前的版本（2）");
    await app.press("id:prior-versions-toggle-0");
    await app.waitFor("id:prior-versions-body-0");
    expect(app.texts()).toContain(KNOWLEDGE_EXTERNAL);
    expect(app.texts()).toContain(KNOWLEDGE_TEXT);

    // Clear search and test Esc closing dialogs without crashing.
    await app.press("id:workbench-search-clear");
    await app.waitFor("id:item-revoke-0");
    await app.press("id:item-revoke-0");
    await app.waitFor("id:revoke-dialog");
    await app.keyboard.press("escape");
    await app.waitFor("id:revoke-dialog", { state: "gone" });

    // Revoke the knowledge fact via confirmation dialog.
    await app.press("id:item-revoke-0");
    await app.waitFor("id:revoke-dialog");
    await app.press("id:revoke-confirm");
    await app.waitFor("id:revoke-dialog", { state: "gone" });
    await app.waitFor("id:withdrawn-toggle");
    expect(app.texts().some((text) => text.startsWith("查看已撤回（"))).toBe(true);
    // Wait for context preview to refresh and confirm revoked text is absent while collapsed.
    await app.waitUntil(() => !app.texts().includes(KNOWLEDGE_SUPERSEDED));

    // Expand kernel retired disclosure to confirm revoked item appears only there.
    await app.press("id:withdrawn-toggle");
    await app.waitFor("id:withdrawn-list");
    expect(app.texts()).toContain("已撤回的条目由内核记录并多端同步，不会出现在上方列表、检索结果或上下文预览中。");
    await app.waitUntil(() => app.texts().includes(KNOWLEDGE_SUPERSEDED));
    expect(app.texts()).toContain("已撤回");
    assertNoRawTokens(app);
  } finally {
    app.dispose();
  }
}, 90_000);

test("AC-3.3: externally revoked target stays disabled after conflict refresh and preserves draft", async () => {
  const root = testRoot();
  const { mindId } = await seedStation(root);

  const app = await open("./test-app.tsx", {
    platform: "macos",
    width: 860,
    height: 760,
    storage: { authorityRoot: root },
  });
  try {
    await app.waitFor("id:family-knowledge", { timeout: 60_000 });
    await app.press("id:family-knowledge");
    await app.waitFor(`text:${KNOWLEDGE_TEXT}`);
    await app.press("id:item-0");
    await app.waitFor("id:item-supersede-0");
    await app.press("id:item-supersede-0");
    await app.waitFor("id:supersede-dialog");

    // Revoke the target externally while the supersede dialog is open.
    const otherClient = await openClient(root);
    try {
      const before = await loadFamily(mindId, "knowledge", null, { client: otherClient });
      await revokeKnowledgeItem(mindId, before.items[0], { client: otherClient }, "ext-revoke-test");
    } finally {
      await otherClient.close();
    }

    await replaceInput(app, "id:supersede-input", KNOWLEDGE_CONFLICT_DRAFT);
    await app.press("id:supersede-confirm");
    await app.waitFor("id:knowledge-conflict-notice");
    expect(app.accessibility("id:supersede-confirm")?.disabled).toBe(true);

    // Refresh finds fresh === null -> confirm stays disabled, draft stays intact, copy is honest.
    await app.press("id:knowledge-conflict-refresh");
    await app.waitFor("id:supersede-error");
    expect(app.texts()).toContain("这条知识已被其他进程替代或撤回，你的草稿仍保留在此。");
    expect(app.value("id:supersede-input")).toBe(KNOWLEDGE_CONFLICT_DRAFT);
    expect(app.accessibility("id:supersede-confirm")?.disabled).toBe(true);
    expect(app.accessibility("id:supersede-cancel")?.disabled).toBe(false);
    await app.press("id:supersede-cancel");
    await app.waitFor("id:supersede-dialog", { state: "gone" });
    assertNoRawTokens(app);
  } finally {
    app.dispose();
  }
}, 90_000);

test("AC-3.2 Option 2a: read_only gates all mutations with retry-promote; shared_sqlite allows candidate review", async () => {
  const root = testRoot();
  const { mindId } = await seedStation(root);
  await captureCandidate(root, mindId, "ui-cap-ro", "Read-only candidate inspection check.");

  // 1. Mounted MindWindow in read_only mode disables import, candidate review, and knowledge writes.
  const app = await open("./test-app.tsx", {
    platform: "macos",
    width: 860,
    height: 760,
    storage: { authorityRoot: root, scenario: "readonly-locked" },
  });
  try {
    await app.waitFor("id:readonly-banner", { timeout: 60_000 });
    expect(app.texts()).toContain("重试获取写入权限");
    await app.waitFor("id:open-import");
    expect(app.accessibility("id:open-import")?.disabled).toBe(true);

    await app.waitFor("id:toggle-candidate-queue");
    await app.press("id:toggle-candidate-queue");
    await app.waitFor("id:candidate-queue-panel");
    expect(app.accessibility("id:candidate-adopt-0")?.disabled).toBe(true);
    expect(app.accessibility("id:candidate-dismiss-0")?.disabled).toBe(true);

    await app.press("id:family-knowledge");
    await app.waitFor(`text:${KNOWLEDGE_TEXT}`);
    await app.press("id:item-0");
    await app.waitFor("id:item-supersede-0");
    expect(app.accessibility("id:item-supersede-0")?.disabled).toBe(true);
    expect(app.accessibility("id:item-revoke-0")?.disabled).toBe(true);
    expect(app.texts()).toContain("只读模式下知识替代与撤回暂不可用。");
    assertNoRawTokens(app);
  } finally {
    app.dispose();
  }

  // 2. Option 2a pure-SQLite review contract: createViewer reports `shared_sqlite` while
  //    `reviewCandidate` succeeds through `useClient.review` without attaching `journalDir`.
  const roClient = await openClient(root);
  await roClient.close();
  const sharedUseClient: UseClient = async (work) => {
    const client = await openClient(root);
    try {
      const proxy = new Proxy(client, {
        get(target, prop, receiver) {
          if (prop === "accessMode") return () => "shared_sqlite";
          const value = Reflect.get(target, prop, receiver);
          return typeof value === "function" ? value.bind(target) : value;
        },
      });
      return await work(proxy);
    } finally {
      await client.close();
    }
  };
  sharedUseClient.review = (work) => runCandidateReview(root, work);

  const viewer = createViewer(sharedUseClient);
  await viewer.load();
  expect(viewer.accessMode()).toBe("shared_sqlite");
  viewer.newMind();
  expect(viewer.view().creating).toBe(false);

  const pending = await loadPendingCandidates(mindId, { useClient: sharedUseClient });
  expect(pending.items.length).toBe(1);
  const adopted = await reviewCandidate(mindId, pending.items[0], "adopt", { useClient: sharedUseClient });
  expect(adopted.outcome).toBe("promoted");
}, 90_000);

test("AC-3.4: wide (860x760) and narrow (360x680) startup keep workbench controls unclipped with Esc closing dialogs", async () => {
  const root = testRoot();
  const { mindId } = await seedStation(root);
  await captureCandidate(root, mindId, "ui-cap-layout", "Layout boundary candidate.");

  for (const size of [{ width: 860, height: 760 }, { width: 360, height: 680 }]) {
    const app = await open("./test-app.tsx", {
      platform: "macos",
      width: size.width,
      height: size.height,
      storage: { authorityRoot: root },
    });
    try {
      await app.waitFor("id:workbench-search-input", { timeout: 60_000 });
      await app.waitFor("id:toggle-candidate-queue");
      await app.waitFor("id:toggle-context-preview");

      assertInViewport(app, "id:toggle-candidate-queue", size.width, size.height);
      assertInViewport(app, "id:toggle-context-preview", size.width, size.height);
      assertInViewport(app, "id:workbench-search-input", size.width, size.height);

      // Context preview & candidate queue sit inside the scrolling reading column, so verify
      // zero horizontal overflow at both 860x760 and 360x680 startup.
      await app.press("id:toggle-context-preview");
      await app.waitFor("id:context-preview-panel");
      assertInViewport(app, "id:context-preview-panel", size.width, size.height, true);
      await app.press("id:context-preview-close");
      await app.waitFor("id:context-preview-panel", { state: "gone" });

      await app.press("id:toggle-candidate-queue");
      await app.waitFor("id:candidate-queue-panel");
      assertInViewport(app, "id:candidate-queue-panel", size.width, size.height, true);

      await app.press("id:family-knowledge");
      await app.waitFor(`text:${KNOWLEDGE_TEXT}`);
      await app.press("id:item-0");
      await app.waitFor("id:item-supersede-0");
      await app.press("id:item-supersede-0");
      await app.waitFor("id:supersede-dialog");
      assertInViewport(app, "id:supersede-dialog", size.width, size.height);

      await app.keyboard.press("escape");
      await app.waitFor("id:supersede-dialog", { state: "gone" });
      assertNoRawTokens(app);
    } finally {
      app.dispose();
    }
  }
}, 90_000);

function deferred<T>() {
  let resolve!: (value: T | PromiseLike<T>) => void;
  let reject!: (reason?: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

async function flushMicrotasks() {
  // Drain nested async/await chains (handle.review -> withMindHandle -> reviewClient -> .then)
  // plus any queued reactive effects before asserting settled controller state.
  await new Promise<void>((resolve) => setTimeout(resolve, 0));
}

test("PR #279: reviewEpoch stays decoupled from Knowledge modal mutationEpoch, contextPreset resets per Mind, and mid-review switch stays isolated", async () => {
  const activeMindId = signal("mind-a");
  const pendingReview = signal<ReturnType<typeof deferred<{ outcome: string; recordIds: string[] }>> | null>(null);
  const reviewClient: UseClient = async (work) => {
    const fakeClient = {
      accessMode: () => "read_write",
      openMind: async () => ({
        listRecords: async () => ({ records: [], nextCursor: null }),
        listKnowledge: async () => ({ entries: [], nextCursor: null }),
        listPendingCandidates: async () => ({ candidates: [], nextCursor: null }),
        listIngestRuns: async () => [],
        getProfile: async () => null,
        review: async () => {
          const current = pendingReview();
          if (!current) throw new Error("missing deferred review");
          return current.promise;
        },
        close: () => {},
      }),
    } as unknown as Parameters<Parameters<UseClient>[0]>[0];
    return work(fakeClient);
  };
  reviewClient.review = reviewClient;

  const sampleKnowledge: ReadingItem = {
    id: "ke_fact_sample",
    text: KNOWLEDGE_TEXT,
    date: "10 月 22 日",
    path: "logs/october-station.md",
    evidence: [],
    tag: null,
    prior: null,
    revision: 1,
    entryType: "fact",
    canonicalName: "record",
  };
  const candidateA: PendingCandidate = {
    id: "cand_a",
    text: CANDIDATE_ADOPT,
    kind: null,
    date: null,
    path: null,
    sourceExcerpt: null,
    revision: 1,
    occurredAt: null,
    createdAt: "2026-10-22T00:00:00Z",
    evidence: [],
  };
  const candidateB: PendingCandidate = {
    ...candidateA,
    id: "cand_b",
    text: CANDIDATE_DISMISS,
  };

  const controller = createFamiliesController({
    get mindId() { return activeMindId(); },
    name: STATION,
    latestRunId: null,
    runs: 1,
    accessMode: "read_write",
    reviewClient,
  });

  // 1. Opening and closing Knowledge modals while a candidate review is in flight MUST NOT
  //    invalidate the review's epoch, suppress refresh/notice, or leave controls stuck busy.
  const firstAdopt = deferred<{ outcome: string; recordIds: string[] }>();
  pendingReview.set(firstAdopt);
  const revBeforeAdopt = controller.workbenchRevision();
  controller.handleReview(candidateA, "adopt");
  expect(controller.candidateBusyId()).toBe(candidateA.id);
  expect(controller.candidateBusyAction()).toBe("adopt");

  controller.openSupersede(sampleKnowledge);
  controller.closeSupersede();
  controller.openRevoke(sampleKnowledge);
  controller.closeRevoke();

  firstAdopt.resolve({ outcome: "promoted", recordIds: ["rec_1"] });
  await flushMicrotasks();

  expect(controller.candidateBusyId()).toBeNull();
  expect(controller.candidateBusyAction()).toBeNull();
  expect(controller.workbenchRevision()).toBe(revBeforeAdopt + 1);
  expect(controller.notice()?.text).toBe("已采纳为记忆，检索与上下文预览已更新。");

  // 1b. Rejection after modal open/close also clears busy state and surfaces failure notice.
  const failedDismiss = deferred<{ outcome: string; recordIds: string[] }>();
  pendingReview.set(failedDismiss);
  controller.handleReview(candidateA, "dismiss");
  expect(controller.candidateBusyId()).toBe(candidateA.id);
  controller.openSupersede(sampleKnowledge);
  controller.closeSupersede();
  failedDismiss.reject(new Error("transient review failure"));
  await flushMicrotasks();

  expect(controller.candidateBusyId()).toBeNull();
  expect(controller.candidateBusyAction()).toBeNull();
  expect(controller.notice()?.text).toBe("暂时无法处理该候选，请再试一次。");

  // 2. contextPreset resets to "standard" when switching Mind, and a stale review resolving after
  //    switching mindId suppresses updates without disabling or clobbering the new Mind's controls.
  controller.contextPreset.set("compact");
  expect(controller.contextPreset()).toBe("compact");

  const staleReview = deferred<{ outcome: string; recordIds: string[] }>();
  pendingReview.set(staleReview);
  const revBeforeSwitch = controller.workbenchRevision();
  controller.handleReview(candidateA, "adopt");
  expect(controller.candidateBusyId()).toBe(candidateA.id);

  activeMindId.set("mind-b");
  await flushMicrotasks();
  expect(controller.contextPreset()).toBe("standard");
  expect(controller.candidateBusyId()).toBeNull();
  expect(controller.candidateBusyAction()).toBeNull();
  expect(controller.notice()).toBeNull();

  // Start a review on the new Mind so we also prove stale resolution cannot clear it.
  const mindBReview = deferred<{ outcome: string; recordIds: string[] }>();
  pendingReview.set(mindBReview);
  controller.handleReview(candidateB, "dismiss");
  expect(controller.candidateBusyId()).toBe(candidateB.id);

  // Settle the stale review from mind-a: must be completely suppressed on mind-b.
  staleReview.resolve({ outcome: "promoted", recordIds: ["rec_stale"] });
  await flushMicrotasks();
  expect(controller.candidateBusyId()).toBe(candidateB.id);
  expect(controller.candidateBusyAction()).toBe("dismiss");
  expect(controller.workbenchRevision()).toBe(revBeforeSwitch);
  expect(controller.notice()).toBeNull();

  // Settling mind-b's own review clears controls, increments revision, and posts notice.
  mindBReview.resolve({ outcome: "dropped", recordIds: [] });
  await flushMicrotasks();
  expect(controller.candidateBusyId()).toBeNull();
  expect(controller.candidateBusyAction()).toBeNull();
  expect(controller.workbenchRevision()).toBe(revBeforeSwitch + 1);
  expect(controller.notice()?.text).toBe("已忽略该候选。");

  // 3. A -> B -> A with a second review for the SAME candidate ID: when the stale first review
  //    settles, it must NOT clear the newer review's busy state or post a stale refresh/notice.
  activeMindId.set("mind-a");
  await flushMicrotasks();
  const revBeforeABA = controller.workbenchRevision();
  const staleSameCand = deferred<{ outcome: string; recordIds: string[] }>();
  pendingReview.set(staleSameCand);
  controller.handleReview(candidateA, "adopt");
  expect(controller.candidateBusyId()).toBe(candidateA.id);
  expect(controller.candidateBusyAction()).toBe("adopt");

  activeMindId.set("mind-b");
  await flushMicrotasks();
  activeMindId.set("mind-a");
  await flushMicrotasks();
  expect(controller.candidateBusyId()).toBeNull();

  const freshSameCand = deferred<{ outcome: string; recordIds: string[] }>();
  pendingReview.set(freshSameCand);
  controller.handleReview(candidateA, "dismiss");
  expect(controller.candidateBusyId()).toBe(candidateA.id);
  expect(controller.candidateBusyAction()).toBe("dismiss");

  staleSameCand.resolve({ outcome: "promoted", recordIds: ["rec_stale_aba"] });
  await flushMicrotasks();
  expect(controller.candidateBusyId()).toBe(candidateA.id);
  expect(controller.candidateBusyAction()).toBe("dismiss");
  expect(controller.workbenchRevision()).toBe(revBeforeABA);
  expect(controller.notice()).toBeNull();

  freshSameCand.resolve({ outcome: "dropped", recordIds: [] });
  await flushMicrotasks();
  expect(controller.candidateBusyId()).toBeNull();
  expect(controller.candidateBusyAction()).toBeNull();
  expect(controller.workbenchRevision()).toBe(revBeforeABA + 1);
  expect(controller.notice()?.text).toBe("已忽略该候选。");
});
