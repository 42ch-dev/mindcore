// The import tail against real previews: equal content counts once, a batch sends only the
// documents this Mind has not settled, and only a resolved destination outside a running
// analysis offers a confirm. Nothing here picks a folder, writes, sends or starts a run.
import { signal } from "nsh";
import { expect, test } from "nsh/test";
import type { FolderListing } from "folder-source";

import { previewFolder, type FolderIntake, type Identify, type Identity } from "../intake/preview";
import {
  ANALYZED_SENTENCE,
  EMPTY_SENTENCE,
  RUNNING_SENTENCE,
  UNKNOWN_DESTINATION,
  confirmBatch,
  consentPlan,
  importSession,
  initialSelection,
  noteOf,
  previewSentence,
  toggleDocument,
  type ConsentBatch,
  type Destination,
} from "./consent";

const DESTINATION: Destination = {
  host: "白湖工作站",
  provider: "loopback",
  model: "synthetic-model",
};
const OTHER: Destination = {
  host: "另一台工作站",
  provider: "another",
  model: "another-model",
};

const bytes = (text: string) => new TextEncoder().encode(text);

interface Listed {
  path: string;
  text: string;
}

/** One folder listing and its reads, as the module would answer them. */
function folderOf(listed: readonly Listed[], truncated = false) {
  const bodies = new Map(listed.map((entry) => [entry.path, bytes(entry.text)]));
  const intake: FolderIntake = {
    async list(): Promise<FolderListing> {
      return {
        entries: listed.map((entry) => ({
          name: entry.path,
          path: entry.path,
          kind: "file",
          bytes: bodies.get(entry.path)!.length,
          reason: null,
        })),
        truncated,
      };
    },
    async read(name: string) {
      const body = bodies.get(name);
      if (body === undefined) {
        throw new Error(`\`${name}\` is gone`);
      }
      return { name, bytes: body };
    },
    close() {
      bodies.clear();
    },
  };
  return intake;
}

/** Equal text is equal content; nothing is in the Mind yet. */
const freshIdentity: Identify = async ({ documents }) =>
  documents.map((document) => ({
    digest: `content:${document.bytes}`,
    present: false,
    analyzed: false,
  }));

/** Whatever the text, the Mind already holds and settled it. */
const settledIdentity: Identify = async ({ documents }) =>
  documents.map((document) => ({
    digest: `content:${document.bytes}`,
    present: true,
    analyzed: true,
  }));

test("equal content counts once and only the unread documents enter the batch", async () => {
  const preview = await previewFolder(
    folderOf([
      { path: "a.md", text: "同一份观察" },
      { path: "b.md", text: "同一份观察" },
      { path: "c.md", text: "另一份观察" },
      { path: "照片.jpg", text: "不是文本" },
      { path: ".DS_Store", text: "系统文件" },
    ]),
    freshIdentity,
  );

  // Two documents, because the same content is one document in the whole sheet.
  expect(preview.documents.map((document) => document.path)).toEqual(["a.md", "c.md"]);
  expect(preview.documents[0].aliases).toEqual(["b.md"]);
  const reasons = preview.excluded.map((item) => [item.path, item.reason]);
  expect(reasons).toContainEqual(["b.md", "alias"]);
  expect(reasons).toContainEqual(["照片.jpg", "not_text"]);
  expect(reasons).toContainEqual([".DS_Store", "system"]);
  expect(previewSentence(preview)).toBe("解析为 2 份 Markdown 文档 · 3 项未纳入");

  const plan = consentPlan({
    name: "白湖科考站",
    preview,
    destination: DESTINATION,
    running: false,
    note: "  十月记录  ",
  });
  expect(plan.kind).toBe("ready");
  if (plan.kind !== "ready") {
    throw new Error("a resolved destination outside a run was not ready");
  }
  expect(plan.count).toBe(2);
  expect(plan.sentence).toContain("这 2 份文档、「白湖科考站」的定义、本批备注");
  expect(plan.sentence).toContain("相关的过往事实、判断及其证据（如有）");
  expect(plan.sentence).toContain("白湖工作站 上的 loopback / synthetic-model");
  expect(plan.sentence).not.toContain("十月记录");
  expect(plan.batch.documents.map((document) => document.path)).toEqual(["a.md", "c.md"]);
  expect(plan.batch.note).toBe("十月记录");
  expect(plan.batch.destination).toEqual(DESTINATION);
  expect(confirmBatch(plan)?.documents.length).toBe(2);
  // Nothing was removed from the preview by asking for a batch.
  expect(preview.documents.length).toBe(2);
  expect(preview.documents.every((document) => document.eligible)).toBe(true);
});

