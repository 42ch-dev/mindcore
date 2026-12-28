// The import tail against real previews: equal content counts once, a batch sends only the
// documents this Mind has not settled, and only a resolved destination outside a running
// analysis offers a confirm. The selector hides itself for one ready target and defaults to
// the highest-trust ready choice. Nothing here picks a folder, writes, sends or starts a run.
import { signal } from "nsh";
import { expect, test } from "nsh/test";
import type { FolderListing } from "folder-source";

import { previewFolder, type FolderIntake, type Identify, type Identity } from "../intake/preview";
import type { StructuredModel } from "../analysis/tiers";
import { consentSentence } from "../analysis/consent";
import {
  ANALYZED_SENTENCE,
  DEFAULT_REFUSAL,
  DISCOVERING_SENTENCE,
  EMPTY_SENTENCE,
  FAILURE_SENTENCES,
  RUNNING_SENTENCE,
  UNKNOWN_DESTINATION,
  choiceKey,
  confirmBatch,
  consentPlan,
  failureSentence,
  filterModelsByProvider,
  filterModelsByQuery,
  groupModelsByProvider,
  importSession,
  initialSelection,
  modelProviderCounts,
  modelProviderName,
  normalizeChoice,
  noteOf,
  offerSignature,
  previewSentence,
  selectorOf,
  toggleDocument,
  type ConsentBatch,
  type ConsentChoice,
  type ConsentOffer,
} from "./consent";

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

function pure(
  entry = "omp",
  host = "白湖工作站",
  provider = "loopback",
  modelId = "synthetic-model",
): ConsentChoice {
  return {
    entry,
    tier: "pure_reasoning",
    target: {
      tier: "pure_reasoning",
      harness: entry,
      host,
      provider,
      id: modelId,
      api: "openai-completions",
    },
  };
}

function structured(entry: string, model: StructuredModel | null = null): ConsentChoice {
  return {
    entry,
    tier: "structured_shot",
    target: { tier: "structured_shot", harness: entry, model, permissionMode: "denyAll" },
  };
}

const DESTINATION = pure("omp", "白湖工作站", "loopback", "synthetic-model");
const OTHER = pure("omp", "另一台工作站", "another", "another-model");
const OTHER_ENTRY = pure("codex", "第三台工作站", "loopback", "synthetic-model");
const OFFER: ConsentOffer = { choices: [DESTINATION] };
const OTHER_OFFER: ConsentOffer = { choices: [OTHER] };

test("selector hides for one ready target and shows for more than one runtime or model", () => {
  const single = selectorOf([DESTINATION]);
  expect(single.visible).toBe(false);
  expect(single.harnesses).toHaveLength(1);
  expect(single.models).toHaveLength(1);
  expect(single.models.map((model) => model.label)).toEqual(["loopback / synthetic-model"]);
  expect(single.models.some((model) => model.label === "默认模型")).toBe(false);
  expect(single.selectedHarness).toBe("omp");
  expect(single.selectedKey).toBe(choiceKey(DESTINATION));
  expect(single.choice?.tier).toBe("pure_reasoning");

  const defaultClaude = structured("claude", null);
  const sonnet = structured("claude", { provider: "anthropic", modelId: "sonnet" });
  const opus = structured("claude", { provider: "anthropic", modelId: "opus" });
  const models = selectorOf([sonnet, defaultClaude, opus]);
  expect(models.visible).toBe(true);
  expect(models.harnesses).toHaveLength(1);
  expect(models.models.map((model) => model.label)).toEqual([
    "anthropic / sonnet",
    "默认模型",
    "anthropic / opus",
  ]);
  // A single model is auto-selected; with several, the harness default is the honest default.
  expect(models.selectedKey).toBe(choiceKey(defaultClaude));
  expect(models.selectedModel).toBe(models.selectedKey);
  const pickedOpus = selectorOf([sonnet, defaultClaude, opus], choiceKey(opus));
  expect(pickedOpus.selectedKey).toBe(choiceKey(opus));
  expect(pickedOpus.selectedModel).toBe(choiceKey(opus));

  // Tier 1 is the highest-trust ready option even when Tier 2 is listed first.
  const tier2 = structured("claude", null);
  const tier1 = pure("omp");
  const mixed = selectorOf([tier2, tier1]);
  expect(mixed.visible).toBe(true);
  expect(mixed.harnesses.map((harness) => harness.entry)).toEqual(["claude", "omp"]);
  expect(mixed.selectedHarness).toBe("omp");
  expect(mixed.selectedKey).toBe(choiceKey(tier1));
  // Picking a harness selects its default model, not the previous harness's key.
  expect(mixed.harnesses.find((harness) => harness.entry === "claude")?.defaultKey)
    .toBe(choiceKey(tier2));
});

