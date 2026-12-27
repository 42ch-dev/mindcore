import { expect, open, test } from "nsh/test";
import { MindcoreClient } from "mindcore";
import type { IngestStep, MindHandle, RoleReply, RoleRequest, SourceDocumentInput } from "mindcore";
import { alreadyAnalyzedBar, latestRun, readRun, runBarOf, unreadableBar } from "./run";

import { A, B, answer } from "./station.fixture";

const NAME = "白湖科考站";

// The headless VM has no filesystem grant. The test runner owns this invocation's scratch tree.
const ROOT = `.nsh/mind-viewer-test-${Date.now()}-${crypto.randomUUID()}`;

function owner() {
  const authorityRoot = `${ROOT}/${crypto.randomUUID()}`;
  // Opening the synthetic authority creates its own tenant directory before the first write.
  return { authorityRoot, tenant: "local", principalId: "local_viewer", journalDir: `${authorityRoot}/tenants/local` };
}

async function create(client: MindcoreClient) {
  const mind = await client.createMind({ displayName: NAME });
  await client.saveProfile(mind.id, { name: NAME, tags: [], description: null, aliases: [] });
  return { id: mind.id, handle: await client.openMind(mind.id) };
}

async function start(handle: MindHandle, runId: string, documents: SourceDocumentInput[]) {
  const imported = await handle.importDocuments({ batchId: `batch.${runId}`, documents });
  return handle.startIngest({ runId, import: imported, sourceNote: null });
}


async function finish(
  handle: MindHandle,
  runId: string,
  step: IngestStep,
  reply: (request: RoleRequest) => RoleReply = answer,
) {
  for (let i = 0; i < 20; i++) {
    if (step.kind === "finished") return readRun(handle, runId);
    const request = step.request;
    if (!request) throw new Error("missing role request");
    step = await handle.ingestAnswer({ runId, callId: request.callId, reply: reply(request) });
  }
  throw new Error("the two-document fixture did not finish");
}

test("only settled documents count; reopening continues the rest without duplicate writes", async () => {
  const options = owner();
  let client = await MindcoreClient.open(options);
  const runId = "run.pause";
  try {
    const { id, handle } = await create(client);
    expect(await latestRun(handle)).toBe(null);
    let step = await start(handle, runId, [A, B]);
    const initial = runBarOf(await readRun(handle, runId), NAME, { live: true });
    expect(initial.title).toBe("正在分析 · 0/2 份文档");
    expect(initial.actions).toEqual([]);
    for (let i = 0; i < 10; i++) {
      const request = step.request;
      if (!request) throw new Error("expected work for the next document");
      step = await handle.ingestAnswer({ runId, callId: request.callId, reply: answer(request) });
      if ((await handle.ingestStatus(runId)).settledDocuments === 1) break;
    }
    const live = runBarOf(await readRun(handle, runId), NAME, { live: true });
    expect(live.title).toBe("正在分析 · 1/2 份文档");
    expect(live.documents).toEqual([{ path: A.path, settled: true }, { path: B.path, settled: false }]);
    await client.close();

    client = await MindcoreClient.open(options);
    const reopened = await client.openMind(id);
    const latest = await latestRun(reopened);
    expect(latest?.runId).toBe(runId);
    expect(latest?.settledDocuments).toBe(1);
    const read = await readRun(reopened, runId);
    const stopped = runBarOf(read, NAME, { live: false, cause: "closed" });
    expect(stopped.title).toBe("分析在 1/2 份文档后中断（应用被关闭）");
    expect(stopped.note).toBe("已完成的文档已经计入，其余的还没有结果，也不会重复。");
    expect(stopped.documents).toEqual(live.documents);
    expect(stopped.actions.map((action) => action.label)).toEqual(["继续分析"]);
    const bar = await open("./RunBarHarness.tsx", {
      platform: "macos", width: 880, storage: { model: JSON.stringify(stopped) },
    });
    try {
      await bar.waitFor("id:run-continue");
      expect(bar.accessibility("id:run-document-0")?.name).toBe(`${A.path}，已完成`);
      expect(bar.accessibility("id:run-document-1")?.name).toBe(`${B.path}，未计入`);
      expect(bar.layout("id:run-document-1")?.y).toBe(bar.layout("id:run-document-0")?.y);
      await bar.setViewport(320, 640);
      const first = bar.layout("id:run-document-0");
      const second = bar.layout("id:run-document-1");
      const resume = bar.layout("id:run-continue");
      if (!first || !second || !resume) throw new Error("missing narrow progress or action");
      expect(second.y).toBeGreaterThan(first.y);
      expect(resume.y).toBeGreaterThan(second.y);
      expect(resume.x + resume.width).toBeLessThanOrEqual(320);
      expect(resume.clipped).toBe(false);
      expect(bar.accessibility("id:run-continue")?.name).toBe("继续分析");
      await bar.keyboard.press("tab");
      await bar.keyboard.press("enter");
      expect(bar.texts()).toContain("continue");
    } finally {
      bar.dispose();
    }
    const asked: string[] = [];
    const done = await finish(reopened, runId, await reopened.ingestStep(runId), (request) => {
      if (request.documentId) asked.push(request.documentId);
      return answer(request);
    });
    expect(asked).not.toContain(read.status.documents[0].documentId);
    expect(asked).toContain(read.status.documents[1].documentId);
    expect(done.status.settledDocuments).toBe(2);
    expect(done.contributions?.memoryRecordIds.length).toBe(1);
    expect(done.contributions?.knowledgeEntryIds.length).toBe(1);
    expect(runBarOf(done, NAME, { live: false }).title).toBe("分析完成：2 份文档，新增 2 条。");
  } finally {
    await client.close();
  }
});