test("an overlapping batch sends only its unread documents and a settled batch sends nothing", async () => {
  const disposed: Record<string, { present: boolean; analyzed: boolean }> = {
    "a-已分析.md": { present: true, analyzed: true },
    "b-新增.md": { present: false, analyzed: false },
    "c-未完成.md": { present: true, analyzed: false },
  };
  const mixed: Identify = async ({ documents }) =>
    documents.map((document) => ({
      digest: `content:${document.bytes}`,
      ...(disposed[document.path] ?? { present: false, analyzed: false }),
    }));

  const preview = await previewFolder(
    folderOf([
      { path: "a-已分析.md", text: "已经分析过的内容" },
      { path: "b-新增.md", text: "第一次出现的内容" },
      { path: "c-未完成.md", text: "导入过但还没有完成的内容" },
    ]),
    mixed,
  );
  expect(preview.documents.filter((document) => !document.eligible).map((document) => document.path)).toEqual([
    "a-已分析.md",
  ]);

  const plan = consentPlan({
    name: "白湖科考站",
    preview,
    destination: DESTINATION,
    running: false,
    note: "",
  });
  expect(plan.kind).toBe("ready");
  if (plan.kind !== "ready") {
    throw new Error("an overlapping batch was not ready");
  }
  expect(plan.count).toBe(2);
  expect(plan.batch.documents.map((document) => document.path)).toEqual([
    "b-新增.md",
    "c-未完成.md",
  ]);
  expect(plan.batch.note).toBe(null);
  expect(plan.sentence).toContain("这 2 份文档、「白湖科考站」的定义");
  expect(plan.sentence).toContain("相关的过往事实、判断及其证据（如有）");
  expect(plan.sentence).not.toContain("备注");

  // Everything settled: 已分析过, with nothing to confirm.
  const settled = await previewFolder(
    folderOf([{ path: "a-已分析.md", text: "已经分析过的内容" }]),
    settledIdentity,
  );
  const analyzed = consentPlan({
    name: "白湖科考站",
    preview: settled,
    destination: DESTINATION,
    running: false,
    note: "",
  });
  expect(analyzed.kind).toBe("analyzed");
  expect(analyzed.sentence).toBe(ANALYZED_SENTENCE);
  expect(confirmBatch(analyzed)).toBe(null);
});

test("an unknown destination, a running analysis and an empty selection send nothing", async () => {
  const preview = await previewFolder(
    folderOf([
      { path: "a.md", text: "一份观察" },
      { path: "清单.zip", text: "不是归档内容" },
    ]),
    freshIdentity,
  );

  const unknown = consentPlan({
    name: "白湖科考站",
    preview,
    destination: null,
    running: false,
    note: "",
  });
  expect(unknown.kind).toBe("unknown");
  expect(unknown.sentence).toBe(UNKNOWN_DESTINATION);
  expect(confirmBatch(unknown)).toBe(null);

  const partial = consentPlan({
    name: "白湖科考站",
    preview,
    destination: { host: "白湖工作站", provider: "  ", model: "m" },
    running: false,
    note: "",
  });
  expect(partial.kind).toBe("unknown");
  expect(confirmBatch(partial)).toBe(null);

  const running = consentPlan({
    name: "白湖科考站",
    preview,
    destination: DESTINATION,
    running: true,
    note: "十月记录",
  });
  expect(running.kind).toBe("running");
  expect(running.sentence).toBe(RUNNING_SENTENCE);
  expect(confirmBatch(running)).toBe(null);

  const empty = await previewFolder(
    folderOf([{ path: "照片.jpg", text: "不是文本" }]),
    freshIdentity,
  );
  const nothing = consentPlan({
    name: "白湖科考站",
    preview: empty,
    destination: DESTINATION,
    running: false,
    note: "",
  });
  expect(nothing.kind).toBe("empty");
  expect(nothing.sentence).toBe(EMPTY_SENTENCE);
  expect(confirmBatch(nothing)).toBe(null);
  expect(consentPlan({
    name: "白湖科考站",
    preview: empty,
    destination: null,
    running: false,
    note: "",
  }).kind).toBe("unknown");
});

