import { effect } from "nsh";
import { expect, open, test, type App } from "nsh/test";
import type { DocumentProgress, IngestRunSummary, MindHandle, ProductionStateView } from "mindcore";
import type {
  ContractView,
  DiscoveryView,
  FrameView,
  ModelCatalogView,
  ModelView,
  ProfileBindingView,
  ProviderView,
  ReclaimProofView,
  RuntimeView,
  SessionProfileView,
  TurnOutcomeView,
  TurnRequestView,
} from "agents-hub";
import { ANALYZED_SENTENCE, DISCOVERING_SENTENCE, UNKNOWN_DESTINATION, choiceKey, selectorOf } from "./consent";
import { createSession, readMinds, type UseClient } from "./minds";
import { DESTINATION, scriptedHost, shapeOf } from "../analysis/scripted.fixture";
import type { StructuredShotTarget } from "../analysis/tiers";
import { DestinationChanged, HubRefusal, HubSession, type HubLike, type RawSession, type RoleFrameRequest } from "../reasoning/hub";
import { harnessViewOf, memoryPreferences } from "./harness";
import { createWindowHost, windowFlow, type WindowDiscovery, type WindowHost } from "./windowFlow";
import { A, B, answer } from "./station.fixture";

const NAME = "白湖科考站";
const MEMORY = "华山松结实良好。";
const KNOWLEDGE = "补给船 11 月 28 日到站。";

const OMP_RUNTIME: RuntimeView = { handle: `rt_${"a".repeat(32)}`, entry: "omp" };
const CODEX_RUNTIME: RuntimeView = { handle: `rt_${"b".repeat(32)}`, entry: "codex" };

function modelView(modelId: string, overrides: Partial<ModelView> = {}): ModelView {
  return {
    modelId,
    isDefault: false,
    capabilities: [],
    inputModalities: [],
    reasoningEfforts: [],
    serviceTiers: [],
    ...overrides,
  };
}

function providerView(id: string, models: ModelView[], overrides: Partial<ProviderView> = {}): ProviderView {
  return { id, models, kind: "real", isDefault: false, canEdit: true, ...overrides };
}

const WINDOW_EXACT: ModelCatalogView = {
  providers: [providerView("loopback", [
    modelView("synthetic-model", { api: "openai-completions", baseUrl: DESTINATION.baseUrl }),
    modelView("other-model", { api: "openai-completions", baseUrl: "https://second.invalid/v1" }),
  ])],
  source: "omp_rpc_available_models",
  customizable: true,
  readonlyReason: null,
  harnessId: "omp",
  droppedCount: 0,
};
const WINDOW_STRUCTURED: ModelCatalogView = {
  providers: [providerView("openai", [modelView("gpt-5-codex"), modelView("gpt-5-mini")])],
  source: "codex_model_list",
  customizable: false,
  readonlyReason: "runtime_managed_destination",
  harnessId: "codex",
  droppedCount: 0,
};

function windowBinding(profile: SessionProfileView): ProfileBindingView {
  return {
    binding: `${profile}:binding`,
    profile,
    status: "ready",
    reason: "none",
    driver: "omp_rpc",
    capabilities: { streaming: true, cancel: true, permissionPolicy: true, mcpInjection: false, resume: false },
    supportsModelSelection: true,
    supportsModelProvider: true,
    supportsReasoningEffort: false,
    supportsServiceTier: false,
    support: {
      streaming: "supported",
      cancel: "supported",
      permissionPolicy: "supported",
      mcpInjection: "not_implemented",
      resume: "not_implemented",
    },
    pureReasoningSupport: { zeroToolSeal: "supported", destinationAttestation: "supported" },
    structuredShotSupport: { outputSchema: "supported" },
    hostAuth: "ready",
  };
}

function windowDiscovery(
  entries: { runtime: RuntimeView; profiles: SessionProfileView[] }[],
): DiscoveryView {
  return {
    runtimes: entries.map((entry) => entry.runtime),
    notInstalled: [],
    probeFailed: [],
    probeFailedReasons: [],
    untrusted: [],
    untrustedReasons: [],
    adaptations: entries.map((entry) => ({
      entry: entry.runtime.entry,
      status: "ready",
      reason: "none",
      supportedProfiles: entry.profiles,
      profileBindings: [],
      catalogAvailable: true,
      catalogSource: "omp_rpc_available_models",
      catalogTier: "catalog",
      catalogReason: null,
    })),
    spellings: entries.map((entry) => ({ spelling: entry.runtime.entry, entry: entry.runtime.entry })),
  };
}

class WindowFakeRaw implements RawSession {
  requests: TurnRequestView[] = [];
  closes = 0;
  cancels = 0;

  async turn(
    request: TurnRequestView,
    onFrame?: ((frame: FrameView) => void) | null,
  ): Promise<TurnOutcomeView> {
    this.requests.push(request);
    onFrame?.({ kind: "text", seq: 1, delta: '{"ok":true}' });
    return { stop: { reason: "end_turn" } };
  }

  async cancel(): Promise<void> {
    this.cancels += 1;
  }

  async close(): Promise<ReclaimProofView> {
    this.closes += 1;
    return {
      reason: "shutdown", leaderExit: "gone", treeExit: "gone", survivors: 0,
      abort: "not_requested", cleanup: "done", escalatedToKill: false, class: "reclaimed",
    };
  }
}

class WindowFakeHub implements HubLike {
  closed = 0;
  contracts: { runtime: RuntimeView; contract: ContractView }[] = [];

  constructor(
    private readonly catalogs: Record<string, ModelCatalogView>,
    private readonly raw: RawSession,
    private readonly view: DiscoveryView,
  ) {}

  async discover(): Promise<DiscoveryView> {
    return this.view;
  }

  inspectProfile(_runtime: RuntimeView, profile: SessionProfileView): ProfileBindingView {
    return windowBinding(profile);
  }

  async listModels(runtime: RuntimeView): Promise<ModelCatalogView> {
    const catalog = this.catalogs[runtime.entry];
    if (catalog === undefined) throw new Error("missing fixture catalog");
    return catalog;
  }

  async openSession(runtime: RuntimeView, contract: ContractView): Promise<RawSession> {
    this.contracts.push({ runtime, contract });
    return this.raw;
  }

  async close(): Promise<void> {
    this.closed += 1;
  }
}

function database() {
  return `.nsh/mind-viewer-test-${Date.now()}-${crypto.randomUUID()}`;
}

async function launch(authorityRoot: string, scenario = "completed") {
  return open("./test-app.tsx", { platform: "macos", width: 860, height: 760, storage: { authorityRoot, scenario } });
}

async function create(app: App, name: string) {
  await app.waitFor("id:create-submit");
  await app.type("label:名称", name);
  await app.press("id:create-submit");
  await app.waitFor("id:family-empty");
  await app.press("id:definition-toggle");
}

async function select(app: App, source = "folder") {
  await app.press("id:open-import");
  await app.waitFor(`id:pick-${source}`);
  await app.press(`id:pick-${source}`);
  await app.waitFor("id:consent-sentence");
  await app.waitUntil(() => !app.texts().includes(DISCOVERING_SENTENCE));
}

function disclosure(app: App, count: number, note: "fresh" | "resume" | null, host = "first.invalid") {
  const sentences = app.texts().filter((text) => text.includes("同意后，这"));
  expect(sentences.length).toBe(1);
  const sentence = sentences[0];
  expect(sentence).toContain(`这 ${count} 份文档、「${NAME}」的定义`);
  expect(sentence).toContain("相关的过往事实、判断及其证据（如有）");
  expect(sentence).toContain(`${host} 上的 loopback / synthetic-model`);
  if (note) expect(sentence).toContain(note === "fresh" ? "本批备注" : "本批原有备注（如有）");
  else expect(sentence).not.toContain("备注");
  expect(sentence).not.toContain("联合巡查");
  expect(app.texts().join(" ")).not.toContain("private-path");
  expect(app.texts().join(" ")).not.toContain("token=");
}

interface Station {
  production: ProductionStateView;
  runs: IngestRunSummary[];
  documents: DocumentProgress[];
  settled: number;
  sent: { head: string; note: string | null }[];
  commands: string[];
}

async function readStation(app: App): Promise<Station> {
  const key = crypto.randomUUID();
  await app.host.send("read-station", key);
  await app.waitUntil(() => !!app.storage()[key]);
  return JSON.parse(app.storage()[key]);
}

async function startInterrupted(root: string, scenario: string) {
  const app = await launch(root, scenario);
  await create(app, NAME);
  await select(app);
  await app.press("id:consent-confirm");
  await app.waitFor(scenario === "final-refusal" ? "id:run-retry" : "id:run-continue");
  await app.waitFor(`text:${MEMORY}`);
  return app;
}

async function resume(app: App) {
  await app.press("id:run-continue");
  await app.waitFor("id:resume-confirm");
  disclosure(app, 2, "resume");
  await app.press("id:resume-confirm");
}

async function assertContinued(app: App, runId: string) {
  await app.waitFor("text:分析完成：2 份文档，新增 3 条。");
  await app.waitFor(`text:${MEMORY}`);
  expect(app.count(`text:${MEMORY}`)).toBe(1);
  const after = await readStation(app);
  expect(after.runs.map((run) => run.runId)).toEqual([runId]);
  expect(after.runs[0].settledDocuments).toBe(2);
}