test("selector keeps Tier 1 exact models for a harness that also exposes a Tier 2 default", () => {
  const luna = pure("omp", "第一台", "openai", "gpt-6-luna");
  const defaultShot = structured("omp", null);
  for (const choices of [[luna, defaultShot], [defaultShot, luna]]) {
    const selector = selectorOf(choices);
    expect(selector.harnesses.map((harness) => harness.entry)).toEqual(["omp"]);
    expect(selector.selectedHarness).toBe("omp");
    expect(selector.models.map((model) => model.label)).toEqual(["openai / gpt-6-luna"]);
    expect(selector.models.some((model) => model.label === "默认模型")).toBe(false);
    expect(selector.selectedKey).toBe(choiceKey(luna));
    expect(selector.choice?.tier).toBe("pure_reasoning");
  }
  // Another harness keeps its own Tier 2 default without colliding with omp's exact models.
  const mixed = selectorOf([
    structured("codex", null),
    luna,
    defaultShot,
  ]);
  expect(mixed.harnesses.map((harness) => harness.entry)).toEqual(["codex", "omp"]);
  expect(mixed.selectedHarness).toBe("omp");
  expect(mixed.models.map((model) => model.label)).toEqual(["openai / gpt-6-luna"]);
  expect(mixed.harnesses.find((harness) => harness.entry === "codex")?.defaultKey)
    .toBe(choiceKey(structured("codex", null)));
});

test("selector rejects incomplete or fabricated targets and keeps current choice when preferred is gone", () => {
  expect(normalizeChoice({ entry: "omp", tier: "pure_reasoning", target: {
    tier: "pure_reasoning", host: "h", provider: "p", id: "m",
  } })).toBe(null);
  expect(normalizeChoice({ entry: "claude", tier: "structured_shot", target: {
    tier: "structured_shot", harness: "claude", model: null, permissionMode: "denyAll", host: "leak",
  } })).toBe(null);
  expect(normalizeChoice({ ...DESTINATION, entry: "other" })).toBe(null);
  expect(normalizeChoice({ entry: "claude", tier: "structured_shot", target: {
    tier: "structured_shot", harness: "claude", model: { provider: null, modelId: "m" }, permissionMode: "denyDeny",
  } })).toBe(null);

  const claude = structured("claude", null);
  const kept = selectorOf([claude, DESTINATION], choiceKey(claude));
  expect(kept.selectedKey).toBe(choiceKey(claude));
  const fallen = selectorOf([claude, DESTINATION], choiceKey(structured("missing", null)));
  expect(fallen.selectedKey).toBe(choiceKey(DESTINATION));
  expect(choiceKey({ entry: "", tier: "structured_shot", target: claude.target })).toBe("");
});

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
    offer: OFFER,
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
  expect(plan.sentence).toContain("白湖工作站 上的 loopback / synthetic-model / openai-completions");
  expect(plan.sentence).toContain("纯推理，8 步密封，omp");
  expect(plan.sentence).not.toContain("默认模型");
  expect(plan.sentence).not.toContain("十月记录");
  expect(plan.batch.documents.map((document) => document.path)).toEqual(["a.md", "c.md"]);
  expect(plan.batch.note).toBe("十月记录");
  expect(plan.batch.choice).toEqual(DESTINATION);
  expect(plan.selector.visible).toBe(false);
  expect(confirmBatch(plan)?.documents.length).toBe(2);
  // Nothing was removed from the preview by asking for a batch.
  expect(preview.documents.length).toBe(2);
  expect(preview.documents.every((document) => document.eligible)).toBe(true);
});