test("close discards late reads and notes; changed destinations require a fresh selection", async () => {
  const preview = await previewFolder(
    folderOf([{ path: "a.md", text: "一份观察" }, { path: "照片.jpg", text: "不是文本" }]),
    freshIdentity,
  );
  const sent: ConsentBatch[] = [];
  const props = {
    open: true,
    mindName: "白湖科考站",
    destination: { ...DESTINATION },
    running: false,
    identify: freshIdentity,
    onClose() { props.open = false; },
    onConfirm(batch: ConsentBatch) { sent.push(batch); },
  };
  const sheet = importSession(props);
  const pending = sheet.pick(async () => preview);
  sheet.close();
  expect(props.open).toBe(false);
  props.open = true;
  await pending;
  expect(sheet.preview()).toBe(null);

  await sheet.pick(async () => preview);
  sheet.selection.set({ open: [], note: "十月" });
  sheet.excludedOpen.set(true);
  sheet.close();
  sheet.confirm();
  expect(sent).toEqual([]);
  props.open = true;
  await sheet.pick(async () => preview);
  expect(sheet.selection()).toEqual({ open: ["a.md"], note: "" });
  expect(sheet.excludedOpen()).toBe(false);

  props.destination.model = OTHER.model;
  sheet.confirm();
  expect(sent).toEqual([]);
  sheet.reset();
  props.destination = OTHER;
  await sheet.pick(async () => preview);
  expect(sheet.plan().sentence).toContain("另一台工作站 上的 another / another-model");
  props.running = true;
  sheet.confirm();
  expect(sent).toEqual([]);
  props.running = false;
  sheet.selection.set({ open: ["a.md"], note: " 十一月 " });
  sheet.confirm();
  sheet.confirm();
  expect(sent).toEqual([{ destination: OTHER, documents: preview.documents, note: "十一月" }]);
});

test("finishing a run refreshes the open preview before offering only the unread documents", async () => {
  for (const mixed of [false, true]) {
    const running = signal(true);
    const sent: ConsentBatch[] = [];
    const reply = Promise.withResolvers<readonly Identity[]>();
    const sheet = importSession({
      open: true,
      mindName: "白湖科考站",
      destination: DESTINATION,
      get running() { return running(); },
      identify: ({ documents }) => {
        expect(documents).toEqual(preview.documents.map(({ path, text }) => ({ path, bytes: text })));
        return reply.promise;
      },
      onClose() { throw new Error("refresh must not close the preview"); },
      onConfirm(batch) { sent.push(batch); },
    });
    const files = [{ path: "A.md", text: "# 十月\r\n记录" }];
    if (mixed) files.push({ path: "B.md", text: "十一月" });
    const preview = await previewFolder(folderOf(files), async (batch) =>
      (await freshIdentity(batch)).map((identity, i) => ({ ...identity, present: i === 0 })));
    await sheet.pick(async () => preview);
    expect(sheet.plan().kind).toBe("running");
    sheet.selection.set({ open: ["A.md"], note: " 秋季 " });
    running.set(false);
    sheet.confirm();
    expect(sent).toEqual([]);
    expect(sheet.plan().kind).toBe("refreshing");
    reply.resolve(preview.documents.map(({ digest, present }) => ({ digest, present, analyzed: present })));
    await reply.promise;
    expect(sheet.selection().note).toBe(" 秋季 ");
    expect(sheet.preview()?.documents[0].text).toBe("# 十月\r\n记录");
    expect(sheet.preview()?.documents[0].eligible).toBe(false);
    expect(sheet.plan().kind).toBe(mixed ? "ready" : "analyzed");
    if (mixed) expect(sheet.plan().sentence).toContain("这 1 份文档");
    sheet.confirm();
    expect(sent).toEqual(mixed ? [{ destination: DESTINATION, documents: [preview.documents[1]], note: "秋季" }] : []);
  }
});