test("a failed final read keeps the interrupted run recoverable after a read-only retry or switching Minds", async () => {
  for (const action of ["retry", "switch"]) {
    const root = database();
    const app = await startInterrupted(root, "final-refusal");
    try {
      expect(app.shows("id:run-close")).toBe(false);
      expect(app.shows("id:analysis-notice")).toBe(false);
      const before = await readStation(app);
      await select(app);
      expect(app.shows("id:consent-confirm")).toBe(false);
      await app.press("id:sheet-close");
      if (action === "retry") {
        await app.press("id:run-retry");
      } else {
        await app.press("id:new-mind");
        await create(app, "程野");
        await app.press(`text:${NAME}`);
      }
      await app.waitFor("id:run-continue");
      await app.waitFor(`text:${MEMORY}`);
      const afterRetry = await readStation(app);
      expect(afterRetry.runs).toEqual(before.runs);
      await resume(app);
      await assertContinued(app, before.runs[0].runId);
    } finally {
      app.dispose();
    }
  }
}, 60_000);

test("a refused first progress read retries only the read; host startup failure offers continuation, not re-import", async () => {
  const root = database();
  const initial = await startInterrupted(root, "interrupt");
  const before = await readStation(initial);
  initial.dispose();
  const refused = await launch(root, "load-refusal");
  try {
    await refused.waitFor("id:run-retry");
    await select(refused);
    expect(refused.shows("id:consent-confirm")).toBe(false);
    await refused.press("id:sheet-close");
    await refused.press("id:run-retry");
    await refused.waitFor("id:run-continue");
    await refused.waitFor(`text:${MEMORY}`);
    expect((await readStation(refused)).runs).toEqual(before.runs);
  } finally {
    refused.dispose();
  }
  const app = await launch(root, "start-refusal");
  try {
    await app.waitFor("id:run-continue");
    await resume(app);
    await app.waitFor("text:分析在 1/2 份文档后中断（请求失败）");
    await app.waitFor("text:未能继续分析，请再试一次。");
    expect(app.shows("id:analysis-notice")).toBe(true);
    expect(app.shows("id:run-continue")).toBe(true);
    await app.press("id:notice-close");
    await app.waitFor("id:analysis-notice", { state: "gone" });
    await resume(app);
    await assertContinued(app, before.runs[0].runId);
  } finally {
    app.dispose();
  }
}, 60_000);

test("a fresh drive throwing after admission keeps continuation; confirmation hides the stale action before a delayed start", async () => {
  const root = database();
  const initial = await startInterrupted(root, "close-refusal");
  const before = await readStation(initial);
  try {
    expect(initial.shows("id:analysis-notice")).toBe(false);
    expect(initial.shows("id:run-continue")).toBe(true);
  } finally {
    initial.dispose();
  }
  const app = await launch(root, "delayed");
  try {
    await app.waitFor("id:run-continue");
    await app.waitFor(`text:${MEMORY}`);
    await resume(app);
    await app.waitFor("text:分析中");
    expect(app.shows("id:run-continue")).toBe(false);
    expect(app.shows("id:run-bar")).toBe(false);
    expect(app.shows(`text:${MEMORY}`)).toBe(true);
    await select(app, "zip");
    expect(app.shows("id:consent-confirm")).toBe(false);
    await app.press("id:sheet-close");
    await app.host.send("release-start", true);
    await assertContinued(app, before.runs[0].runId);
  } finally {
    app.dispose();
  }
}, 60_000);

test("a new batch hides the prior completed bar before the first step and keeps settled evidence readable", async () => {
  const root = database();
  const app = await launch(root, "delayed-fresh");
  try {
    await create(app, NAME);
    await select(app);
    await app.press("id:consent-confirm");
    await app.waitFor("id:run-close");
    await app.waitFor(`text:${MEMORY}`);
    await select(app, "zip");
    await app.press("id:consent-confirm");
    await app.waitFor("id:run-judge");
    await app.press("id:family-knowledge");
    await app.waitFor(`text:${KNOWLEDGE}`);
    await select(app);
    await app.press("id:consent-confirm");
    await app.waitFor("text:分析中");
    expect(app.shows("id:run-judge")).toBe(false);
    expect(app.shows("id:run-bar")).toBe(false);
    await app.waitFor("id:item-0");
    await app.press("id:item-0");
    await app.waitFor(`text:${B.path}`);
    const before = await readStation(app);
    await select(app);
    expect(app.shows("id:consent-confirm")).toBe(false);
    await app.press("id:sheet-close");
    await app.host.send("release-start", true);
    await app.waitFor("text:未能开始分析，请重新导入材料。");
    await app.press("id:notice-close");
    expect(app.shows("id:run-judge")).toBe(false);
    expect(app.shows("id:run-bar")).toBe(false);
    expect((await readStation(app)).runs).toEqual(before.runs);
    await select(app);
    await app.waitFor("id:consent-confirm");
    await app.press("id:sheet-close");
  } finally {
    app.dispose();
  }
}, 60_000);

for (const scenario of ["overlap-failure", "overlap-change"]) {
  test(`the still-open second preview owns its note and only its source is admitted after ${scenario}`, async () => {
    const app = await launch(database(), scenario);
    try {
      await create(app, NAME);
      await select(app);
      await app.type("id:batch-note", "前一批");
      disclosure(app, 1, "fresh");
      await app.press("id:consent-confirm");
      await app.waitFor("text:分析中");
      await select(app, "zip");
      expect(app.texts()).toContain(B.path);
      expect(app.shows("id:consent-confirm")).toBe(false);
      await app.type("id:batch-note", "后一批");
      await app.host.send("release-start", true);
      await app.waitFor("id:consent-confirm");
      await app.waitFor(scenario === "overlap-change" ? "text:上一批的分析去向已变更，未继续分析。" :
        "text:上一批未能开始分析。");
      expect(app.texts()).toContain(B.path);
      expect(app.texts()).not.toContain(A.path);
      expect(app.value("id:batch-note")).toBe("后一批");
      disclosure(app, 1, "fresh");
      const before = await readStation(app);
      expect(before.runs).toEqual([]);
      expect(before.sent).toEqual([]);
      await app.press("id:consent-confirm");
      await app.waitFor("id:run-close");
      expect(app.shows("id:analysis-notice")).toBe(false);
      expect(app.shows("id:renew-confirm")).toBe(false);
      const after = await readStation(app);
      expect(after.runs.length).toBe(1);
      expect(after.production.documentCount).toBe(1);
      expect(after.documents.map((item) => item.path)).toEqual([B.path]);
      expect(after.sent.map((frame) => frame.note)).toEqual(["后一批"]);
      expect(after.sent[0].head).toContain("备忘");
      expect(after.sent[0].head).not.toContain("观测记录");
    } finally {
      app.dispose();
    }
  }, 30_000);
}

for (const scenario of ["blocked-change", "blocked-unknown"]) {
  test(`the second access stops before writing: ${scenario} keeps the first result and a scoped continuation`, async () => {
    const root = database();
    let app = await launch(root, scenario);
    try {
      await create(app, NAME);
      await select(app);
      disclosure(app, 2, null);
      await app.press("id:consent-confirm");
      if (scenario === "blocked-change") {
        await app.waitFor("id:resume-confirm");
        disclosure(app, 2, "resume", "second.invalid");
      } else {
        await app.waitFor("id:analysis-notice");
        expect(app.shows("id:resume-confirm")).toBe(false);
        expect(app.shows("id:renew-confirm")).toBe(false);
      }
      expect(app.texts().some((text) => text.includes("这次请求没有发出"))).toBe(true);
      expect(app.texts().join(" ")).not.toContain("没有发送任何内容");
      const before = await readStation(app);
      expect(before.sent.length).toBe(1);
      expect(before.sent[0].head).toContain("观测记录");
      expect(before.documents.map(({ state }) => state)).toEqual(["nothing_to_infer", "uncertain"]);
      // An access-only answer contributes no settled document to ingestStatus.
      expect(before.settled).toBe(0);
      await app.press("id:notice-close");
      await app.waitFor("id:run-continue");
      expect(app.texts()).toContain("分析在 0/2 份文档后中断（请求失败）");
      expect(app.texts()).toContain(`「${B.path}」的这次请求没有发出。这份文档没有计入，也没有显示。`);
      expect(app.texts().join(" ")).not.toContain("已经发出");
      expect((await readStation(app)).sent).toEqual(before.sent);
      if (scenario === "blocked-unknown") {
        app.dispose();
        app = await launch(root, scenario);
        await app.waitFor("id:run-continue");
        expect(app.texts()).toContain(`「${B.path}」的结果还不确定。它没有计入，也没有显示。`);
        expect(app.texts().join(" ")).not.toContain("已经发出");
        expect(app.texts().join(" ")).not.toContain("没有发出");
        const after = await readStation(app);
        expect(after.runs).toEqual(before.runs);
        expect(after.sent).toEqual([]);
        return;
      }
      await app.press("id:run-continue");
      await app.waitFor("id:resume-confirm");
      expect((await readStation(app)).sent).toEqual(before.sent);
      await app.press("id:resume-confirm");
      await app.waitFor("id:run-close");
      const after = await readStation(app);
      expect(after.runs.map((run) => run.runId)).toEqual([before.runs[0].runId]);
      expect(after.runs[0].state).toBe("completed");
      expect(after.documents.map(({ state }) => state)).toEqual(["nothing_to_infer", "nothing_to_infer"]);
      expect(after.settled).toBe(0);
      expect(after.sent.length).toBe(2);
      expect(after.sent[1].head).toContain("备忘");
    } finally {
      app.dispose();
    }
  }, 30_000);
}

