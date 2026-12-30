import { expect, open, test } from "nsh/test";
import type { App } from "nsh/test";
import { createViewer } from "../MindWindow";
import {
  ALIASES_TOO_MANY, TAGS_TOO_MANY, TERM_TOO_LONG,
  createSession, openClient, readMinds, stateSentence, statusLine,
} from "./minds";

const ROOT = `.nsh/mind-viewer-test-${Date.now()}-${crypto.randomUUID()}`;
/** A collective: no field or sentence of this surface may assume a person. */
const COLLECTIVE = "白湖科考站";
/** A name longer than the 224px rail, to prove it stays on one line. */
const LONG_NAME = "白湖科考站北坡越冬观测与鼠类植物联合记录小组第二次补充名册";
/** A second Mind, created while the unfinished one is the selected one. */
const SECOND_NAME = "北坡观测组";
const UNFINISHED_NOTICE = "定义还没有保存，暂时不能导入资料。";
const BLANK_NOTICE = "这个 Mind 还是空的。导入一个文件夹或 ZIP，解析检查后再开始分析。";
const SEVENTEEN_TAGS = Array.from({ length: 17 }, (_, index) => `标签${index + 1}`).join("，");
const LONG_ALIAS = "白".repeat(201);

test("create, refuse an invalid definition, finish an unfinished creation and reopen the same Minds", async () => {
  const apps: App[] = [];
  const closeApp = (target: App) => {
    target.dispose();
    const index = apps.indexOf(target);
    if (index >= 0) apps.splice(index, 1);
  };
  const launch = async () => {
    const app = await open("./test-app.tsx", {
      platform: "macos",
      storage: { authorityRoot: ROOT },
    });
    apps.push(app);
    return app;
  };
  try {
    const missing = await open("./test-app.tsx", { platform: "macos" });
    apps.push(missing);
    await missing.waitFor("id:missing-test-root");
    expect(missing.shows("id:window")).toBe(false);

    const override = await open("./test-app.tsx", {
      platform: "macos", storage: { authorityRoot: `${ROOT}/../../mindcore` },
    });
    apps.push(override);
    await override.waitFor("id:missing-test-root");
    expect(override.shows("id:window")).toBe(false);

    const shipping = await open("../../App.tsx", { platform: "macos", storage: { authorityRoot: ROOT } });
    apps.push(shipping);
    // nsh 0.12 gives a headless app its own temporary data directory, so the shipping
    // app opens that host store instead of failing for want of an authority root.
    await shipping.waitFor("id:create-submit", { timeout: 180_000 });
    expect(shipping.shows("id:create-submit")).toBe(true);
    expect(shipping.texts()).toContain("新建 Mind");

    // ---- No Mind: the empty rail and the four fields, with no example and no person-only copy.
    const first = await launch();
    await first.waitFor("id:create-submit", { timeout: 180_000 });
    expect(first.texts()).toContain("Mind Viewer");
    expect(first.shows("label:名称")).toBe(true);
    expect(first.shows("label:标签")).toBe(true);
    expect(first.shows("label:简介")).toBe(true);
    expect(first.shows("label:别名 / 关键词")).toBe(true);
    expect(first.count("id:rail-mind-0")).toBe(0);

    // ---- An empty 名称 creates nothing and shows 请先填写名称。
    await first.press("id:create-submit");
    await first.waitFor("id:name-error");
    expect(first.texts()).toContain("请先填写名称。");
    expect(first.accessibility("id:name")?.description).toBe("请先填写名称。");
    expect(first.count("text:还没有材料")).toBe(0);

    // ---- A collective Mind is created through the real module, and its definition opens.
    await first.type("label:名称", COLLECTIVE);
    await first.type("label:标签", "科考站，集体");
    await first.type("label:简介", "白湖上的一个科考站，由多人共同记录。");
    await first.type("label:别名 / 关键词", "白湖站；北坡站");
    expect(first.value("label:名称")).toBe(COLLECTIVE);
    await first.press("id:create-submit");
    await first.waitFor("id:definition-panel", { timeout: 180_000 });
    await first.waitFor("id:family-empty");
    let texts = first.texts();
    expect(texts).toContain("还没有材料");
    expect(texts).toContain(BLANK_NOTICE);
    expect(texts).toContain("科考站 · 集体");
    expect(texts).toContain("白湖站 · 北坡站");
    expect(texts).toContain("只取白湖科考站经历、读到和被告知的内容；没有向白湖科考站披露的私下内容不算进来。");
    expect(texts.some((text) => text.includes("姓名") || text.includes("这个人") || text.includes("亲历"))).toBe(false);

    // The primary action has focus after creation. Closing returns to the original window.
    await first.keyboard.press("enter");
    await first.waitFor("id:pick-folder");
    await first.keyboard.press("escape");
    await first.waitFor("id:pick-folder", { state: "gone" });
    // Focus returns to 导入 when the sheet closes; Shift+Tab reaches 连接 AI 助手 then 定义.
    await first.keyboard.press("shift+tab");
    await first.keyboard.press("shift+tab");
    await first.keyboard.press("enter");
    await first.waitFor("id:definition-panel", { state: "gone" });
    expect(first.accessibility("id:definition-toggle")?.expanded).toBe(false);
    await first.keyboard.press("enter");
    await first.waitFor("id:definition-panel");
    closeApp(first);

    // ---- A fresh engine reads the definition back from MindCore, with the panel closed.
    const reopened = await launch();
    await reopened.waitFor(`text:${COLLECTIVE}`, { timeout: 180_000 });
    await reopened.waitFor("id:family-empty");
    expect(reopened.shows("id:definition-panel")).toBe(false);
    await reopened.press("id:definition-toggle");
    await reopened.waitFor("id:definition-panel");
    texts = reopened.texts();
    expect(texts).toContain("科考站 · 集体");
    expect(texts).toContain("白湖站 · 北坡站");
    expect(texts).toContain("白湖上的一个科考站，由多人共同记录。");
    expect(reopened.count("id:rail-mind-0")).toBe(1);
    closeApp(reopened);

    // ---- The authority holds the definition itself, not only what the window shows.
    const reader = await openClient(ROOT);
    const settled = await reader.listMinds();
    const collective = settled.find((mind) => mind.displayName === COLLECTIVE);
    if (!collective) throw new Error("Missing collective");
    const collectiveHandle = await reader.openMind(collective.id);
    const collectiveProfile = await collectiveHandle.profile();
    collectiveHandle.close();
    expect(collectiveProfile?.name).toBe(COLLECTIVE);
    expect(collectiveProfile?.tags).toEqual(["科考站", "集体"]);
    expect(collectiveProfile?.description).toBe("白湖上的一个科考站，由多人共同记录。");
    expect(collectiveProfile?.aliases).toEqual(["白湖站", "北坡站"]);
    await reader.close();

    // ---- A Mind committed without its definition reads 创建未完成.
    const preparing = await openClient(ROOT);
    const unfinished = await preparing.createMind({ displayName: LONG_NAME });
    await preparing.close();
    const staging = await launch();
    await staging.waitFor(`text:${LONG_NAME}`, { timeout: 180_000 });

    // The long name stays on one line in the 224px rail (a line is 19px), not wrapped.
    const railName = staging.layout(`text:${LONG_NAME}`);
    expect(railName).not.toBe(null);
    expect(railName?.height ?? 0).toBeLessThan(24);

    await staging.press(`text:${LONG_NAME}`);
    await staging.waitFor("text:创建未完成");
    texts = staging.texts();
    expect(texts).toContain(UNFINISHED_NOTICE);
    expect(texts).toContain("完成创建");
    expect(staging.count("text:创建未完成")).toBe(1);

    // ---- 新建 Mind on the unfinished Mind is a different Mind, and it never writes onto that one.
    await staging.press("id:new-mind");
    await staging.waitFor("id:create-submit");
    expect(staging.texts()).toContain("新建 Mind");
    await staging.type("label:名称", SECOND_NAME);
    await staging.type("label:标签", SEVENTEEN_TAGS);
    await staging.press("id:create-submit");
    await staging.waitFor("id:form-failure");
    expect(staging.texts()).toContain(TAGS_TOO_MANY);
    expect(staging.count("text:创建未完成")).toBe(1);
    expect(staging.count("text:还没有材料")).toBe(1);
    const afterCount = await openClient(ROOT);
    const twoMinds = await afterCount.listMinds();
    expect(twoMinds.length).toBe(2);
    const stillUnfinished = twoMinds.find((mind) => mind.id === unfinished.id);
    expect(stillUnfinished?.displayName).toBe(LONG_NAME);
    const unchangedHandle = await afterCount.openMind(unfinished.id);
    expect(await unchangedHandle.profile()).toBe(null);
    unchangedHandle.close();
    await afterCount.close();

    // ---- A term longer than its bound is refused the same way, before any Mind exists.
    await staging.clear("label:标签");
    await staging.type("label:标签", "联合记录");
    await staging.type("label:别名 / 关键词", Array.from({ length: 33 }, (_, i) => `A${i}`).join(","));
    await staging.press("id:create-submit");
    await staging.waitFor("text:" + ALIASES_TOO_MANY);
    await staging.clear("label:别名 / 关键词");
    await staging.type("label:别名 / 关键词", LONG_ALIAS);
    await staging.press("id:create-submit");
    await staging.waitFor("text:" + TERM_TOO_LONG);
    let count = await openClient(ROOT);
    expect((await count.listMinds()).length).toBe(2);
    await count.close();

    // ---- The name field takes Return: the corrected draft creates the second Mind.
    await staging.clear("label:别名 / 关键词");
    await staging.type("label:别名 / 关键词", "北坡");
    await staging.submit("label:名称");
    await staging.waitFor("id:definition-panel", { timeout: 180_000 });
    await staging.waitFor("id:family-empty");
    expect(staging.count("text:还没有材料")).toBe(2);
    count = await openClient(ROOT);
    const threeMinds = await count.listMinds();
    expect(threeMinds.length).toBe(3);
    const stillUnfinishedAfterCreate = threeMinds.find((mind) => mind.id === unfinished.id);
    const secondMind = threeMinds.find((mind) => mind.displayName === SECOND_NAME);
    if (!secondMind) throw new Error("Missing second Mind");
    expect(secondMind.id).not.toBe(unfinished.id);
    const secondHandle = await count.openMind(secondMind.id);
    expect((await secondHandle.profile())?.name).toBe(SECOND_NAME);
    secondHandle.close();
    const untouchedHandle = await count.openMind(unfinished.id);
    expect(await untouchedHandle.profile()).toBe(null);
    untouchedHandle.close();
    expect(stillUnfinishedAfterCreate?.displayName).toBe(LONG_NAME);
    await count.close();

    // ---- 取消 on the finish form drops what was typed and asks for the definition again.
    await staging.press(`text:${LONG_NAME}`);
    await staging.waitFor("text:创建未完成");
    await staging.type("label:名称", "临时草稿");
    await staging.press("id:cancel-create");
    await staging.waitFor("id:create-submit");
    expect(staging.value("label:名称")).toBe("");
    expect(staging.count("text:创建未完成")).toBe(1);

    // ---- 完成创建 binds the form to that same Mind and saves its definition.
    await staging.type("label:名称", LONG_NAME);
    await staging.type("label:标签", "科考站，联合记录");
    await staging.type("label:简介", "北坡的第二份名册。");
    await staging.press("id:new-mind");
    await staging.type("label:名称", "不保留此草稿");
    await staging.press("id:cancel-create");
    expect(staging.value("label:名称")).toBe(LONG_NAME);
    expect(staging.value("label:标签")).toBe("科考站，联合记录");
    expect(staging.value("label:简介")).toBe("北坡的第二份名册。");
    await staging.press("id:create-submit");
    await staging.waitFor("id:definition-panel", { timeout: 180_000 });
    await staging.waitFor("id:family-empty");
    texts = staging.texts();
    expect(texts).toContain("还没有材料");
    expect(texts).toContain("科考站 · 联合记录");
    closeApp(staging);

    // ---- The same Mind, not a second one: three Minds, the same id, its definition stored.
    const store = await openClient(ROOT);
    const minds = await store.listMinds();
    expect(minds.length).toBe(3);
    expect(minds.some((mind) => mind.id === unfinished.id)).toBe(true);
    const handle = await store.openMind(unfinished.id);
    const saved = await handle.profile();
    handle.close();
    await store.close();
    expect(saved?.name).toBe(LONG_NAME);
    expect(saved?.description).toBe("北坡的第二份名册。");
    expect(saved?.tags).toEqual(["科考站", "联合记录"]);

    // ---- Every Mind reads 还没有材料 in the rail after another fresh engine; none is unfinished.
    const last = await launch();
    await last.waitFor("text:还没有材料", { timeout: 180_000 });
    expect(last.count("text:还没有材料")).toBe(3);
    expect(last.count("text:创建未完成")).toBe(0);

    // ---- 取消 on the create form drops the new draft and returns to the open Mind.
    await last.press("id:new-mind");
    await last.waitFor("id:create-submit");
    expect(last.shows("id:definition-toggle")).toBe(false);
    expect(last.shows("id:mind-name")).toBe(false);
    expect(last.shows("id:state-sentence")).toBe(false);
    await last.type("label:名称", "不会创建的 Mind");
    await last.press("id:cancel-create");
    await last.waitFor("id:definition-toggle");
    await last.waitFor("id:family-empty");
    expect(last.count("id:create-submit")).toBe(0);
    closeApp(last);

    // Commit a real import, then leave its first role request unanswered.
    const session = createSession(ROOT);
    const imported = await session(async (client) => {
      const handle = await client.openMind(secondMind.id);
      try {
        return await handle.importDocuments({
          batchId: "station-log",
          documents: [{ bytes: "北坡观测组记录初雪。", path: "snow.txt" }],
        });
      } finally {
        handle.close();
      }
    });
    const readable = await launch();
    await readable.waitFor("text:1 份文档");
    await readable.press(`text:${SECOND_NAME}`);
    await readable.waitFor("text:已导入 1 份文档。");
    await readable.waitFor("id:family-list");
    expect(readable.shows("id:family-empty")).toBe(false);
    expect(readable.texts()).not.toContain(BLANK_NOTICE);
    closeApp(readable);

    await session(async (client) => {
      const handle = await client.openMind(secondMind.id);
      try {
        const step = await handle.startIngest({ runId: "snow-run", import: imported });
        expect(step.kind).toBe("needs");
        const minds = await session(readMinds);
        expect(minds.find((mind) => mind.id === secondMind.id)?.production.kind).toBe("interrupted");

        await handle.issueGrant({
          principalId: "capture_only", capabilities: ["capture"], idempotencyKey: "station-capture",
        });
        const restricted = await client.openMindAs(secondMind.id, "capture_only");
        try {
          const info = restricted.info();
          const entry = {
            id: info.id, name: SECOND_NAME, definition: await restricted.profile(), production: info.production,
          };
          expect(statusLine(entry)).toBe("状态暂不可用");
          expect(stateSentence(entry)).toBe("暂时无法读取这个 Mind 的资料状态。");
        } finally {
          restricted.close();
        }
      } finally {
        handle.close();
      }
    });
    const interrupted = await launch();
    await interrupted.waitFor("text:分析中断");
    await interrupted.press(`text:${SECOND_NAME}`);
    await interrupted.waitFor("text:分析在 0/1 份文档后中断（应用被关闭）");
    expect(interrupted.shows("id:run-continue")).toBe(true);
    expect(interrupted.texts()).not.toContain(BLANK_NOTICE);
  } finally {
    for (const app of apps) {
      app.dispose();
    }
  }
}, 90_000);