test("Tier 2 consent names the harness, chosen/default model and zero-tool mode without fabricating a host", async () => {
  const preview = await previewFolder(folderOf([{ path: "a.md", text: "一份观察" }]), freshIdentity);
  const defaultClaude = structured("claude", null);
  const sonnet = structured("claude", { provider: "anthropic", modelId: "sonnet" });
  const offer: ConsentOffer = { choices: [defaultClaude, sonnet] };

  const fallback = consentPlan({ name: "白湖科考站", preview, offer, running: false, note: "" });
  expect(fallback.kind).toBe("ready");
  if (fallback.kind !== "ready") throw new Error("Tier 2 was not ready");
  expect(fallback.selector.visible).toBe(true);
  expect(fallback.sentence).toContain("将通过 claude 以零工具权限模式（denyAll）和模型 claude 的默认模型 读取");
  expect(fallback.sentence).toContain("由 claude 自身配置管理的上游端点");
  expect(fallback.sentence).not.toContain("白湖工作站");

  const chosen = consentPlan({
    name: "白湖科考站", preview, offer, running: false, note: "", choiceKey: choiceKey(sonnet),
  });
  expect(chosen.kind).toBe("ready");
  if (chosen.kind !== "ready") throw new Error("Tier 2 model choice was not ready");
  expect(chosen.batch.choice).toEqual(sonnet);
  expect(chosen.sentence).toContain("模型 anthropic / sonnet");
  expect(chosen.sentence).toContain("零工具权限模式（denyAll）");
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
    offer: OFFER,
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
    offer: OFFER,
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
    offer: null,
    running: false,
    note: "",
  });
  expect(unknown.kind).toBe("unknown");
  expect(unknown.sentence).toBe(UNKNOWN_DESTINATION);
  expect(UNKNOWN_DESTINATION).toContain("本机 harness");
  expect(UNKNOWN_DESTINATION).not.toContain("omp");
  expect(confirmBatch(unknown)).toBe(null);

  const running = consentPlan({
    name: "白湖科考站",
    preview,
    offer: OFFER,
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
    offer: OFFER,
    running: false,
    note: "",
  });
  expect(nothing.kind).toBe("empty");
  expect(nothing.sentence).toBe(EMPTY_SENTENCE);
  expect(confirmBatch(nothing)).toBe(null);
  expect(consentPlan({
    name: "白湖科考站",
    preview: empty,
    offer: null,
    running: false,
    note: "",
  }).kind).toBe("unknown");
});

test("sanitized refusal codes become fixed sentences and never leak host paths or codes", async () => {
  const preview = await previewFolder(folderOf([{ path: "a.md", text: "一份观察" }]), freshIdentity);
  for (const code of ["HOST_AUTH_UNAVAILABLE", "UNTRUSTED_FILE", "DESTINATION_CHANGED", "UPSTREAM_CHANGED"] as const) {
    const plan = consentPlan({
      name: "白湖科考站", preview, offer: { choices: [], failure: code }, running: false, note: "",
    });
    expect(plan).toEqual({ kind: "refused", sentence: FAILURE_SENTENCES[code] });
    expect(plan.sentence).not.toContain("/Users/");
    expect(plan.sentence).not.toContain("token=");
    expect(plan.sentence).not.toContain(code);
    expect(confirmBatch(plan)).toBe(null);
  }
  expect(failureSentence("/private/host token=secret")).toBe(DEFAULT_REFUSAL);
  for (const reason of [
    "probe_batches_failed",
    "probe_timeout",
    "probe_exited",
    "probe_output_limit",
    "probe_spawn_failed",
    "probe_failed",
  ] as const) {
    const sentence = failureSentence("PROBE_FAILED", reason);
    expect(sentence).toContain("没有发出");
    expect(sentence).not.toContain(reason);
    expect(sentence).not.toContain("PROBE_FAILED");
  }
  const untrustedExec = failureSentence("UNTRUSTED_FILE", "untrusted_executable");
  expect(untrustedExec).toContain("信任校验");
  expect(untrustedExec).not.toContain("untrusted_executable");
  expect(failureSentence("PROBE_FAILED", "/private/path" as never)).not.toContain("/private/path");
  const raw = consentPlan({
    name: "白湖科考站", preview,
    offer: { choices: [], failure: "token=secret /private/path" },
    running: false, note: "",
  });
  expect(raw).toEqual({ kind: "refused", sentence: DEFAULT_REFUSAL });
  expect(raw.sentence).not.toContain("token=");
  expect(raw.sentence).not.toContain("/private/path");
  const noChoices = consentPlan({
    name: "白湖科考站", preview, offer: { choices: [] }, running: false, note: "",
  });
  expect(noChoices).toEqual({ kind: "refused", sentence: DEFAULT_REFUSAL });
  expect(offerSignature(null)).toBe("");
  expect(offerSignature({ choices: [DESTINATION] })).not.toBe(offerSignature(OTHER_OFFER));
});