test("the mounted window closes without writing, settles once, rejects duplicate input and opens the revised judgment", async () => {
  const root = database();
  const app = await launch(root);
  try {
    await create(app, NAME);
    await select(app);
    disclosure(app, 1, null);
    await app.press("id:sheet-close");
    await app.waitFor("id:sheet-close", { state: "gone" });
    expect((await readStation(app)).production.documentCount).toBe(0);
    await app.keyboard.press("enter");
    await app.waitFor("id:pick-folder");
    await app.press("id:pick-folder");
    await app.waitFor("id:consent-confirm");
    await app.type("id:batch-note", "十月");
    disclosure(app, 1, "fresh");
    await app.press("id:consent-confirm");
    await app.waitFor("text:分析完成：1 份文档，新增 2 条。");
    await app.waitFor(`text:${MEMORY}`);
    await app.press("id:item-0");
    await app.waitFor(`text:${A.path}`);
    await app.press("id:run-close");
    await select(app);
    expect(app.texts()).toContain(ANALYZED_SENTENCE);
    expect(app.shows("id:consent-confirm")).toBe(false);
    await app.press("id:sheet-close");
    await app.waitFor("id:run-close");
    expect(app.texts()).toContain("这批材料已经分析过：没有新的证据，没有新增或修改任何条目。");
    await app.press("id:run-close");
    await select(app);
    await app.press("id:sheet-reselect");
    await app.press("id:pick-zip");
    await app.waitFor("id:consent-confirm");
    await app.press("id:consent-confirm");
    await app.waitFor("text:分析完成：1 份文档，新增 1 条，更新 1 个判断。");
    await app.press("id:run-judge");
    await app.waitFor("text:北坡幼苗需要防鼠网。");
    expect(app.texts()).toContain("更新");
    await app.press("id:family-memory");
    await app.waitFor("id:family-empty");
    await app.press("id:scope-all");
    await app.waitFor(`text:${MEMORY}`);
    await app.press("id:family-knowledge");
    await app.waitFor(`text:${KNOWLEDGE}`);
    expect((await readStation(app)).runs.length).toBe(2);
    await app.press("id:new-mind");
    await create(app, "程野");
    expect(app.texts()).not.toContain(KNOWLEDGE);
    await app.press(`text:${NAME}`);
    await app.waitFor("id:scope-all");
    await app.press("id:scope-all");
    await app.waitFor(`text:${MEMORY}`);
    await app.setViewport(360, 680);
    expect(app.layout("id:open-import")?.clipped).toBe(false);
  } finally {
    app.dispose();
  }
}, 60_000);

for (const scenario of ["state-error", "state-timeout", "write-error"]) {
  test(`the second prompt cannot prove delivery after ${scenario}; only explicit continuation retries it`, async () => {
    const app = await launch(database(), scenario);
    try {
      await create(app, NAME);
      await select(app);
      disclosure(app, 2, null);
      await app.press("id:consent-confirm");
      await app.waitFor("id:run-continue");
      await app.waitFor(`text:${MEMORY}`);
      const before = await readStation(app);
      expect(before.commands).toContain("get_state");
      expect(before.commands.includes("prompt")).toBe(scenario === "write-error");
      expect(before.sent.length).toBe(1);
      expect(before.sent[0].head).toContain("观测记录");
      expect(before.settled).toBe(1);
      expect(before.documents.map(({ state }) => state)).toEqual(["settled", "uncertain"]);
      expect(app.texts()).toContain(`「${B.path}」的结果还不确定。它没有计入，也没有显示。`);
      const text = app.texts().join(" ");
      expect(text).not.toContain("已经发出");
      expect(text).not.toContain("private-write-error");
      expect(text).not.toContain("get_state");
      expect(text).not.toContain("timed out");
      await app.press("id:run-continue");
      await app.waitFor("id:resume-confirm");
      disclosure(app, 2, "resume");
      expect((await readStation(app)).sent).toEqual(before.sent);
      await app.press("id:resume-confirm");
      await assertContinued(app, before.runs[0].runId);
      const after = await readStation(app);
      expect(after.sent.length).toBe(2);
      expect(after.sent[1].head).toContain("备忘");
    } finally {
      app.dispose();
    }
  }, 30_000);
}

test("a second document with no confirmed answer remains uncertain; reopening resumes the same pins after explicit consent", async () => {
  const root = database();
  const app = await launch(root, "interrupt");
  let before: Station;
  try {
    await create(app, NAME);
    await select(app);
    await app.type("id:batch-note", "联合巡查");
    disclosure(app, 2, "fresh");
    await app.press("id:consent-confirm");
    await app.waitFor("id:run-continue");
    await app.waitFor(`text:${MEMORY}`);
    expect(app.texts()).toContain(`「${B.path}」的结果还不确定：已经发出，但没有收到可以确认的回答。它没有计入，也没有显示。`);
    await app.press("id:family-knowledge");
    await app.waitFor(`text:${MEMORY}`, { state: "gone" });
    expect(app.texts()).not.toContain(KNOWLEDGE);
    expect(app.shows("id:family-empty")).toBe(false);
    before = await readStation(app);
    expect(before.commands).toContain("prompt");
    expect(before.sent.length).toBe(2);
    expect(before.sent[1].head).toContain("备忘");
  } finally {
    app.dispose();
  }
  expect(before.runs[0].settledDocuments).toBe(1);
  const reopened = await launch(root);
  try {
    await reopened.waitFor("text:分析在 1/2 份文档后中断（应用被关闭）");
    await reopened.press("id:run-continue");
    await reopened.waitFor("id:resume-confirm");
    disclosure(reopened, 2, "resume");
    await reopened.press("id:notice-close");
    expect(reopened.shows("id:run-continue")).toBe(true);
    await reopened.press("id:run-continue");
    await reopened.waitFor("id:resume-confirm");
    await reopened.press("id:resume-confirm");
    await reopened.waitFor("text:分析完成：2 份文档，新增 3 条。");
    await reopened.press("id:family-knowledge");
    await reopened.waitFor(`text:${KNOWLEDGE}`);
    await reopened.press("id:family-memory");
    await reopened.waitFor(`text:${MEMORY}`);
    expect(reopened.count(`text:${MEMORY}`)).toBe(1);
    const after = await readStation(reopened);
    expect(after.runs.map((run) => run.runId)).toEqual([before.runs[0].runId]);
    expect(after.runs[0].settledDocuments).toBe(2);
  } finally {
    reopened.dispose();
  }
}, 60_000);

test("a pending role shares its owner, blocks another start and cannot overwrite a different Mind", async () => {
  const session = createSession(database());
  const [station, group] = await session(async (client) => {
    for (const name of [NAME, "程野"]) {
      const info = await client.createMind({ displayName: name });
      await client.saveProfile(info.id, { name, tags: [], aliases: [], description: null });
    }
    return readMinds(client);
  });
  if (!station.definition || !group.definition) throw new Error("Expected two definitions");
  const started = Promise.withResolvers<void>();
  const release = Promise.withResolvers<void>();
  const worker = scriptedHost({ prepared: () => DESTINATION, answer: () => new Error("no answer") });
  const updates: string[] = [];
  const flow = windowFlow(session, {
    async discover() { return DESTINATION; },
    async pick(_source, identify) {
      const [identity] = await identify({ documents: [A] });
      return {
        truncated: false, excluded: [],
        documents: [{ ...identity, path: A.path, text: A.bytes, bytes: new TextEncoder().encode(A.bytes).length,
          eligible: true, aliases: [] }],
      };
    },
    async start() {
      return {
        prepare: () => worker.prepare(),
        async prompt(frame) {
          started.resolve();
          await release.promise;
          return worker.prompt(frame);
        },
        close: () => worker.close(),
      };
    },
  }, (info) => updates.push(info.id));
  flow.select({ ...station, definition: station.definition });
  flow.openImport();
  const preview = await flow.pickSource("folder");
  await flow.settled();
  const offer = flow.destination();
  const choice = offer?.choices[0];
  if (!preview || !choice) throw new Error("No station batch");
  const batch = { documents: preview.documents, note: "十月", choice };
  const driving = flow.confirm(batch);
  await started.promise;
  try {
    expect(flow.page()?.bar?.title).toBe("正在分析 · 0/1 份文档");
    flow.openImport();
    expect(flow.blocked()).toBe(true);
    await flow.confirm(batch);
    expect((await session(readMinds)).length).toBe(2);
    flow.select({ ...group, definition: group.definition });
    expect(flow.importing()).toBe(false);
    expect(flow.blocked()).toBe(false);
  } finally {
    release.resolve();
    await driving;
  }
  expect(worker.frames.length).toBe(1);
  expect(JSON.parse(worker.frames[0].payload).source_note).toBe("十月");
  expect(worker.closed).toBe(true);
  expect(updates).toEqual([station.id]);
  expect(flow.page()?.id).toBe(group.id);
  expect(flow.page()?.bar).toBeNull();
}, 30_000);