test("nothing to infer is valid, not a settled document or a new item", async () => {
  const client = await MindcoreClient.open(owner());
  try {
    const { handle } = await create(client);
    const runId = "run.nothing";
    const read = await finish(handle, runId, await start(handle, runId, [B]), (request) =>
      request.role === "access"
        ? { kind: "output", value: { access: "none", anchors: [], date_quote: null } }
        : answer(request));
    expect(read.status.settledDocuments).toBe(0);
    expect(read.status.documents[0].state).toBe("nothing_to_infer");
    const model = runBarOf(read, NAME, { live: false });
    expect(model.title).toBe(`分析完成：1 份文档，没有属于${NAME}视角的新增内容；其中 1 份没有与${NAME}有关的内容。`);
    expect(model.actions.map((action) => action.label)).toEqual(["关闭"]);
  } finally {
    await client.close();
  }
});

test("a judgment is new only once; a revision offers the judgment before dismissal", async () => {
  const client = await MindcoreClient.open(owner());
  try {
    const { handle } = await create(client);
    const judge = (request: RoleRequest) => answer(request, true);
    const first = await finish(handle, "first", await start(handle, "first", [A]), judge);
    const original = runBarOf(first, NAME, { live: false });
    expect(original.title).toBe("分析完成：1 份文档，新增 2 条。");
    expect(original.actions.map((action) => action.id)).toEqual(["close"]);
    const changed = { ...B, path: A.path };
    const [repeat, update] = await handle.sourceIdentities({ documents: [A, changed] });
    expect(repeat.analyzed).toBe(true);
    expect(update.analyzed).toBe(false);
    const already = alreadyAnalyzedBar();
    expect(already.title).toBe("这批材料已经分析过：没有新的证据，没有新增或修改任何条目。");
    expect(already.actions.map((action) => action.label)).toEqual(["关闭"]);
    const second = await finish(handle, "second", await start(handle, "second", [changed]), judge);
    const revision = runBarOf(second, NAME, { live: false });
    expect(runBarOf({ status: second.status, contributions: first.contributions }, NAME, { live: false }))
      .toEqual(unreadableBar());
    expect(revision.title).toBe("分析完成：1 份文档，新增 1 条，更新 1 个判断。");
    expect((await latestRun(handle))?.runId).toBe("second");
    expect(runBarOf(await readRun(handle, "first"), NAME, { live: false })).toEqual(original);
    const bar = await open("./RunBarHarness.tsx", {
      platform: "macos", width: 320, storage: { model: JSON.stringify(revision) },
    });
    try {
      await bar.waitFor("id:run-judge");
      expect(bar.accessibility("id:run-judge")?.name).toBe("看判断");
      expect(bar.accessibility("id:run-close")?.name).toBe("关闭");
      expect(bar.shows("id:run-documents")).toBe(false);
      expect(bar.shows("id:run-continue")).toBe(false);
      await bar.keyboard.press("tab");
      await bar.keyboard.press("space");
      expect(bar.texts()).toContain("judge");
      await bar.keyboard.press("tab");
      await bar.keyboard.press("enter");
      expect(bar.texts()).toContain("close");
    } finally {
      bar.dispose();
    }
  } finally {
    await client.close();
  }
});