test("close discards late reads and notes; changed destinations or choices require a fresh selection", async () => {
  const preview = await previewFolder(
    folderOf([{ path: "a.md", text: "一份观察" }, { path: "照片.jpg", text: "不是文本" }]),
    freshIdentity,
  );
  const sent: ConsentBatch[] = [];
  const props: {
    open: boolean;
    mindName: string;
    identify: Identify;
    destination: ConsentOffer | null;
    running: boolean;
    onClose(duplicate: boolean): void;
    onConfirm(batch: ConsentBatch): void;
  } = {
    open: true,
    mindName: "白湖科考站",
    destination: { choices: [DESTINATION] },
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
  sheet.selection.set({ open: [], note: "十月", choiceKey: null });
  sheet.excludedOpen.set(true);
  sheet.close();
  sheet.confirm();
  expect(sent).toEqual([]);
  props.open = true;
  await sheet.pick(async () => preview);
  expect(sheet.selection()).toEqual({ open: ["a.md"], note: "", choiceKey: null });
  expect(sheet.excludedOpen()).toBe(false);

  props.destination = OTHER_OFFER;
  sheet.confirm();
  expect(sent).toEqual([]);
  sheet.reset();
  await sheet.pick(async () => preview);
  expect(sheet.plan().sentence).toContain("另一台工作站 上的 another / another-model");
  props.running = true;
  sheet.confirm();
  expect(sent).toEqual([]);
  props.running = false;
  sheet.selection.set({ open: ["a.md"], note: " 十一月 ", choiceKey: null });
  sheet.confirm();
  sheet.confirm();
  expect(sent).toEqual([{ documents: preview.documents, note: "十一月", choice: OTHER }]);
});

test("the sheet shows discovering until the shared check settles and follows the shared choice key", async () => {
  const preview = await previewFolder(folderOf([{ path: "a.md", text: "一份观察" }]), freshIdentity);
  const defaultShot = structured("codex", null);
  const luna = structured("codex", { provider: "openai", modelId: "gpt-6-luna" });
  const offer: ConsentOffer = { choices: [DESTINATION, defaultShot, luna] };
  const sent: ConsentBatch[] = [];
  const discovering = signal(true);
  const shared = signal<string | null>(null);
  const props = {
    open: true,
    mindName: "白湖科考站",
    identify: freshIdentity,
    destination: offer,
    get discovering() { return discovering(); },
    get choiceKey() { return shared(); },
    onChoose(key: string) { shared.set(key); },
    running: false,
    onClose() {},
    onConfirm(batch: ConsentBatch) { sent.push(batch); },
  };
  const sheet = importSession(props);
  await sheet.pick(async () => preview);
  expect(sheet.plan()).toEqual({ kind: "discovering", sentence: DISCOVERING_SENTENCE });
  sheet.confirm();
  expect(sent).toEqual([]);
  discovering.set(false);
  expect(sheet.plan().kind).toBe("ready");
  sheet.choose(choiceKey(luna));
  expect(shared()).toBe(choiceKey(luna));
  const picked = sheet.plan();
  if (picked.kind !== "ready") throw new Error("shared selection was not ready");
  expect(picked.batch.choice).toEqual(luna);
  expect(picked.sentence).toContain("openai / gpt-6-luna");
  sheet.confirm();
  expect(sent).toEqual([{ documents: preview.documents, note: null, choice: luna }]);
});

test("an offer arriving after the pick binds its baseline and a later change sends nothing", async () => {
  const preview = await previewFolder(folderOf([{ path: "a.md", text: "一份观察" }]), freshIdentity);
  const destination = signal<ConsentOffer | null>(null);
  const discovering = signal(true);
  const sent: ConsentBatch[] = [];
  const sheet = importSession({
    open: true,
    mindName: "白湖科考站",
    identify: freshIdentity,
    get destination() { return destination(); },
    get discovering() { return discovering(); },
    running: false,
    onClose() {},
    onConfirm(batch: ConsentBatch) { sent.push(batch); },
  });
  // pickSource clears destination before the local preview resolves.
  await sheet.pick(async () => preview);
  expect(sheet.plan()).toEqual({ kind: "discovering", sentence: DISCOVERING_SENTENCE });
  sheet.confirm();
  expect(sent).toEqual([]);

  destination.set(OFFER);
  discovering.set(false);
  expect(sheet.plan().kind).toBe("ready");

  destination.set(OTHER_OFFER);
  const changed = sheet.plan();
  expect(changed.kind).toBe("changed");
  expect(confirmBatch(changed)).toBe(null);
  sheet.confirm();
  expect(sent).toEqual([]);

  // Re-picking binds a fresh baseline against the current offer.
  sheet.reset();
  await sheet.pick(async () => preview);
  expect(sheet.plan().kind).toBe("ready");
  sheet.confirm();
  expect(sent).toEqual([{ documents: preview.documents, note: null, choice: OTHER }]);
});

test("switching harness or model updates the sentence and confirm sends only the chosen target", async () => {
  const preview = await previewFolder(folderOf([{ path: "a.md", text: "一份观察" }]), freshIdentity);
  const defaultClaude = structured("claude", null);
  const sonnet = structured("claude", { provider: "anthropic", modelId: "sonnet" });
  const offer: ConsentOffer = { choices: [OTHER_ENTRY, defaultClaude, sonnet] };
  const sent: ConsentBatch[] = [];
  const props = {
    open: true,
    mindName: "白湖科考站",
    identify: freshIdentity,
    destination: offer,
    running: false,
    onClose() {},
    onConfirm(batch: ConsentBatch) { sent.push(batch); },
  };
  const sheet = importSession(props);
  await sheet.pick(async () => preview);
  const initial = sheet.plan();
  expect(initial.kind).toBe("ready");
  if (initial.kind !== "ready") throw new Error("the multi-target offer was not ready");
  expect(initial.selector.visible).toBe(true);
  // Tier 1 codex is ready, so it wins over Tier 2 claude despite the offer order.
  expect(initial.batch.choice).toEqual(OTHER_ENTRY);
  expect(initial.sentence).toContain("第三台工作站 上的 loopback / synthetic-model");

  sheet.choose(choiceKey(sonnet));
  const picked = sheet.plan();
  expect(picked.kind).toBe("ready");
  if (picked.kind !== "ready") throw new Error("the chosen model was not ready");
  expect(picked.batch.choice).toEqual(sonnet);
  expect(picked.selector.selectedHarness).toBe("claude");
  expect(picked.selector.models).toHaveLength(2);
  expect(picked.sentence).toContain("模型 anthropic / sonnet");

  sheet.choose("not-a-target");
  const unchanged = sheet.plan();
  expect(unchanged.kind).toBe("ready");
  if (unchanged.kind === "ready") expect(unchanged.batch.choice).toEqual(sonnet);
  sheet.choose(choiceKey(defaultClaude));
  sheet.confirm();
  expect(sent).toEqual([{ documents: preview.documents, note: null, choice: defaultClaude }]);
});

test("finishing a run refreshes the open preview before offering only the unread documents", async () => {
  for (const mixed of [false, true]) {
    const running = signal(true);
    const sent: ConsentBatch[] = [];
    const reply = Promise.withResolvers<readonly Identity[]>();
    const sheet = importSession({
      open: true,
      mindName: "白湖科考站",
      destination: OFFER,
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
    sheet.selection.set({ open: ["A.md"], note: " 秋季 ", choiceKey: null });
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
    expect(sent).toEqual(mixed ? [{ documents: [preview.documents[1]], note: "秋季", choice: DESTINATION }] : []);
  }
});

test("a run starting and finishing after an idle preview refreshes stale eligibility", async () => {
  const running = signal(false);
  const reply = Promise.withResolvers<readonly Identity[]>();
  let identifyCalls = 0;
  const sheet = importSession({
    open: true,
    mindName: "白湖科考站",
    destination: OFFER,
    get running() { return running(); },
    identify: ({ documents }) => {
      identifyCalls += 1;
      expect(documents).toEqual(preview.documents.map(({ path, text }) => ({ path, bytes: text })));
      return reply.promise;
    },
    onClose() { throw new Error("refresh must not close the preview"); },
    onConfirm() { throw new Error("an analyzed batch must not confirm"); },
  });
  const preview = await previewFolder(folderOf([{ path: "A.md", text: "# 十月\r\n记录" }]), freshIdentity);
  await sheet.pick(async () => preview);
  expect(identifyCalls).toBe(0);
  expect(sheet.plan().kind).toBe("ready");

  running.set(true);
  expect(sheet.plan().kind).toBe("running");
  running.set(false);
  expect(sheet.plan().kind).toBe("refreshing");
  expect(identifyCalls).toBe(1);

  reply.resolve(preview.documents.map(({ digest }) => ({ digest, present: true, analyzed: true })));
  await reply.promise;
  expect(sheet.preview()?.documents[0].eligible).toBe(false);
  expect(sheet.plan().kind).toBe("analyzed");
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
      destination: OFFER,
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
    expect(sent).toEqual(action === "reselect" ? [{ documents: second.documents, note: null, choice: DESTINATION }] : []);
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
  expect(initial.choiceKey).toBe(null);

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

test("a single-model harness exposes one model and Consent choice updates the shared key without stale offers", async () => {
  const codexDefault = structured("codex", null);
  const luna = structured("codex", { provider: "openai", modelId: "gpt-6-luna" });
  const singleClaude = structured("claude", { provider: "anthropic", modelId: "sonnet" });
  const offer: ConsentOffer = { choices: [codexDefault, luna, singleClaude] };
  const claudeKey = choiceKey(singleClaude);
  // Selecting codex (two models) vs claude (one model) sizes the 模型 dropdown list per bucket.
  expect(selectorOf(offer.choices, choiceKey(codexDefault)).models.length).toBe(2);
  const claudeSelector = selectorOf(offer.choices, claudeKey);
  expect(claudeSelector.harnesses.length).toBe(2);
  expect(claudeSelector.models.length).toBe(1);

  const preview = await previewFolder(folderOf([{ path: "a.md", text: "一份观察" }]), freshIdentity);
  const shared = signal<string | null>(choiceKey(codexDefault));
  const persisted: string[] = [];
  const sheet = importSession({
    open: true,
    mindName: "白湖科考站",
    identify: freshIdentity,
    destination: offer,
    running: false,
    get choiceKey() { return shared(); },
    onChoose(key: string) { persisted.push(key); shared.set(key); },
    onClose() {},
    onConfirm() {},
  });
  await sheet.pick(async () => preview);
  sheet.choose(claudeKey);
  expect(persisted).toEqual([claudeKey]);
  expect(shared()).toBe(claudeKey);
  // A preference change alone does not trip the changed-offer guard.
  expect(sheet.plan().kind).toBe("ready");
  expect(sheet.plan().sentence).toContain("claude");
  expect(sheet.plan().sentence).toContain("anthropic / sonnet");
  expect(sheet.selector().models.length).toBe(1);
});

const SEARCH_CHOICES: ConsentChoice[] = [
  pure("omp", "白湖工作站", "amazon-bedrock", "anthropic.claude-haiku-4-5"),
  pure("omp", "白湖工作站", "amazon-bedrock", "anthropic.claude-sonnet-4-6"),
  pure("omp", "另一台工作站", "openai", "gpt-6-luna"),
  pure("omp", "另一台工作站", "openai", "gpt-6-pro"),
  pure("omp", "本地推理机", "deepseek", "deepseek-v4-flash"),
];

function searchModels() {
  const tier1 = selectorOf(SEARCH_CHOICES).models;
  const tier2 = selectorOf([
    structured("codex", null),
    structured("codex", { provider: "openai", modelId: "gpt-6-mini" }),
  ]).models;
  return [...tier1, ...tier2];
}

test("SelectorModel carries provider, modelId, tier, harness and sub metadata without changing labels", () => {
  const models = selectorOf(SEARCH_CHOICES).models;
  expect(models[0]).toEqual({
    key: choiceKey(SEARCH_CHOICES[0]),
    label: "amazon-bedrock / anthropic.claude-haiku-4-5",
    provider: "amazon-bedrock",
    modelId: "anthropic.claude-haiku-4-5",
    tier: "pure_reasoning",
    harness: "omp",
    sub: "白湖工作站 · openai-completions",
  });
  expect(models.map((model) => model.label)).toEqual([
    "amazon-bedrock / anthropic.claude-haiku-4-5",
    "amazon-bedrock / anthropic.claude-sonnet-4-6",
    "openai / gpt-6-luna",
    "openai / gpt-6-pro",
    "deepseek / deepseek-v4-flash",
  ]);

  const t2 = selectorOf([
    structured("codex", null),
    structured("codex", { provider: "openai", modelId: "gpt-6-mini" }),
  ]).models;
  expect(t2[0]).toMatchObject({
    label: "默认模型", provider: null, modelId: "默认模型", tier: "structured_shot",
    harness: "codex", sub: "由 codex 本地配置决定",
  });
  expect(t2[1]).toMatchObject({
    label: "openai / gpt-6-mini", provider: "openai", modelId: "gpt-6-mini", tier: "structured_shot",
    harness: "codex", sub: "零工具结构化（denyAll）",
  });

  // Existing selectorOf semantics stay intact: single-model collapse, preferred retention, dedupe and tier priority.
  expect(selectorOf([DESTINATION]).visible).toBe(false);
  expect(selectorOf([DESTINATION]).models).toHaveLength(1);
  expect(selectorOf(SEARCH_CHOICES).visible).toBe(true);
  const kept = selectorOf(SEARCH_CHOICES, choiceKey(SEARCH_CHOICES[3]));
  expect(kept.selectedKey).toBe(choiceKey(SEARCH_CHOICES[3]));
  const deduped = selectorOf([SEARCH_CHOICES[0], SEARCH_CHOICES[0], structured("omp", { provider: "openai", modelId: "gpt-6-mini" })]);
  expect(deduped.models).toHaveLength(1);
  expect(deduped.models[0].tier).toBe("pure_reasoning");
});

test("filterModelsByQuery matches multi-token AND across provider and modelId, ignoring case", () => {
  const all = searchModels();
  expect(filterModelsByQuery(all, "gpt-6").map((m) => m.modelId)).toEqual([
    "gpt-6-luna", "gpt-6-pro", "gpt-6-mini",
  ]);
  expect(filterModelsByQuery(all, "bedrock haiku").map((m) => m.modelId)).toEqual([
    "anthropic.claude-haiku-4-5",
  ]);
  expect(filterModelsByQuery(all, "deepseek").map((m) => m.provider)).toEqual(["deepseek"]);
  expect(filterModelsByQuery(all, "GPT-6  LUNA").map((m) => m.modelId)).toEqual(["gpt-6-luna"]);
  expect(filterModelsByQuery(all, "BEDROCK  HAIKU").map((m) => m.modelId)).toEqual([
    "anthropic.claude-haiku-4-5",
  ]);
  // Tokens must all hit the same model's provider/modelId/label, never different providers.
  expect(filterModelsByQuery(all, "openai haiku")).toEqual([]);
  expect(filterModelsByQuery(all, "bedrock nonexistent-model")).toEqual([]);
});

test("no-match returns empty list and clearing the query restores the full list", () => {
  const all = searchModels();
  expect(filterModelsByQuery(all, "zzz-nonexistent")).toEqual([]);
  const narrowed = filterModelsByQuery(all, "bedrock");
  expect(narrowed).toHaveLength(2);
  expect(filterModelsByQuery(narrowed, "  ")).toHaveLength(2);
  expect(filterModelsByQuery(filterModelsByQuery(all, "zzz-nonexistent"), "")).toEqual([]);
  expect(filterModelsByQuery(all, "")).toEqual(all);
});

test("host_managed sentinel never renders in labels, provider chips or consent sentences", () => {
  const choices = [
    structured("codex", { provider: "host_managed", modelId: "account-model" }),
    structured("codex", { provider: "openai", modelId: "gpt-6-mini" }),
  ];
  const normalized = normalizeChoice(
    structured("codex", { provider: "host_managed", modelId: "account-model" }),
  );
  expect(normalized?.tier).toBe("structured_shot");
  if (normalized?.tier === "structured_shot" && normalized.target.tier === "structured_shot") {
    expect(normalized.target.model?.provider).toBeNull();
  }
  const selector = selectorOf(choices);
  const hostModel = selector.models.find((model) => model.modelId === "account-model");
  expect(hostModel).toMatchObject({
    label: "account-model",
    provider: null,
    modelId: "account-model",
    tier: "structured_shot",
    harness: "codex",
  });
  expect(modelProviderName(hostModel!)).toBe("其他");
  expect(modelProviderCounts(selector.models, "").map((row) => row.provider)).toEqual(["其他", "openai"]);
  expect(filterModelsByProvider(selector.models, "host_managed")).toEqual([]);
  expect(filterModelsByQuery(selector.models, "host_managed")).toEqual([]);
  expect(selector.models.some((model) => model.label.includes("host_managed"))).toBe(false);
  const sentence = consentSentence(
    { tier: "structured_shot", harness: "codex", model: { provider: null, modelId: "account-model" }, permissionMode: "denyAll" },
    { documents: 1, name: "白湖科考站", sourceNote: null },
  );
  expect(sentence).toContain("account-model");
  expect(sentence.includes("host_managed")).toBe(false);
});

test("provider counts come from query-filtered set, chips filter one provider and groups stay stable", () => {
  const all = searchModels();
  expect(modelProviderCounts(all, "")).toEqual([
    { provider: "amazon-bedrock", count: 2 },
    { provider: "openai", count: 3 },
    { provider: "deepseek", count: 1 },
    { provider: "其他", count: 1 },
  ]);
  // Query-filtered counts: bedrock 0 on "gpt-6" drops out of the query-filtered list.
  expect(modelProviderCounts(all, "gpt-6")).toEqual([
    { provider: "openai", count: 3 },
  ]);
  expect(modelProviderCounts(all, "gpt-6-mini")).toEqual([
    { provider: "openai", count: 1 },
  ]);

  const bedrock = filterModelsByProvider(filterModelsByQuery(all, "claude"), "amazon-bedrock");
  expect(bedrock.map((m) => m.modelId)).toEqual([
    "anthropic.claude-haiku-4-5", "anthropic.claude-sonnet-4-6",
  ]);
  expect(filterModelsByProvider(all, "deepseek").map((m) => m.modelId)).toEqual(["deepseek-v4-flash"]);
  expect(filterModelsByProvider(all, "其他").map((m) => m.modelId)).toEqual(["默认模型"]);
  expect(filterModelsByProvider(all, null)).toHaveLength(all.length);

  const groups = groupModelsByProvider(filterModelsByProvider(all, null));
  expect(groups.map((g) => g.provider)).toEqual(["amazon-bedrock", "openai", "deepseek", "其他"]);
  expect(groups.map((g) => g.models.length)).toEqual([2, 3, 1, 1]);
  expect(groupModelsByProvider([])).toEqual([]);
});