test("a multi-target discovery defaults to Tier 1 and launches a chosen Tier 2 harness by exact target", async () => {
  const session = createSession(database());
  const [station] = await session(async (client) => {
    const info = await client.createMind({ displayName: NAME });
    await client.saveProfile(info.id, { name: NAME, tags: [], aliases: [], description: null });
    return readMinds(client);
  });
  if (!station.definition) throw new Error("Expected a definition");
  const structuredTarget: StructuredShotTarget = {
    tier: "structured_shot",
    harness: "claude",
    model: { provider: "anthropic", modelId: "sonnet" },
    permissionMode: "denyAll",
  };
  const pureTarget = {
    tier: "pure_reasoning" as const,
    harness: "omp",
    host: "first.invalid",
    provider: "loopback",
    id: "synthetic-model",
    api: "openai-completions",
  };
  let targetCalls = 0;
  const flow = windowFlow(session, {
    async discover() {
      return {
        choices: [
          { entry: "omp", tier: "pure_reasoning" as const, target: pureTarget, destination: DESTINATION },
          { entry: "claude", tier: "structured_shot" as const, target: structuredTarget },
        ],
      };
    },
    async pick(_source, identify) {
      const [identity] = await identify({ documents: [A] });
      return {
        truncated: false, excluded: [],
        documents: [{
          ...identity, path: A.path, text: A.bytes,
          bytes: new TextEncoder().encode(A.bytes).length, eligible: true, aliases: [],
        }],
      };
    },
    async start() {
      throw new Error("Tier 2 must use its exact target entry");
    },
    async startTarget(target) {
      targetCalls += 1;
      expect(target).toEqual(structuredTarget);
      const worker = scriptedHost({
        prepared: () => DESTINATION,
        answer(frame) {
          const shape = shapeOf(frame);
          const payload = JSON.parse(frame.payload);
          const role = shape === "access" ? "access" : shape === "claims" ? "extractor" :
            shape === "judgments" ? "synthesis" : "reviewer";
          const reply = answer({
            role, payload: frame.payload, documentId: payload.claims ? "document" : null,
          }, true);
          return JSON.stringify(reply.value);
        },
      });
      return {
        harness: "claude",
        structured: structuredTarget,
        prepare: () => worker.prepare(),
        prompt: (frame, id, onWritten) => worker.prompt(frame, id, onWritten),
        close: () => worker.close(),
      };
    },
  }, () => {});
  flow.select({ ...station, definition: station.definition });
  flow.openImport();
  const preview = await flow.pickSource("folder");
  await flow.settled();
  const offer = flow.destination();
  if (!preview || !offer) throw new Error("Missing multi-target offer");
  expect(selectorOf(offer.choices).selectedHarness).toBe("omp");
  expect(selectorOf(offer.choices).visible).toBe(true);
  const claude = offer.choices.find((choice) => choice.entry === "claude");
  if (!claude) throw new Error("Missing Tier 2 choice");
  await flow.confirm({ documents: preview.documents, note: null, choice: claude });
  expect(targetCalls).toBe(1);
  expect(flow.page()?.bar?.kind).toBe("completed");
  expect(flow.page()?.bar?.title).toContain("分析完成");
}, 30_000);

test("discovery refusal codes stay fixed and never carry host paths into sheet state", async () => {
  const session = createSession(database());
  const [station] = await session(async (client) => {
    const info = await client.createMind({ displayName: NAME });
    await client.saveProfile(info.id, { name: NAME, tags: [], aliases: [], description: null });
    return readMinds(client);
  });
  if (!station.definition) throw new Error("Expected a definition");
  let reported = "HOST_AUTH_UNAVAILABLE";
  const flow = windowFlow(session, {
    async discover() {
      return { choices: [], failure: reported };
    },
    async pick(_source, identify) {
      const [identity] = await identify({ documents: [A] });
      return {
        truncated: false, excluded: [],
        documents: [{
          ...identity, path: A.path, text: A.bytes,
          bytes: new TextEncoder().encode(A.bytes).length, eligible: true, aliases: [],
        }],
      };
    },
    async start() {
      throw new Error("A refused discovery must never start a host");
    },
  }, () => {});
  flow.select({ ...station, definition: station.definition });
  for (const [raw, expected] of [
    ["HOST_AUTH_UNAVAILABLE", "HOST_AUTH_UNAVAILABLE"],
    ["UNTRUSTED_FILE", "UNTRUSTED_FILE"],
    ["DESTINATION_CHANGED", "DESTINATION_CHANGED"],
    ["UPSTREAM_CHANGED", "UPSTREAM_CHANGED"],
    ["HOST_AUTH_UNAVAILABLE /private/host?token=secret", "REFUSED"],
  ] as const) {
    reported = raw;
    flow.openImport();
    const preview = await flow.pickSource("folder");
    await flow.settled();
    const offer = flow.destination();
    if (!preview || !offer) throw new Error("Missing refused offer");
    expect(offer.failure).toBe(expected);
    expect(JSON.stringify(offer)).not.toContain("/private");
    expect(JSON.stringify(offer)).not.toContain("token=");
    expect(flow.confirm({ documents: preview.documents, note: null, choice: {
      entry: "omp", tier: "pure_reasoning",
      target: { tier: "pure_reasoning", harness: "omp", host: "first.invalid", provider: "loopback",
        id: "synthetic-model", api: "openai-completions" },
    } })).toBe(undefined);
  }
}, 30_000);

test("a path change on rediscovery asks once for the latest destination and narrow keyboard approval can decline", async () => {
  for (const approve of [false, true]) {
    const root = database();
    const app = await launch(root, "discovery-drift");
    try {
      await create(app, NAME);
      await app.setViewport(360, 680);
      await select(app);
      disclosure(app, 1, null);
      await app.type("id:batch-note", "联合巡查");
      disclosure(app, 1, "fresh");
      // Tab order from 本批备注: 更改分析工具 (always in the target row) → 关闭 → 同意并开始分析.
      await app.keyboard.press("tab");
      await app.keyboard.press("tab");
      await app.keyboard.press("tab");
      expect(app.layout("id:consent-confirm")?.clipped).toBe(false);
      expect(app.layout("id:consent-sentence")?.clipped).toBe(false);
      await app.keyboard.press("enter");
      await app.waitFor("id:renew-confirm");
      disclosure(app, 1, "fresh", "second.invalid");
      expect(app.layout("id:analysis-notice")?.clipped).toBe(false);
      expect(app.layout("id:renew-confirm")?.clipped).toBe(false);
      expect((await readStation(app)).production.documentCount).toBe(0);
      if (approve) {
        await app.keyboard.press("tab");
        await app.keyboard.press("enter");
        await app.waitFor(`text:${MEMORY}`);
        expect((await readStation(app)).runs.length).toBe(1);
      } else {
        await app.keyboard.press("escape");
        await app.waitFor("id:renew-confirm", { state: "gone" });
        expect((await readStation(app)).runs).toEqual([]);
      }
    } finally {
      app.dispose();
    }
  }
}, 60_000);

test("a changed destination on resume asks for the same pins, with no implicit replay before reapproval", async () => {
  const root = database();
  const interrupted = await startInterrupted(root, "interrupt");
  const before = await readStation(interrupted);
  interrupted.dispose();
  const app = await launch(root, "discovery-drift");
  try {
    await app.waitFor("id:run-continue");
    await app.setViewport(360, 680);
    await resume(app);
    await app.waitFor("id:resume-confirm");
    disclosure(app, 2, "resume", "second.invalid");
    expect(app.layout("id:analysis-notice")?.clipped).toBe(false);
    expect(app.layout("id:resume-confirm")?.clipped).toBe(false);
    expect((await readStation(app)).runs).toEqual(before.runs);
    await app.press("id:resume-confirm");
    await assertContinued(app, before.runs[0].runId);
  } finally {
    app.dispose();
  }
}, 30_000);

test("a verified path-only change during worker preparation requires a new approval, not an unknown destination", async () => {
  const root = database();
  const app = await launch(root, "drift");
  try {
    await create(app, NAME);
    await select(app);
    await app.press("id:consent-confirm");
    await app.waitFor("id:analysis-notice");
    expect(app.texts()).not.toContain(UNKNOWN_DESTINATION);
    await app.waitFor("id:renew-confirm");
    disclosure(app, 1, null);
    expect((await readStation(app)).production.documentCount).toBe(0);
    await app.press("id:renew-confirm");
    await app.waitFor(`text:${MEMORY}`);
    expect((await readStation(app)).runs.length).toBe(1);
  } finally {
    app.dispose();
  }
}, 30_000);

test("unknown destinations before and after approval remain close-only", async () => {
  for (const scenario of ["unknown", "lost"]) {
    const root = database();
    const app = await launch(root, scenario);
    try {
      await create(app, NAME);
      await select(app);
      if (scenario === "unknown") {
        expect(app.shows("id:consent-confirm")).toBe(false);
        expect(app.shows("id:sheet-reselect")).toBe(false);
        await app.waitFor(`text:${UNKNOWN_DESTINATION}`);
        await app.press("id:sheet-close");
      } else {
        await app.press("id:consent-confirm");
        await app.waitFor(`text:${UNKNOWN_DESTINATION}`);
        expect(app.shows("id:renew-confirm")).toBe(false);
        expect(app.shows("id:resume-confirm")).toBe(false);
        await app.press("id:notice-close");
      }
      await app.waitFor("id:family-empty");
      const station = await readStation(app);
      expect(station.runs).toEqual([]);
      expect(station.production.documentCount).toBe(0);
    } finally {
      app.dispose();
    }
  }
}, 30_000);