test("an uncertain document is named but not credited until the same call settles", async () => {
  const client = await MindcoreClient.open(owner());
  try {
    const { handle } = await create(client);
    const runId = "run.uncertain";
    const first = await start(handle, runId, [A]);
    if (!first.request) throw new Error("expected an access call");
    const callId = first.request.callId;
    const again = await handle.ingestAnswer({ runId, callId, reply: { kind: "failed", detail: "ETIMEDOUT" } });
    expect(again.request?.callId).toBe(callId);
    const read = await readRun(handle, runId);
    const unknown = runBarOf(read, NAME, { live: false, cause: "timeout" });
    expect(unknown.title).toBe("分析在 0/1 份文档后中断（请求超时）");
    expect(unknown.uncertain).toEqual([`「${A.path}」的结果还不确定。它没有计入，也没有显示。`]);
    const model = runBarOf(read, NAME, { live: false, cause: "timeout", delivery: "sent" });
    expect(model.title).toBe("分析在 0/1 份文档后中断（模型没有在限定时间内回答）");
    expect(model.uncertain).toEqual([
      `「${A.path}」的结果还不确定：已经发出，但没有收到可以确认的回答。它没有计入，也没有显示。`,
    ]);
    expect(model.documents).toEqual([{ path: A.path, settled: false }]);
    expect(read.contributions).toBe(null);
    const blocked = runBarOf(read, NAME, { live: false, cause: "timeout", delivery: "blocked" });
    expect(blocked.title).toBe("分析在 0/1 份文档后中断（请求超时）");
    expect(blocked.uncertain).toEqual([
      `「${A.path}」的这次请求没有发出。这份文档没有计入，也没有显示。`,
    ]);
    expect(blocked.uncertain[0]).not.toContain("已经发出");
    const bar = await open("./RunBarHarness.tsx", {
      platform: "macos", width: 320, host: {}, storage: { model: JSON.stringify(model) },
    });
    let next = again;
    try {
      await bar.waitFor("id:run-continue");
      await bar.press("id:run-continue");
      await bar.host.send("progress", runBarOf(read, NAME, { live: true }));
      expect(bar.shows("id:run-continue")).toBe(false);
      expect(bar.texts()).toContain("正在分析");
      expect(bar.texts()).toContain(" · 0/1 份文档");
      const title = bar.layout("id:run-title");
      expect(bar.layout("id:run-count")?.y).toBe(title?.y);

      // Settle the document, leaving the judgment batch outstanding.
      for (let i = 0; i < 5 && next.request?.documentId; i++) {
        const request = next.request;
        next = await handle.ingestAnswer({ runId, callId: request.callId, reply: answer(request) });
      }
      await bar.host.send("progress", runBarOf(await readRun(handle, runId), NAME, { live: true }));
      expect(bar.texts()).toContain("正在分析");
      expect(bar.texts()).toContain(" · 1/1 份文档");
      expect(bar.layout("id:run-title")).toEqual(title);
      expect(bar.layout("id:run-count")?.y).toBe(title?.y);
    } finally {
      bar.dispose();
    }
    const finished = await finish(handle, runId, next);
    expect(finished.status.settledDocuments).toBe(1);
    expect(finished.contributions?.memoryRecordIds.length).toBe(1);
    expect(runBarOf(finished, NAME, { live: false }).uncertain).toEqual([]);
  } finally {
    await client.close();
  }
});

test("a long completed sentence stays readable above the close button at 470px", async () => {
  const model = {
    kind: "completed",
    title: "分析完成：7 份文档，新增 3 条；其中 5 份没有与白湖科考站有关的内容。",
    note: null,
    uncertain: [],
    documents: [],
    actions: [{ id: "close", label: "关闭" }],
  };
  const bar = await open("./RunBarHarness.tsx", {
    platform: "macos", width: 470, height: 400, storage: { model: JSON.stringify(model) },
  });
  try {
    await bar.waitFor("id:run-close");
    const title = bar.layout("id:run-title");
    const close = bar.layout("id:run-close");
    if (!title || !close) throw new Error("missing progress or close layout");

    expect(title.clipped).toBe(false);
    expect(close.clipped).toBe(false);
    expect(title.x).toBeGreaterThanOrEqual(0);
    expect(title.x + title.width).toBeLessThanOrEqual(470);
    expect(title.y + title.height).toBeLessThanOrEqual(close.y);
    expect(title.width).toBeGreaterThan(close.width);
    expect(title.height).toBeGreaterThan(20);
    expect(bar.texts()).toContain(model.title.replace("；", "；\n"));
    expect(bar.accessibility("id:run-close")?.name).toBe("关闭");
  } finally {
    bar.dispose();
  }
});