test("late identity reads cannot revive a closed or reselected batch or cross Minds", async () => {
  const first = await previewFolder(folderOf([{ path: "A.md", text: "十月" }]), freshIdentity);
  const second = await previewFolder(folderOf([{ path: "B.md", text: "十一月" }]), freshIdentity);
  for (const action of ["close", "reselect", "switch", "mismatch", "failure"]) {
    const running = signal(true);
    const name = signal("白湖科考站");
    const reply = Promise.withResolvers<readonly Identity[]>();
    const sent: ConsentBatch[] = [];
    const props = {
      open: true,
      get mindName() { return name(); },
      get running() { return running(); },
      destination: DESTINATION,
      identify: () => reply.promise,
      onClose() { props.open = false; },
      onConfirm(batch: ConsentBatch) { sent.push(batch); },
    };
    const sheet = importSession(props);
    await sheet.pick(async () => first);
    running.set(false);
    expect(sheet.plan().kind).toBe("refreshing");
    if (action === "close") sheet.close();
    if (action === "switch") name.set("观测小组");
    if (action === "reselect") {
      sheet.reset();
      await sheet.pick(async () => second);
    }
    if (action === "failure") reply.reject(new Error("identity read failed"));
    else reply.resolve([{ digest: action === "mismatch" ? "other" : first.documents[0].digest, present: true, analyzed: true }]);
    await reply.promise.catch(() => null);
    if (action === "failure" || action === "mismatch") expect(sheet.plan().kind).toBe("stale");
    if (action === "close" || action === "switch") expect(sheet.preview()).toBe(null);
    sheet.confirm();
    expect(sent).toEqual(action === "reselect" ? [{ destination: DESTINATION, documents: second.documents, note: null }] : []);
  }
});

test("a reopened or reselected batch opens the first document only, with its full text", async () => {
  const preview = await previewFolder(
    folderOf([
      { path: "a.md", text: "# 第一份\n\n全文在这里。" },
      { path: "b.md", text: "# 第二份\n\n另一篇全文。" },
      { path: "c.md", text: "# 第三份\n\n第三篇全文。" },
    ]),
    freshIdentity,
  );
  expect(preview.documents.map((document) => document.text)).toEqual([
    "# 第一份\n\n全文在这里。",
    "# 第二份\n\n另一篇全文。",
    "# 第三份\n\n第三篇全文。",
  ]);

  const initial = initialSelection(preview);
  expect(initial.open).toEqual(["a.md"]);
  expect(initial.note).toBe("");

  const second = toggleDocument(initial, "b.md");
  expect(second.open).toEqual(["a.md", "b.md"]);
  const firstClosed = toggleDocument(second, "a.md");
  expect(firstClosed.open).toEqual(["b.md"]);
  const reopened = toggleDocument(firstClosed, "a.md");
  expect(reopened.open).toEqual(["b.md", "a.md"]);
  expect(reopened.open.length).toBe(2);

  // Reselecting the same source and opening another one both start from the first row.
  const again = initialSelection(preview);
  expect(again.open).toEqual(["a.md"]);
  expect(again.note).toBe("");
  const other = await previewFolder(
    folderOf([
      { path: "x.md", text: "第一份" },
      { path: "y.md", text: "第二份" },
    ]),
    freshIdentity,
  );
  const reselected = initialSelection(other);
  expect(reselected.open).toEqual(["x.md"]);
  expect(reselected.note).toBe("");

  // A note is trimmed for the module, and its bound is the sheet's, not the state's.
  expect(noteOf("   ")).toBe(null);
  expect(noteOf("  十一月补充  ")).toBe("十一月补充");
});

test("a truncated listing warns that the document count is incomplete", async () => {
  const preview = await previewFolder(
    folderOf([{ path: "a.md", text: "一份观察" }], true),
    freshIdentity,
  );
  expect(previewSentence(preview)).toBe("解析为 1 份 Markdown 文档 · 0 项未纳入 · 仅列出部分条目");
});