test("a single-destination consent approves a run whose started host reports its harness", async () => {
  const session = createSession(database());
  const [station] = await session(async (client) => {
    const info = await client.createMind({ displayName: NAME });
    await client.saveProfile(info.id, { name: NAME, tags: [], aliases: [], description: null });
    return readMinds(client);
  });
  if (!station.definition) throw new Error("Expected a definition");
  const worker = scriptedHost({
    prepared: () => DESTINATION,
    answer(frame) {
      const shape = shapeOf(frame);
      const payload = JSON.parse(frame.payload);
      const role = shape === "access" ? "access" : shape === "claims" ? "extractor" :
        shape === "judgments" ? "synthesis" : "reviewer";
      const reply = answer({ role, payload: frame.payload, documentId: payload.claims ? "document" : null }, true);
      return JSON.stringify(reply.value);
    },
  });
  const flow = windowFlow(session, {
    async discover() { return DESTINATION; },
    async pick(_source, identify) {
      const [identity] = await identify({ documents: [A] });
      return {
        truncated: false, excluded: [],
        documents: [{
          ...identity, path: A.path, text: A.bytes,
          bytes: new TextEncoder().encode(A.bytes).length, eligible: true, aliases: [],
        }],
      };
    },
    async start() {
      return {
        harness: "omp",
        prepare: () => worker.prepare(),
        prompt: (frame, id, onWritten) => worker.prompt(frame, id, onWritten),
        close: () => worker.close(),
      };
    },
  }, () => {});
  flow.select({ ...station, definition: station.definition });
  flow.openImport();
  const preview = await flow.pickSource("folder");
  await flow.settled();
  const offer = flow.destination();
  const choice = offer?.choices[0];
  if (!preview || !choice) throw new Error("No station batch");
  await flow.confirm({ documents: preview.documents, note: null, choice });
  expect(flow.notice()).toBeNull();
  expect(worker.frames.length).toBeGreaterThan(0);
  expect(flow.page()?.bar?.kind).toBe("completed");
  expect(flow.page()?.bar?.title).toContain("分析完成");
}, 30_000);

test("the production window host discovers every harness and tier, shows the selector and opens both tiers", async () => {
  const view = windowDiscovery([
    { runtime: OMP_RUNTIME, profiles: ["pure_reasoning"] },
    { runtime: CODEX_RUNTIME, profiles: ["structured_shot"] },
  ]);
  const hubs: WindowFakeHub[] = [];
  const raw = new WindowFakeRaw();
  const host = createWindowHost({
    cwd: "",
    pick: async () => null,
    connect: async () => {
      const hub = new WindowFakeHub({ omp: WINDOW_EXACT, codex: WINDOW_STRUCTURED }, raw, view);
      hubs.push(hub);
      return hub;
    },
  });
  const discovery = await host.discover();
  if (!discovery || !("choices" in discovery)) throw new Error("Expected a multi-choice discovery");
  const choices = discovery.choices;
  expect(choices.map((choice) => [choice.entry, choice.tier])).toEqual([
    ["omp", "pure_reasoning"],
    ["omp", "pure_reasoning"],
    ["codex", "structured_shot"],
    ["codex", "structured_shot"],
    ["codex", "structured_shot"],
  ]);
  expect(choices[0].destination).toEqual(DESTINATION);
  expect(choices[1].destination).toEqual({
    ...DESTINATION,
    modelId: "other-model",
    baseUrl: "https://second.invalid/v1",
  });
  expect(choices.slice(2).every((choice) => choice.destination === undefined)).toBe(true);
  expect(hubs[0].closed).toBe(1);
  const selector = selectorOf(choices);
  expect(selector.visible).toBe(true);
  expect(selector.harnesses.map((harness) => harness.entry)).toEqual(["omp", "codex"]);
  const codex = choices.find((choice) => choice.entry === "codex");
  if (!codex || !codex.target || codex.target.tier !== "structured_shot") throw new Error("Missing codex choice");
  expect(codex.target.model).toBeNull();
  const codexSelector = selectorOf(choices, choiceKey(codex));
  expect(codexSelector.models[0].label).toBe("默认模型");
  expect(codexSelector.models.length).toBeGreaterThan(1);

  const structuredHost = await host.startTarget!(codex.target, "run_codex");
  expect(hubs[1].closed).toBe(0);
  expect(hubs[1].contracts[0].contract).toEqual({
    profile: "structured_shot",
    permissionMode: "denyAll",
    timeoutMs: 600_000,
  });
  expect(structuredHost.harness).toBe("codex");
  expect(structuredHost.structured?.harness).toBe("codex");
  await structuredHost.prompt({ systemPrompt: "fixed", outputSchema: { type: "object" }, payload: "{}" });
  expect(raw.requests[0]).toEqual({
    profile: "structured_shot",
    prompt: "fixed\n\n{}",
    outputSchema: { type: "object" },
  });
  await structuredHost.cancel?.();
  expect(raw.cancels).toBe(1);
  await structuredHost.close();
  expect(hubs[1].closed).toBe(1);
  expect(raw.closes).toBe(1);

  const pure = choices[0];
  const pureHost = await host.startTarget!(pure.target, "run_omp");
  expect(hubs[2].contracts[0].contract.profile).toBe("pure_reasoning");
  expect(hubs[2].contracts[0].contract.permissionMode).toBe("denyAll");
  expect(pureHost.harness).toBe("omp");
  expect(pureHost.structured).toBeUndefined();
  await pureHost.prompt({ systemPrompt: "fixed", outputSchema: { type: "object" }, payload: '{"leg":"access"}' });
  expect(raw.requests[1]).toEqual({
    profile: "pure_reasoning",
    consent: DESTINATION,
    prompt: '{"leg":"access"}',
    outputSchema: { type: "object" },
    instructions: "fixed",
  });
  await pureHost.close();
  expect(hubs[2].closed).toBe(1);
  expect(raw.closes).toBe(2);
}, 30_000);

test("consent opens the shared dialog from 更改分析工具 with keyboard and Esc layering at 360x680", async () => {
  const app = await launch(database(), "production-host");
  try {
    await create(app, NAME);
    await app.setViewport(360, 680);
    await select(app);
    // Normal flow is note → honest sentence → current target row + 更改分析工具 → confirm, never inline pickers.
    expect(app.shows("id:consent-selector")).toBe(false);
    expect(app.shows("id:harness-select")).toBe(false);
    expect(app.shows("id:model-select")).toBe(false);
    expect(app.shows("id:model-picker-input")).toBe(false);
    expect(app.shows("id:consent-change-harness")).toBe(true);
    expect(app.shows("id:consent-target-row")).toBe(true);
    expect(app.shows("id:harness-dialog")).toBe(false);
    const tier1 = app.texts().filter((text) => text.includes("同意后，这"));
    expect(tier1.length).toBe(1);
    expect(tier1[0]).toContain("first.invalid 上的 loopback / synthetic-model / openai-completions");
    expect(tier1[0]).toContain("纯推理，8 步密封，omp");
    expect(tier1[0]).not.toContain("默认模型");
    expect(app.texts()).toContain("omp · 纯推理");
    expect(app.texts()).toContain("loopback / synthetic-model");

    const note = app.layout("id:batch-note");
    const link = app.layout("id:consent-change-harness");
    const sentence = app.layout("id:consent-sentence");
    const confirm = app.layout("id:consent-confirm");
    if (!note || !link || !sentence || !confirm) throw new Error("missing consent layout");
    for (const box of [note, link, sentence, confirm]) {
      expect(box.clipped).toBe(false);
      expect(box.x >= 0 && box.x + box.width <= 360).toBe(true);
    }
    expect(sentence.y).toBeGreaterThanOrEqual(note.y + note.height);
    expect(link.y).toBeGreaterThanOrEqual(sentence.y + sentence.height);
    expect(confirm.y).toBeGreaterThanOrEqual(link.y + link.height);

    // From the note, one Tab reaches 更改分析工具 and Enter opens the shared Dialog above ImportSheet.
    await app.type("id:batch-note", "十月");
    await app.keyboard.press("tab");
    await app.keyboard.press("enter");
    await app.waitFor("id:harness-dialog");
    expect(app.shows("id:consent-selector")).toBe(false);
    expect(app.shows("id:rail-harness-select")).toBe(true);
    expect(app.shows("id:model-picker-input")).toBe(true);
    expect(app.shows("id:import-sheet")).toBe(true);
    for (const id of ["rail-harness-active", "rail-model-active", "rail-harness-select", "model-picker-input", "rail-harness-refresh", "harness-dialog-close"]) {
      const box = app.layout(`id:${id}`);
      expect(box?.clipped).toBe(false);
      expect(box !== null && box.x >= 0 && box.x + box.width <= 360).toBe(true);
    }

    // Esc layering: first Esc closes only the model list, second closes only the dialog.
    await app.press("id:model-picker-input");
    await app.waitUntil(() => app.count("role:option") > 0);
    await app.keyboard.press("escape");
    await app.waitUntil(() => app.count("role:option") === 0);
    expect(app.shows("id:harness-dialog")).toBe(true);
    expect(app.shows("id:import-sheet")).toBe(true);
    await app.keyboard.press("escape");
    await app.waitFor("id:harness-dialog", { state: "gone" });
    expect(app.shows("id:import-sheet")).toBe(true);
    expect(app.shows("id:consent-selector")).toBe(false);

    // Reopen from Consent and switch model; selection stays a preference until 同意并开始分析.
    await app.press("id:consent-change-harness");
    await app.waitFor("id:harness-dialog");
    await app.press("id:model-picker-input");
    await app.waitFor("text:other-model");
    await app.press("text:other-model");
    await app.waitUntil(() => app.value("id:model-picker-input") === "loopback / other-model");
    expect(app.shows("id:harness-dialog")).toBe(true);
    await app.press("id:harness-dialog-close");
    await app.waitFor("id:harness-dialog", { state: "gone" });
    expect(app.shows("id:import-sheet")).toBe(true);
    expect(app.texts()).toContain("loopback / other-model");
    expect(app.accessibility("id:rail-harness-trigger")?.label).toContain("loopback / other-model");
    expect(app.shows("id:consent-selector")).toBe(false);
    expect((await readStation(app)).sent).toEqual([]);

    await app.press("id:consent-confirm");
    await app.waitFor("id:run-close");
    await app.waitFor("text:分析完成：1 份文档，新增 2 条。");
    expect((await readStation(app)).sent.length).toBeGreaterThan(0);
  } finally {
    app.dispose();
  }
}, 60_000);