test("a pending save owns its draft and a failed readback retries only the read", async () => {
  const session = createSession(`${ROOT}/pending`);
  const original = await session((client) => client.createMind({ displayName: "原草稿" }));
  const release = Promise.withResolvers<void>();
  const writing = Promise.withResolvers<void>();
  let hold = false;
  const viewer = createViewer((work) => session(async (client) => {
    if (!hold) return work(client);
    hold = false;
    writing.resolve();
    await release.promise;
    await work(client);
    // A real refusal after the commit must not allow a second create on retry.
    await client.getMind("not-present");
    throw new Error("Unexpectedly found the missing Mind");
  }));
  await viewer.load();
  viewer.editDraft("name", "原草稿");
  viewer.newMind();
  viewer.editDraft("name", "新建的组");
  hold = true;
  const pending = viewer.submit();
  await writing.promise;
  viewer.selectMind(original.id);
  viewer.cancelForm();
  viewer.editDraft("name", "别的名字");
  viewer.newMind();
  await viewer.submit();
  const draft = viewer.view().draft.name;
  release.resolve();
  await pending;
  expect(draft).toBe("新建的组");
  expect(viewer.view().phase).toBe("failed");
  await viewer.submit();
  await viewer.load();
  expect(viewer.current()?.definition?.name).toBe("新建的组");
  expect(viewer.view().minds.length).toBe(2);
  viewer.selectMind(original.id);
  expect(viewer.view().draft.name).toBe("原草稿");
  expect(viewer.finishing()?.id).toBe(original.id);
}, 30_000);

test("a promoted memory survives release of the viewer's journal-backed owner", async () => {
  const session = createSession(`${ROOT}/memory`);
  const text = "The lake froze.";
  const record = await session(async (client) => {
    const mind = await client.createMind({ displayName: "湖区" });
    const handle = await client.openMind(mind.id);
    try {
      await handle.ensureSubject({ subjectId: "station" });
      const captured = await handle.capture({
        idempotencyKey: "lake-note", subject: "station", text,
        extensions: { mindcore: { source_id: "docs/lake", quote_span: { start: 0, end: text.length } } },
      });
      const reviewed = await handle.review({
        idempotencyKey: "lake-review", candidateId: captured.candidateIds[0], decision: { action: "promote" },
      });
      expect(reviewed.outcome).toBe("promoted");
      return { mindId: mind.id, id: reviewed.recordIds[0] };
    } finally {
      handle.close();
    }
  });
  await session(async (client) => {
    const handle = await client.openMind(record.mindId);
    try {
      const page = await handle.recall({ subject: "station", selection: { mode: "subject_all" }, maxItems: 10 });
      expect(page.records.map((item) => item.recordId)).toEqual([record.id]);
    } finally {
      handle.close();
    }
  });
}, 30_000);