test("a terminal failure credits settled work but offers no impossible continuation", async () => {
  // Option 2a permits pure-SQLite settlement even when `journalDir` is omitted, so a journal-less
  // authority now completes normally. Settle document A for real against MindcoreClient, then wrap
  // the handle to report a terminal failure on document B so runBarOf credits the settled work
  // without offering a continuation.
  const client = await MindcoreClient.open({ ...owner(), journalDir: null });
  try {
    const { handle } = await create(client);
    let step = await start(handle, "failed", [A, B]);
    for (let i = 0; i < 10; i++) {
      const request = step.request;
      if (!request) throw new Error("expected work for the first document");
      step = await handle.ingestAnswer({ runId: "failed", callId: request.callId, reply: answer(request) });
      if ((await handle.ingestStatus("failed")).settledDocuments === 1) break;
    }
    const partial = await handle.ingestStatus("failed");
    expect(partial.settledDocuments).toBe(1);
    expect(partial.documents[0].state).toBe("settled");

    const terminalStatus = {
      ...partial,
      state: "failed" as const,
      documents: partial.documents.map((doc, index) =>
        index === 1 ? { ...doc, state: "failed" as const } : doc,
      ),
    };
    const wrapped = new Proxy(handle, {
      get(target, prop, receiver) {
        if (prop === "ingestStatus") {
          return async (runId: string) =>
            runId === "failed" ? terminalStatus : target.ingestStatus(runId);
        }
        const value = Reflect.get(target, prop, receiver);
        return typeof value === "function" ? value.bind(target) : value;
      },
    });

    const failed = await readRun(wrapped, "failed");
    expect(failed.status.state).toBe("failed");
    expect(failed.contributions).toBe(null);
    const model = runBarOf(failed, NAME, { live: true });
    expect(model.title).toBe("分析未能完成，已计入 1/2 份文档。");
    expect(model.actions.map((action) => action.label)).toEqual(["关闭"]);
    expect(runBarOf(await readRun(wrapped, "failed"), NAME, { live: false })).toEqual(model);
    await expect(readRun(wrapped, "unknown")).rejects.toThrow();
  } finally {
    await client.close();
  }
});

test("absent contributions and missing paths invent no evidence", () => {
  const status = { runId: "run.one", state: "completed", documents: [], totalDocuments: 1, settledDocuments: 1 };
  const missing = runBarOf({ status, contributions: null }, NAME, { live: false });
  expect(missing).toEqual(unreadableBar());
  expect(missing.title).toBe("现在无法读取分析进度，请再试一次。");
  const documents = [{ documentId: "private", version: 1, path: null, state: "uncertain" as const }];
  const pathless = runBarOf({
    status: { ...status, state: "extracting", documents, settledDocuments: 0 }, contributions: null,
  }, NAME, { live: false });
  expect(pathless.title).toBe("分析在 0/1 份文档后中断");
  expect(pathless.uncertain[0]).toContain("没有计入");
  expect(pathless.uncertain[0]).not.toContain("private");
  expect(pathless.documents).toEqual([]);
});

test("actionable turn failure causes render calm Chinese copy, keep 继续分析 only, and preserve delivery honesty", () => {
  const status = {
    runId: "run.causes",
    state: "extracting",
    documents: [{ documentId: "doc_1", version: 1, path: "note.md", state: "uncertain" as const }],
    totalDocuments: 1,
    settledDocuments: 0,
  };
  const causes = [
    ["rate_limited", "RATE_LIMITED", "过于频繁"],
    ["quota_exceeded", "QUOTA_EXCEEDED", "额度已用尽"],
    ["model_not_found", "MODEL_NOT_FOUND", "模型当前不可用"],
    ["context_overflow", "CONTEXT_OVERFLOW", "上下文上限"],
    ["protocol_error", "PROTOCOL_ERROR", "内存上限"],
  ] as const;

  for (const [cause, rawCode, expectedHint] of causes) {
    const blocked = runBarOf({ status, contributions: null }, NAME, { live: false, cause, delivery: "blocked" });
    expect(blocked.kind).toBe("interrupted");
    expect(blocked.title).toContain(expectedHint);
    expect(blocked.title).not.toContain(rawCode);
    expect(blocked.title).not.toContain(cause);
    expect(blocked.actions).toEqual([{ id: "continue", label: "继续分析" }]);
    expect(blocked.uncertain).toEqual(["「note.md」的这次请求没有发出。这份文档没有计入，也没有显示。"]);

    const sent = runBarOf({ status, contributions: null }, NAME, { live: false, cause, delivery: "sent" });
    expect(sent.title).toContain(expectedHint);
    expect(sent.actions).toEqual([{ id: "continue", label: "继续分析" }]);
    expect(sent.uncertain).toEqual([
      "「note.md」的结果还不确定：已经发出，但没有收到可以确认的回答。它没有计入，也没有显示。",
    ]);
  }
});

test("the isolated entry opens the original window on a fresh authority", async () => {
  const app = await open("./test-app.tsx", {
    platform: "macos", width: 360, storage: { authorityRoot: ROOT },
  });
  try {
    await app.waitFor("id:create-submit");
    expect(app.texts()).toContain("Mind Viewer");
    expect(app.shows("label:名称")).toBe(true);
    expect(app.shows("id:run-bar")).toBe(false);
  } finally {
    app.dispose();
  }
});