test("the production host launches a selected Tier 2 harness from the shared dialog with its honest consent", async () => {
  const app = await launch(database(), "production-host");
  try {
    await create(app, NAME);
    await select(app);
    expect(app.shows("id:harness-select")).toBe(false);
    expect(app.shows("id:model-select")).toBe(false);
    await app.press("id:consent-change-harness");
    await app.waitFor("id:harness-dialog");
    await app.press("id:rail-harness-select");
    await app.press("text:claude · 零工具结构化");
    await app.waitFor("id:model-picker-input");
    expect(app.texts()).toContain("权限 denyAll · 上游由 claude 配置管理");
    await app.press("id:harness-dialog-close");
    await app.waitFor("id:harness-dialog", { state: "gone" });
    // Closing the dialog returns to ImportSheet with its sentence and the Rail trigger synced.
    expect(app.shows("id:import-sheet")).toBe(true);
    const tier2 = app.texts().filter((text) => text.includes("同意后，这"));
    expect(tier2.length).toBe(1);
    expect(tier2[0]).toContain("将通过 claude 以零工具权限模式（denyAll）和模型 claude 的默认模型 读取");
    expect(tier2[0]).toContain("由 claude 自身配置管理的上游端点");
    expect(tier2[0]).not.toContain("第一台");
    expect(tier2[0]).not.toContain("first.invalid");
    expect(tier2[0]).not.toContain("8 步密封");
    expect(tier2[0]).not.toContain("omp");
    expect(app.accessibility("id:rail-harness-trigger")?.label).toContain("claude · 零工具结构化");
    // A read-only claude catalog still exposes ModelPicker inside the dialog.
    await app.press("id:consent-change-harness");
    await app.waitFor("id:model-picker-input");
    await app.keyboard.press("escape");
    await app.waitFor("id:harness-dialog", { state: "gone" });
    expect(app.shows("id:import-sheet")).toBe(true);
    await app.press("id:consent-confirm");
    await app.waitFor("id:run-close");
    await app.waitFor("text:分析完成：1 份文档，新增 2 条。");
    expect((await readStation(app)).sent.length).toBeGreaterThan(0);
  } finally {
    app.dispose();
  }
}, 60_000);

test("startup discovery persists the highest-trust default, falls back from stale keys and keeps selection a preference", async () => {
  const pureChoice = {
    entry: "omp",
    tier: "pure_reasoning" as const,
    target: {
      tier: "pure_reasoning" as const,
      harness: "omp",
      host: "first.invalid",
      provider: "loopback",
      id: "synthetic-model",
      api: "openai-completions",
    },
    destination: DESTINATION,
  };
  const defaultShot = {
    entry: "codex",
    tier: "structured_shot" as const,
    target: { tier: "structured_shot" as const, harness: "codex", model: null, permissionMode: "denyAll" as const },
  };
  const lunaShot = {
    entry: "codex",
    tier: "structured_shot" as const,
    target: {
      tier: "structured_shot" as const,
      harness: "codex",
      model: { provider: "openai", modelId: "gpt-6-luna" },
      permissionMode: "denyAll" as const,
    },
  };
  const lunaKey = choiceKey(lunaShot);
  const pureKey = choiceKey(pureChoice);
  const staleKey = JSON.stringify(["structured_shot", "gone", "gone", null, null, "denyAll"]);
  const store = memoryPreferences(staleKey);
  let offer: { choices: unknown[] } = { choices: [defaultShot, lunaShot, pureChoice] };
  let starts = 0;
  const session = createSession(database());
  const flow = windowFlow(session, {
    async discover() { return offer as never; },
    async pick() { return null; },
    async startTarget() {
      starts += 1;
      throw new Error("a selection must never start a run");
    },
  }, () => {}, { preference: store });

  await flow.startHarnessDiscovery();
  expect(flow.discovering()).toBe(false);
  expect(flow.selectedKey()).toBe(pureKey);
  expect(store.value).toBe(pureKey);

  expect(flow.choose(lunaKey)).toBe(true);
  expect(flow.selectedKey()).toBe(lunaKey);
  expect(store.value).toBe(lunaKey);
  expect(flow.choose("not-a-target")).toBe(false);
  expect(flow.selectedKey()).toBe(lunaKey);
  expect(starts).toBe(0);

  // A refresh that no longer offers the persisted key falls back to the highest-trust default.
  offer = { choices: [defaultShot, { ...lunaShot, target: { ...lunaShot.target, model: { provider: "openai", modelId: "retired" } } }] };
  await flow.refreshHarnessDiscovery();
  expect(flow.selectedKey()).toBe(choiceKey(defaultShot));
  expect(store.value).toBe(choiceKey(defaultShot));
  expect(starts).toBe(0);
}, 30_000);

test("pickSource returns the local preview immediately while harness discovery settles asynchronously", async () => {
  const session = createSession(database());
  const [station] = await session(async (client) => {
    const info = await client.createMind({ displayName: NAME });
    await client.saveProfile(info.id, { name: NAME, tags: [], aliases: [], description: null });
    return readMinds(client);
  });
  if (!station.definition) throw new Error("Expected a definition");
  const pureChoice = {
    entry: "omp",
    tier: "pure_reasoning" as const,
    target: {
      tier: "pure_reasoning" as const,
      harness: "omp",
      host: "first.invalid",
      provider: "loopback",
      id: "synthetic-model",
      api: "openai-completions",
    },
    destination: DESTINATION,
  };
  let gate = Promise.withResolvers<WindowDiscovery>();
  let calls = 0;
  const flow = windowFlow(session, {
    discover() {
      calls += 1;
      return gate.promise;
    },
    async pick(_source, identify) {
      const [identity] = await identify({ documents: [A] });
      return {
        truncated: false, excluded: [],
        documents: [{
          ...identity, path: A.path, text: A.bytes,
          bytes: new TextEncoder().encode(A.bytes).length, eligible: true, aliases: [],
        }],
      };
    },
    async startTarget() { throw new Error("no run in this test"); },
  }, () => {});
  flow.select({ ...station, definition: station.definition });
  flow.openImport();

  const preview = await flow.pickSource("folder");
  expect(preview?.documents.length).toBe(1);
  expect(calls).toBe(1);
  expect(flow.discovering()).toBe(true);
  expect(flow.destination()).toBe(null);
  gate.resolve({ choices: [pureChoice] });
  await flow.settled();
  expect(flow.discovering()).toBe(false);
  expect(flow.destination()?.choices.length).toBe(1);

  gate = Promise.withResolvers<WindowDiscovery>();
  const second = await flow.pickSource("zip");
  expect(second?.documents.length).toBe(1);
  expect(calls).toBe(2);
  expect(flow.discovering()).toBe(true);
  expect(flow.destination()).toBe(null);
  gate.resolve({ choices: [], failure: "HOST_AUTH_UNAVAILABLE" });
  await flow.settled();
  expect(flow.discovering()).toBe(false);
  expect(flow.destination()).toEqual({ choices: [], failure: "HOST_AUTH_UNAVAILABLE" });
}, 30_000);

test("empty and analyzed previews keep the last offered harness destination and selection on the rail", async () => {
  const pureChoice = {
    entry: "omp",
    tier: "pure_reasoning" as const,
    target: {
      tier: "pure_reasoning" as const,
      harness: "omp",
      host: "first.invalid",
      provider: "loopback",
      id: "synthetic-model",
      api: "openai-completions",
    },
    destination: DESTINATION,
  };
  const lunaChoice = {
    entry: "codex",
    tier: "structured_shot" as const,
    target: {
      tier: "structured_shot" as const,
      harness: "codex",
      model: { provider: "openai", modelId: "gpt-6-luna" },
      permissionMode: "denyAll" as const,
    },
  };
  const lunaKey = choiceKey(lunaChoice);
  const session = createSession(database());
  const [station] = await session(async (client) => {
    const info = await client.createMind({ displayName: NAME });
    await client.saveProfile(info.id, { name: NAME, tags: [], aliases: [], description: null });
    return readMinds(client);
  });
  if (!station.definition) throw new Error("Expected a definition");
  let mode: "empty" | "analyzed" = "empty";
  let discoverCalls = 0;
  const flow = windowFlow(session, {
    async discover() {
      discoverCalls += 1;
      return { choices: [pureChoice, lunaChoice] };
    },
    async pick(_source, identify) {
      if (mode === "empty") return { truncated: false, excluded: [], documents: [] };
      const [identity] = await identify({ documents: [A] });
      return {
        truncated: false, excluded: [],
        documents: [{
          ...identity, path: A.path, text: A.bytes,
          bytes: new TextEncoder().encode(A.bytes).length,
          present: true, analyzed: true, eligible: false, aliases: [],
        }],
      };
    },
    async startTarget() { throw new Error("a pick must not start a worker"); },
  }, () => {});
  await flow.startHarnessDiscovery();
  expect(flow.choose(lunaKey)).toBe(true);
  const before = flow.destination();
  expect(before).not.toBeNull();
  expect(discoverCalls).toBe(1);

  flow.select({ ...station, definition: station.definition });
  flow.openImport();
  for (const nextMode of ["empty", "analyzed"] as const) {
    mode = nextMode;
    const preview = await flow.pickSource("folder");
    expect(preview).not.toBeNull();
    expect(preview?.documents.every((doc) => !doc.eligible) ?? false).toBe(true);
    expect(flow.destination()).toBe(before);
    expect(flow.discovering()).toBe(false);
    expect(flow.selectedKey()).toBe(lunaKey);
    expect(discoverCalls).toBe(1);
    const rail = harnessViewOf(flow.discovering(), flow.destination(), flow.selectedKey());
    expect(rail.status).toBe("ready");
    expect(rail.activeHarness).toBe("codex · 零工具结构化");
    expect(rail.activeModel).toBe("openai / gpt-6-luna");
    expect(rail.selector.selectedKey).toBe(lunaKey);
  }
}, 30_000);

test("continuation approval prefers the shared selectedKey over the highest-trust default", async () => {
  const root = database();
  const interrupted = await startInterrupted(root, "interrupt");
  const before = await readStation(interrupted);
  interrupted.dispose();
  const lunaKey = choiceKey({
    entry: "codex",
    tier: "structured_shot",
    target: {
      tier: "structured_shot",
      harness: "codex",
      model: { provider: "openai", modelId: "gpt-6-luna" },
      permissionMode: "denyAll",
    },
  });
  const app = await open("./test-app.tsx", {
    platform: "macos",
    width: 860,
    height: 760,
    storage: { authorityRoot: root, scenario: "harness-multi", selectedKey: lunaKey },
  });
  try {
    await app.waitFor("id:run-continue");
    await app.waitFor("id:rail-harness-trigger");
    expect(app.accessibility("id:rail-harness-trigger")?.label).toContain("openai / gpt-6-luna");
    await app.waitUntil(() => app.storage().selectedKey === lunaKey);
    expect(app.texts()).toContain("codex · 零工具结构化");
    expect(app.texts()).toContain("openai / gpt-6-luna");

    await app.press("id:run-continue");
    await app.waitFor("id:resume-confirm");
    const sentences = app.texts().filter((text) => text.includes("同意后，这"));
    expect(sentences.length).toBe(1);
    expect(sentences[0]).toContain("将通过 codex 以零工具权限模式（denyAll）和模型 openai / gpt-6-luna 读取");
    expect(sentences[0]).toContain("本批原有备注（如有）");
    expect(sentences[0]).not.toContain("first.invalid");

    // Opening continuation approval with a preference still sends nothing by itself.
    const during = await readStation(app);
    expect(during.runs.length).toBe(before.runs.length);
    expect(during.sent).toEqual([]);
    await app.press("id:notice-close");
    await app.waitFor("id:analysis-notice", { state: "gone" });
  } finally {
    app.dispose();
  }
}, 60_000);

function whenSignal(check: () => boolean): Promise<void> {
  if (check()) return Promise.resolve();
  const gate = Promise.withResolvers<void>();
  effect(() => {
    if (check()) gate.resolve();
  });
  return gate.promise;
}

async function definedMind(session: UseClient, name = NAME) {
  const [entry] = await session(async (client) => {
    const info = await client.createMind({ displayName: name });
    await client.saveProfile(info.id, { name, tags: [], description: null, aliases: [] });
    return readMinds(client);
  });
  if (!entry || !entry.definition) throw new Error("Expected a saved definition");
  return { ...entry, definition: entry.definition };
}

async function freshMind(session: UseClient, id: string) {
  const entry = (await session(readMinds)).find((item) => item.id === id);
  if (!entry?.definition) throw new Error("Expected a fresh defined Mind");
  return { ...entry, definition: entry.definition };
}

function frameReplyText(frame: RoleFrameRequest): string {
  const shape = shapeOf(frame);
  const payload = JSON.parse(frame.payload);
  const role = shape === "access" ? "access" : shape === "claims" ? "extractor" :
    shape === "judgments" ? "synthesis" : "reviewer";
  return JSON.stringify(answer({ role, payload: frame.payload, documentId: payload.claims ? "document" : null }, true).value);
}

async function seedRun(
  session: UseClient,
  mindId: string,
  documents: { path: string; bytes: string }[],
  complete: boolean,
): Promise<string> {
  return session(async (client) => {
    const handle: MindHandle = await client.openMind(mindId);
    try {
      const imported = await handle.importDocuments({
        batchId: `batch.${crypto.randomUUID()}`,
        documents: documents.map(({ path, bytes }) => ({ path, bytes })),
      });
      const runId = crypto.randomUUID();
      let step = await handle.startIngest({ runId, import: imported, sourceNote: null });
      for (let i = 0; complete && step.kind !== "finished" && i < 40; i++) {
        const request = step.request;
        if (!request) throw new Error("Expected a role request");
        step = await handle.ingestAnswer({ runId, callId: request.callId, reply: answer(request, false) });
      }
      if (complete && step.kind !== "finished") throw new Error("Expected run to finish");
      return runId;
    } finally {
      handle.close();
    }
  });
}

function previewOf(documents: { path: string; bytes: string }[]): WindowHost["pick"] {
  return async (_source, identify) => {
    const identities = await identify({ documents: documents.map(({ path, bytes }) => ({ path, bytes })) });
    return {
      truncated: false, excluded: [],
      documents: documents.map((doc, index) => {
        const identity = identities[index];
        if (!identity) throw new Error("Missing source identity");
        return {
          ...identity, path: doc.path, text: doc.bytes,
          bytes: new TextEncoder().encode(doc.bytes).length, eligible: true, aliases: [],
        };
      }),
    };
  };
}

test("I-000454 progress read failure blocks fresh starts and retry restores the same interrupted run", async () => {
  const session = createSession(database());
  const mind = await definedMind(session);
  const runId = await seedRun(session, mind.id, [A, B], false);
  let failNextRead = true;
  let starts = 0;
  const pick = previewOf([B]);
  const flaky: UseClient = (work) => session(async (client) => {
    if (failNextRead) {
      failNextRead = false;
      throw new Error("injected authority read failure");
    }
    return work(client);
  });
  const flow = windowFlow(flaky, {
    async discover() { return DESTINATION; },
    pick,
    async start() { starts += 1; throw new Error("must not start while progress is unknown"); },
  }, () => {});
  flow.select(await freshMind(session, mind.id));
  await whenSignal(() => flow.page()?.bar?.kind === "unreadable");
  expect(flow.blocked()).toBe(true);
  flow.dismiss();
  expect(flow.page()?.bar?.kind).toBe("unreadable");

  flow.openImport();
  const picked = await flow.pickSource("folder");
  await flow.settled();
  const choice = flow.destination()?.choices[0];
  if (!picked || !choice) throw new Error("Expected local preview and choice");
  await flow.confirm({ documents: picked.documents, note: null, choice });
  expect(starts).toBe(0);
  flow.closePreview(false);

  flow.retry();
  await whenSignal(() => flow.page()?.bar?.kind === "interrupted");
  expect(flow.page()?.run?.runId).toBe(runId);
  expect(flow.page()?.bar?.actions.map((action) => action.id)).toContain("continue");
  expect((await session(async (client) => {
    const handle = await client.openMind(mind.id);
    try { return await handle.listIngestRuns(); } finally { handle.close(); }
  })).map((run) => run.runId)).toEqual([runId]);
}, 30_000);

test("I-000455 resume failure after the run completed does not recommend unavailable continuation", async () => {
  const session = createSession(database());
  const mind = await definedMind(session);
  await seedRun(session, mind.id, [A], false);
  const flow = windowFlow(session, {
    async discover() { return DESTINATION; },
    async pick() { return null; },
    async start() {
      return {
        prepare: () => Promise.resolve(DESTINATION),
        prompt(frame) {
          return Promise.resolve({
            text: frameReplyText(frame), delivery: "sent" as const, stopReason: "end_turn", frames: [],
          });
        },
        async close() { throw new Error("host close failed after completion"); },
      };
    },
  }, () => {});
  flow.select(await freshMind(session, mind.id));
  await whenSignal(() => flow.page()?.bar?.kind === "interrupted");
  flow.resume();
  await whenSignal(() => !!flow.notice()?.approval);
  flow.approve();
  await whenSignal(() => flow.page()?.bar?.kind === "completed" && !flow.active().has(mind.id));
  for (let i = 0; i < 16; i++) await new Promise<void>((resolve) => queueMicrotask(resolve));
  expect(flow.page()?.bar?.actions.map((action) => action.id)).not.toContain("continue");
  expect(flow.notice()).toBeNull();
}, 30_000);

test("I-000457 opening and closing a local preview keeps the latest launch failure visible", async () => {
  const session = createSession(database());
  const mind = await definedMind(session);
  await seedRun(session, mind.id, [A], true);
  const flow = windowFlow(session, {
    async discover() { return DESTINATION; },
    async pick(source, identify) { return previewOf([B])(source, identify); },
    async start() { throw new Error("fresh launch failed"); },
  }, () => {});
  flow.select(await freshMind(session, mind.id));
  await whenSignal(() => flow.page()?.bar?.kind === "completed");

  flow.openImport();
  const preview = await flow.pickSource("folder");
  await flow.settled();
  const choice = flow.destination()?.choices[0];
  if (!preview || !choice) throw new Error("Expected preview and destination");
  await flow.confirm({ documents: preview.documents, note: "new-note", choice });
  expect(flow.notice()?.sentence).toBe("未能开始分析，请重新导入材料。");

  flow.openImport();
  await flow.pickSource("zip");
  flow.closePreview(false);
  expect(flow.notice()?.sentence).toBe("未能开始分析，请重新导入材料。");
  expect(flow.notice()?.approval).toBeUndefined();
  expect(flow.blocked()).toBe(false);

  flow.closePreview(false);
  expect(flow.notice()).toBeNull();
}, 30_000);

test("I-000459 a delayed renewal for A cannot surface over preview B after B is closed", async () => {
  const session = createSession(database());
  const mind = await definedMind(session);
  let pickCalls = 0;
  let discoverCalls = 0;
  const pendingA = Promise.withResolvers<WindowDiscovery>();
  const flow = windowFlow(session, {
    async discover() {
      discoverCalls += 1;
      if (discoverCalls === 3) return pendingA.promise;
      return DESTINATION;
    },
    async pick(source, identify) {
      pickCalls += 1;
      return previewOf(pickCalls === 1 ? [A] : [B])(source, identify);
    },
    async start() {
      throw new DestinationChanged("DESTINATION_CHANGED", "A destination moved");
    },
  }, () => {});
  flow.select(mind);
  await whenSignal(() => flow.page() !== null);

  flow.openImport();
  const previewA = await flow.pickSource("folder");
  await flow.settled();
  const choiceA = flow.destination()?.choices[0];
  if (!previewA || !choiceA) throw new Error("Expected batch A preview");
  const confirmA = flow.confirm({ documents: previewA.documents, note: "A-note", choice: choiceA });
  await whenSignal(() => flow.notice()?.sentence === "正在确认分析去向…");
  expect(discoverCalls).toBe(3);

  flow.openImport();
  const previewB = await flow.pickSource("zip");
  await flow.settled();
  expect(previewB?.documents[0]?.path).toBe(B.path);
  flow.closePreview(false);
  pendingA.resolve(DESTINATION);
  await confirmA;
  await new Promise<void>((resolve) => queueMicrotask(() => queueMicrotask(() => queueMicrotask(() => resolve()))));

  expect(flow.notice()).toBeNull();
  expect(flow.notice()?.approval).toBeUndefined();
}, 30_000);

async function seedSentUncertain(onResume: "start-throw" | "prepare-refusal" | "prepare-unknown" | "hub-preflight") {
  const session = createSession(database());
  const mind = await definedMind(session);
  let startCalls = 0;
  const flow = windowFlow(session, {
    async discover() { return DESTINATION; },
    async pick(source, identify) { return previewOf([A, B])(source, identify); },
    async start() {
      startCalls += 1;
      if (startCalls === 1) {
        return {
          prepare: () => Promise.resolve(DESTINATION),
          async prompt(frame: RoleFrameRequest, _id?: string, onWritten?: () => void) {
            onWritten?.();
            if (shapeOf(frame) === "access" && JSON.parse(frame.payload).document_head.includes("备忘")) {
              throw new Error("answer lost after write");
            }
            return { text: frameReplyText(frame), delivery: "sent" as const, stopReason: "end_turn", frames: [] };
          },
          close() {},
        };
      }
      if (onResume === "start-throw") throw new Error("resume host start failed before preflight");
      if (onResume === "prepare-refusal") {
        return {
          prepare: async () => { throw new HubRefusal("HOST_AUTH_UNAVAILABLE", "auth unavailable"); },
          async prompt() { throw new Error("preflight must stop before prompt"); },
          close() {},
        };
      }
      if (onResume === "prepare-unknown") {
        return {
          prepare: async () => { throw new HubRefusal("PRELUDE_MODEL_LIST_NOT_PINNED", "ambiguous model"); },
          async prompt() { throw new Error("preflight must stop before prompt"); },
          close() {},
        };
      }
      return {
        prepare: () => Promise.resolve(DESTINATION),
        async prompt(frame: RoleFrameRequest) {
          const raw: RawSession = {
            async turn(): Promise<never> { throw new HubRefusal("HOST_AUTH_UNAVAILABLE", "preflight auth refused"); },
            async cancel() {},
            async close() {
              return {
                reason: "shutdown", leaderExit: "gone", treeExit: "gone", survivors: 0,
                abort: "not_requested", cleanup: "done", escalatedToKill: false, class: "reclaimed",
              };
            },
          };
          const sessionHost = new HubSession(raw, "pure_reasoning");
          try {
            const result = await sessionHost.turn({
              instructions: frame.systemPrompt, prompt: frame.payload,
              outputSchema: frame.outputSchema, consent: DESTINATION,
            });
            return {
              text: result.text, delivery: result.delivery, stopReason: result.stopReason, frames: result.frames,
            };
          } finally {
            await sessionHost.close();
          }
        },
        close() {},
      };
    },
  }, () => {});
  flow.select(mind);
  await whenSignal(() => flow.page() !== null);
  flow.openImport();
  const preview = await flow.pickSource("folder");
  await flow.settled();
  const choice = flow.destination()?.choices[0];
  if (!preview || !choice) throw new Error("Expected seed batch");
  await flow.confirm({ documents: preview.documents, note: null, choice });
  expect(flow.page()?.bar?.kind).toBe("interrupted");
  expect(flow.page()?.bar?.uncertain.join(" ")).toContain("已经发出");
  return { flow, mind };
}

test("I-000460 refusal or failed resume after an earlier send never infers sent from stale uncertainty", async () => {
  const seeded = await seedSentUncertain("start-throw");
  const { flow } = seeded;
  flow.resume();
  await whenSignal(() => !!flow.notice()?.approval);
  flow.approve();
  await whenSignal(() => flow.notice()?.sentence === "未能继续分析，请再试一次。");
  expect(flow.page()?.bar?.uncertain.join(" ")).toContain("结果还不确定");
  expect(flow.page()?.bar?.uncertain.join(" ")).not.toContain("已经发出");
  expect(flow.page()?.bar?.uncertain.join(" ")).not.toContain("没有发出");
}, 30_000);

test("I-000462 final preflight failures after a prior send are never labelled sent in window and protocol cases", async () => {
  for (const mode of ["prepare-refusal", "prepare-unknown", "hub-preflight"] as const) {
    const seeded = await seedSentUncertain(mode);
    const { flow } = seeded;
    flow.resume();
    await whenSignal(() => !!flow.notice()?.approval);
    flow.approve();
    await whenSignal(() => flow.notice() !== null && flow.page()?.bar?.kind === "interrupted" && !flow.active().has(seeded.mind.id));
    const barText = flow.page()?.bar?.uncertain.join(" ") ?? "";
    expect(barText).not.toContain("已经发出");
    if (mode !== "hub-preflight") expect(barText).toContain("这次请求没有发出");
    expect(flow.notice()?.sentence).toContain("这次请求没有发出");
    expect(flow.notice()?.sentence).not.toContain("没有发送任何内容");
  }
}, 30_000);

test("discovery propagates sanitized failureReason categories without leaking raw details", async () => {
  const session = createSession(database());
  const [station] = await session(async (client) => {
    const info = await client.createMind({ displayName: NAME });
    await client.saveProfile(info.id, { name: NAME, tags: [], aliases: [], description: null });
    return readMinds(client);
  });
  if (!station.definition) throw new Error("Expected a definition");
  let reported: { failure: string; failureReason?: unknown } = {
    failure: "PROBE_FAILED",
    failureReason: "probe_timeout",
  };
  const flow = windowFlow(session, {
    async discover() {
      return { choices: [], ...(reported as { failure: string; failureReason?: never }) };
    },
    async pick() {
      return null;
    },
  }, () => {});
  flow.select({ ...station, definition: station.definition });
  await flow.startHarnessDiscovery();
  expect(flow.destination()).toEqual({
    choices: [],
    failure: "PROBE_FAILED",
    failureReason: "probe_timeout",
  });
  const view = harnessViewOf(false, flow.destination(), null);
  expect(view.status).toBe("unavailable");
  expect(view.sentence).toContain("超时");
  expect(view.sentence).not.toContain("probe_timeout");
  expect(view.sentence).not.toContain("PROBE_FAILED");

  reported = { failure: "PROBE_FAILED", failureReason: "/Users/private?token=secret" };
  await flow.refreshHarnessDiscovery();
  expect(flow.destination()).toEqual({ choices: [], failure: "PROBE_FAILED" });
  expect(JSON.stringify(flow.destination())).not.toContain("private");
  expect(JSON.stringify(harnessViewOf(false, flow.destination(), null))).not.toContain("private");
});
