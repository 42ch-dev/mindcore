// Mounted coverage for the one-trigger harness UX: a clean Creation canvas, the compact
// rail trigger on wide and narrow windows, the single settings dialog with conditional
// switchers and 重新检测, shared selection and Storage persistence, keyboard and unclipped
// layout, import-sheet consent collapsed by default, and fail-closed sanitized states.
import { expect, open, test, type App, type LayoutTreeNode } from "nsh/test";
import {
  ANALYZED_SENTENCE,
  DISCOVERING_SENTENCE,
  EMPTY_SENTENCE,
  choiceKey,
  type ConsentChoice,
  type SelectorModel,
} from "./consent";
import { HARNESS_AUTH_MISSING, HARNESS_UNAVAILABLE } from "./harness";
import { harnessCatalog, harnessIconOrFallback, harnessMeta } from "../reasoning/hub";
import { A } from "./station.fixture";

const NAME = "白湖科考站";

const PURE = {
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
};
const CODEX_DEFAULT = {
  entry: "codex",
  tier: "structured_shot" as const,
  target: {
    tier: "structured_shot" as const,
    harness: "codex",
    model: null,
    permissionMode: "denyAll" as const,
  },
};
const CODEX_LUNA = {
  entry: "codex",
  tier: "structured_shot" as const,
  target: {
    tier: "structured_shot" as const,
    harness: "codex",
    model: { provider: "openai", modelId: "gpt-6-luna" },
    permissionMode: "denyAll" as const,
  },
};
const PURE_KEY = choiceKey(PURE);
const DEFAULT_KEY = choiceKey(CODEX_DEFAULT);
const LUNA_KEY = choiceKey(CODEX_LUNA);

function database() {
  return `.nsh/mind-viewer-test-${Date.now()}-${crypto.randomUUID()}`;
}

async function launch(scenario: string, options: { width?: number; height?: number; selectedKey?: string } = {}) {
  const authorityRoot = database();
  const storage: Record<string, string> = { authorityRoot, scenario };
  if (options.selectedKey !== undefined) storage.selectedKey = options.selectedKey;
  return open("./test-app.tsx", {
    platform: "macos",
    width: options.width ?? 860,
    height: options.height ?? 760,
    storage,
  });
}

async function createMind(app: App) {
  await app.waitFor("id:create-submit");
  await app.type("label:名称", NAME);
  await app.press("id:create-submit");
  await app.waitFor("id:family-empty");
}

async function selectFolder(app: App) {
  await app.press("id:open-import");
  await app.waitFor("id:pick-folder");
  await app.press("id:pick-folder");
  await app.waitFor("id:consent-sentence");
}

function expectUnclipped(app: App, id: string, width: number) {
  const frame = app.layout(`id:${id}`);
  expect(frame).not.toBeNull();
  if (!frame) throw new Error(`missing layout for ${id}`);
  expect(frame.clipped).toBe(false);
  expect(frame.x).toBeGreaterThanOrEqual(0);
  expect(frame.x + frame.width).toBeLessThanOrEqual(width);
}

function expectDecorative(app: App, id: string) {
  const node = app.accessibility(`id:${id}`);
  expect(node === null || (node.role !== "button" && (node.label ?? "") === "")).toBe(true);
}

function scrollContaining(app: App, testID: string): LayoutTreeNode | null {
  const contains = (node: LayoutTreeNode): boolean =>
    node.testID === testID || node.children.some(contains);
  const walk = (nodes: LayoutTreeNode[]): LayoutTreeNode | null => {
    for (const node of nodes) {
      if (node.type === "scroll" && contains(node)) return node;
      const nested = walk(node.children);
      if (nested) return nested;
    }
    return null;
  };
  return walk(app.layoutTree());
}

function expectHintShown(app: App, field: "loginHint" | "installHint") {
  const entries = harnessCatalog().filter((entry) => (entry[field] ?? "").trim().length > 0);
  expect(entries.length).toBeGreaterThan(0);
  const texts = app.texts();
  expect(entries.some((entry) => {
    const hint = (entry[field] ?? "").trim();
    return texts.some((text) => text.includes(hint));
  })).toBe(true);
}

async function expandCatalog(app: App, field: "loginHint" | "installHint") {
  const entries = harnessCatalog().filter((entry) => (entry[field] ?? "").trim().length > 0);
  expect(entries.length).toBeGreaterThan(3);
  expect(app.count("id:harness-catalog-toggle")).toBe(1);
  const toggle = () => app.accessibility("id:harness-catalog-toggle");
  expect(toggle()?.role).toBe("button");
  expect(toggle()?.expanded).toBe(false);
  const fourth = entries[3];
  const otherText = entries
    .filter((entry) => entry.id !== fourth.id)
    .flatMap((entry) => [entry.shortName, entry.loginHint ?? "", entry.installHint ?? ""])
    .join("\n");
  const candidates = [(fourth[field] ?? "").trim(), fourth.shortName.trim()]
    .filter((text) => text.length > 0);
  const needle = candidates.find((text) => !otherText.includes(text)) ?? candidates[0];
  expect(needle.length).toBeGreaterThan(0);
  const showsNeedle = () => app.texts().some((text) => text.includes(needle));
  expect(showsNeedle()).toBe(false);
  await app.press("id:harness-catalog-toggle");
  await app.waitUntil(() => toggle()?.expanded === true);
  const fourthHint = (fourth[field] ?? "").trim();
  expect(app.texts().some((text) => text.includes(fourth.shortName))).toBe(true);
  expect(app.texts().some((text) => text.includes(fourthHint))).toBe(true);
  expect(showsNeedle()).toBe(true);
  await app.press("id:harness-catalog-toggle");
  await app.waitUntil(() => toggle()?.expanded === false);
  expect(showsNeedle()).toBe(false);
  // Leave the catalog open for callers that assert expanded-only content.
  await app.press("id:harness-catalog-toggle");
  await app.waitUntil(() => toggle()?.expanded === true);
}
async function chooseModelInDialog(app: App, query: string, expectedTitle: string) {
  await app.press("id:model-picker-input");
  await app.waitUntil(() => app.count("role:option") > 0);
  await app.type("id:model-picker-input", query);
  await app.keyboard.press("enter");
  await app.waitUntil(() =>
    app.value("id:model-picker-input") === expectedTitle && app.count("role:option") === 0,
  );
}

interface Station {
  production: { documentCount: number };
  runs: unknown[];
  sent: unknown[];
}

async function readStation(app: App): Promise<Station> {
  const key = crypto.randomUUID();
  await app.host.send("read-station", key);
  await app.waitUntil(() => !!app.storage()[key]);
  return JSON.parse(app.storage()[key]);
}

test("startup discovery shows one bottom rail trigger and no Creation panel for a single-model target", async () => {
  const app = await launch("harness-single");
  try {
    await app.waitFor("id:rail-harness-trigger");
    expect(app.accessibility("id:rail-harness-trigger")?.label).toBe(
      "分析工具与模型：omp · 纯推理 · loopback / synthetic-model",
    );
    expect(app.texts()).toContain("omp · 纯推理");
    expect(app.texts()).toContain("loopback / synthetic-model");
    const triggerHarness = app.layout("id:rail-harness-trigger-text");
    const triggerModel = app.layout("id:rail-harness-trigger-model");
    if (!triggerHarness || !triggerModel) throw new Error("missing two-line trigger layout");
    expect(triggerHarness.clipped).toBe(false);
    expect(triggerModel.clipped).toBe(false);
    expect(triggerModel.y).toBeGreaterThanOrEqual(triggerHarness.y + triggerHarness.height - 1);
    // No permanent dropdowns, no permanent 重新检测 and no duplicate onboarding panel.
    expect(app.shows("id:onboarding-harness")).toBe(false);
    expect(app.shows("id:onboarding-harness-select")).toBe(false);
    expect(app.shows("id:onboarding-model-select")).toBe(false);
    expect(app.shows("id:rail-harness-select")).toBe(false);
    expect(app.shows("id:rail-harness-refresh")).toBe(false);
    expect(app.shows("id:harness-dialog")).toBe(false);

    // The wide-window Mind list flexes so the trigger rests at the bottom of the Rail.
    const list = app.layout("id:rail-list");
    const trigger = app.layout("id:rail-harness-trigger");
    expect(list).not.toBeNull();
    expect(trigger).not.toBeNull();
    if (!list || !trigger) throw new Error("missing rail layout");
    expect(list.y + list.height).toBeLessThanOrEqual(trigger.y);
    expect(trigger.y + trigger.height).toBeGreaterThan(700);
    expect(trigger.clipped).toBe(false);

    await app.waitUntil(() => app.storage().selectedKey === PURE_KEY);
    await createMind(app);
    expect(app.shows("id:onboarding-harness")).toBe(false);
    const station = await readStation(app);
    expect(station.runs).toEqual([]);
    expect(station.sent).toEqual([]);
    expect(station.production.documentCount).toBe(0);
  } finally {
    app.dispose();
  }
}, 30_000);

test("rail trigger opens the one settings dialog; ModelPicker and selection stay shared with Consent", async () => {
  const app = await launch("harness-multi");
  try {
    await app.waitFor("id:rail-harness-trigger");
    // Clean Creation canvas: zero dropdowns until the rail dialog is opened.
    expect(app.shows("id:onboarding-harness")).toBe(false);
    expect(app.shows("id:rail-harness-select")).toBe(false);
    expect(app.shows("id:model-picker-input")).toBe(false);

    await app.press("id:rail-harness-trigger");
    await app.waitFor("id:harness-dialog");
    expect(app.count("id:harness-dialog")).toBe(1);
    expect(app.texts()).toContain("分析工具与模型");
    expect(app.shows("id:rail-harness-select")).toBe(true);
    // omp offers one model in this offer, so ModelPicker stays hidden while 分析工具 stays.
    expect(app.shows("id:model-picker-input")).toBe(false);
    expect(app.shows("id:dialog-single-collapsed")).toBe(false);
    expect(app.texts()).toContain("主机 first.invalid · 协议 openai-completions");
    expect(app.shows("id:rail-harness-refresh")).toBe(true);

    // Dialog switches harness then model via ModelPicker; Rail trigger and Storage follow.
    await app.press("id:rail-harness-select");
    await app.press("text:codex · 零工具结构化");
    await app.waitFor("id:model-picker-input");
    await app.waitUntil(() => app.storage().selectedKey === DEFAULT_KEY);
    expect(app.texts()).toContain("权限 denyAll · 上游由 codex 配置管理");
    await chooseModelInDialog(app, "luna", "openai / gpt-6-luna");
    await app.waitUntil(() => app.storage().selectedKey === LUNA_KEY);
    expect(app.shows("id:harness-dialog")).toBe(true);
    expect(app.layout("id:rail-model-active")?.clipped).toBe(false);

    // Switching back to the single-model omp hides ModelPicker again.
    await app.press("id:rail-harness-select");
    await app.press("text:omp · 纯推理");
    await app.waitUntil(() => app.storage().selectedKey === PURE_KEY);
    expect(app.shows("id:model-picker-input")).toBe(false);

    await app.press("id:rail-harness-select");
    await app.press("text:codex · 零工具结构化");
    await app.waitFor("id:model-picker-input");
    await chooseModelInDialog(app, "luna", "openai / gpt-6-luna");
    await app.waitUntil(() => app.storage().selectedKey === LUNA_KEY);
    await app.press("id:rail-harness-refresh");
    await app.press("id:harness-dialog-close");
    await app.waitFor("id:harness-dialog", { state: "gone" });
    expect(app.shows("id:model-picker-input")).toBe(false);
    expect(app.shows("id:rail-harness-select")).toBe(false);
    expect(app.accessibility("id:rail-harness-trigger")?.label).toBe(
      "分析工具与模型：codex · 零工具结构化 · openai / gpt-6-luna",
    );

    await createMind(app);
    await selectFolder(app);
    await app.waitUntil(() => !app.texts().includes(DISCOVERING_SENTENCE));
    const sentences = app.texts().filter((text) => text.includes("同意后，这"));
    expect(sentences.length).toBe(1);
    expect(sentences[0]).toContain("将通过 codex 以零工具权限模式（denyAll）和模型 openai / gpt-6-luna 读取");
    expect(sentences[0]).not.toContain("first.invalid");

    // Consent never mounts inline pickers; 更改分析工具 opens the same single dialog above ImportSheet.
    expect(app.shows("id:consent-selector")).toBe(false);
    expect(app.shows("id:harness-select")).toBe(false);
    expect(app.shows("id:model-select")).toBe(false);
    expect(app.shows("id:consent-change-harness")).toBe(true);
    expect(app.shows("id:consent-target-row")).toBe(true);
    await app.press("id:consent-change-harness");
    await app.waitFor("id:harness-dialog");
    expect(app.count("id:harness-dialog")).toBe(1);
    expect(app.shows("id:consent-selector")).toBe(false);
    expect(app.shows("id:model-picker-input")).toBe(true);
    expect(app.shows("id:import-sheet")).toBe(true);

    await chooseModelInDialog(app, "默认模型", "默认模型");
    await app.waitUntil(() => app.storage().selectedKey === DEFAULT_KEY);
    const updated = app.texts().filter((text) => text.includes("同意后，这"));
    expect(updated.length).toBe(1);
    expect(updated[0]).toContain("模型 codex 的默认模型");
    expect(app.accessibility("id:rail-harness-trigger")?.label).toContain("默认模型");

    // Closing the dialog returns to ImportSheet; Esc closes only the dialog layer too.
    await app.press("id:harness-dialog-close");
    await app.waitFor("id:harness-dialog", { state: "gone" });
    expect(app.shows("id:import-sheet")).toBe(true);
    await app.press("id:consent-change-harness");
    await app.waitFor("id:harness-dialog");
    await app.press("id:rail-harness-select");
    await app.press("text:omp · 纯推理");
    await app.waitUntil(() => app.storage().selectedKey === PURE_KEY);
    expect(app.shows("id:rail-harness-select")).toBe(true);
    expect(app.shows("id:model-picker-input")).toBe(false);
    expect(app.shows("id:consent-selector")).toBe(false);
    await app.keyboard.press("escape");
    await app.waitFor("id:harness-dialog", { state: "gone" });
    expect(app.shows("id:import-sheet")).toBe(true);
    await app.press("id:sheet-close");
    await app.waitFor("id:sheet-close", { state: "gone" });

    const station = await readStation(app);
    expect(station.runs).toEqual([]);
    expect(station.sent).toEqual([]);
    expect(station.production.documentCount).toBe(0);
  } finally {
    app.dispose();
  }
}, 60_000);

test("a persisted key is restored and a stale key falls back to the highest-trust default", async () => {
  const restored = await launch("harness-multi", { selectedKey: LUNA_KEY });
  try {
    await restored.waitFor("id:rail-harness-trigger");
    expect(restored.texts()).toContain("codex · 零工具结构化");
    expect(restored.texts()).toContain("openai / gpt-6-luna");
    expect(restored.storage().selectedKey).toBe(LUNA_KEY);
  } finally {
    restored.dispose();
  }
  const stale = await launch("harness-multi", {
    selectedKey: JSON.stringify(["structured_shot", "gone", "gone", null, null, "denyAll"]),
  });
  try {
    await stale.waitFor("id:rail-harness-trigger");
    expect(stale.texts()).toContain("omp · 纯推理");
    expect(stale.texts()).toContain("loopback / synthetic-model");
    await stale.waitUntil(() => stale.storage().selectedKey === PURE_KEY);
  } finally {
    stale.dispose();
  }
}, 30_000);

test("unavailable harness states show one quiet Creation notice and keep 重新检测 inside the dialog", async () => {
  const auth = await launch("harness-auth");
  try {
    await auth.waitFor("id:onboarding-harness-unavailable");
    await auth.waitFor("id:rail-harness-trigger");
    const text = auth.texts().join(" ");
    expect(auth.texts()).toContain(HARNESS_AUTH_MISSING);
    expect(text).not.toContain("HOST_AUTH_UNAVAILABLE");
    expect(text).not.toContain("/private");
    expect(auth.shows("id:rail-harness-refresh")).toBe(false);
    expect(auth.shows("id:onboarding-harness-open")).toBe(true);

    await auth.press("id:onboarding-harness-open");
    await auth.waitFor("id:harness-dialog");
    expect(auth.count("id:harness-dialog")).toBe(1);
    expect(auth.shows("id:rail-harness-unavailable")).toBe(true);
    expect(auth.texts()).toContain("本机 harness 的认证当前不可用，这次请求没有发出。请完成登录后重新检测。");
    expect(auth.texts()).toContain("已隐藏本地路径、密钥与不可用模型列表。");
    expect(auth.shows("id:rail-harness-refresh")).toBe(true);
    expect(auth.shows("id:rail-harness-select")).toBe(false);
    expect(auth.shows("id:model-picker-input")).toBe(false);
    await auth.press("id:harness-dialog-close");
    await auth.waitFor("id:harness-dialog", { state: "gone" });
    expect(auth.shows("id:onboarding-harness-unavailable")).toBe(true);
    expect(auth.storage().selectedKey).toBe(undefined);
  } finally {
    auth.dispose();
  }
  const unavailable = await launch("harness-unavailable");
  try {
    await unavailable.waitFor("id:onboarding-harness-unavailable");
    const text = unavailable.texts().join(" ");
    expect(unavailable.texts()).toContain(HARNESS_UNAVAILABLE);
    expect(text).not.toContain("REFUSED");
    expect(text).not.toContain("/private");
    expect(text).not.toContain("token=");
    expect(text).not.toContain("secret");
    expect(unavailable.shows("id:onboarding-harness-select")).toBe(false);
  } finally {
    unavailable.dispose();
  }
}, 30_000);

test("重新检测 inside the settings dialog refreshes offered harnesses and recovers from auth-missing", async () => {
  const refreshed = await launch("harness-refresh");
  try {
    await refreshed.waitFor("id:rail-harness-trigger");
    await refreshed.press("id:rail-harness-trigger");
    await refreshed.waitFor("id:harness-dialog");
    expect(refreshed.shows("id:rail-harness-select")).toBe(false);
    await refreshed.press("id:rail-harness-refresh");
    await refreshed.waitFor("id:rail-harness-select");
    await refreshed.waitFor("id:rail-harness-active");
    expect(refreshed.texts()).toContain("omp · 纯推理");
    expect(refreshed.shows("id:model-picker-input")).toBe(false);
  } finally {
    refreshed.dispose();
  }
  const recovered = await launch("harness-recover");
  try {
    await recovered.waitFor("id:onboarding-harness-unavailable");
    expect(recovered.texts()).toContain(HARNESS_AUTH_MISSING);
    await recovered.press("id:onboarding-harness-open");
    await recovered.waitFor("id:harness-dialog");
    await recovered.press("id:rail-harness-refresh");
    await recovered.waitFor("id:rail-harness-active");
    expect(recovered.texts()).toContain("omp · 纯推理");
    expect(recovered.shows("id:rail-harness-select")).toBe(true);
    await recovered.waitUntil(() => recovered.storage().selectedKey === PURE_KEY);
  } finally {
    recovered.dispose();
  }
}, 30_000);

test("keyboard reaches the rail trigger from Creation and operates its settings dialog", async () => {
  const app = await launch("harness-refresh");
  try {
    await app.waitFor("id:rail-harness-trigger");
    await app.waitFor("id:name");
    await app.type("id:name", NAME);
    await app.keyboard.press("shift+tab");
    await app.keyboard.press("enter");
    await app.waitFor("id:harness-dialog");
    expect(app.shows("id:rail-harness-select")).toBe(false);
    expect(app.shows("id:rail-harness-refresh")).toBe(true);
    await app.keyboard.press("escape");
    await app.waitFor("id:harness-dialog", { state: "gone" });
  } finally {
    app.dispose();
  }
}, 30_000);

test("360x680 keeps the compact trigger and dialog controls unclipped and keyboard operable", async () => {
  const app = await launch("harness-multi", { width: 360, height: 680 });
  try {
    await app.waitFor("id:rail-harness-trigger");
    expect(app.texts()).toContain("omp · 纯推理");
    expect(app.texts()).toContain("loopback / synthetic-model");
    expect(app.accessibility("id:rail-harness-trigger")?.label).toBe(
      "分析工具与模型：omp · 纯推理 · loopback / synthetic-model",
    );
    expect(app.shows("id:onboarding-harness-select")).toBe(false);
    expect(app.shows("id:rail-harness-select")).toBe(false);
    for (const id of ["rail-harness-trigger", "rail-harness-trigger-text", "rail-harness-trigger-model"]) {
      const frame = app.layout(`id:${id}`);
      expect(frame?.clipped).toBe(false);
      expect(frame !== null && frame.x >= 0 && frame.x + frame.width <= 360).toBe(true);
    }

    // Keyboard reaches the compact trigger from 名称 and opens the dialog.
    await app.waitFor("id:name");
    await app.type("id:name", NAME);
    await app.keyboard.press("shift+tab");
    await app.keyboard.press("enter");
    await app.waitFor("id:harness-dialog");
    await app.waitFor("id:rail-harness-active");
    for (const id of ["rail-harness-select", "rail-harness-refresh", "rail-harness-active", "rail-model-active", "harness-dialog-close"]) {
      expect(app.layout(`id:${id}`)?.clipped).toBe(false);
    }
    await app.press("id:rail-harness-select");
    await app.press("text:codex · 零工具结构化");
    await app.waitFor("id:model-picker-input");
    await chooseModelInDialog(app, "luna", "openai / gpt-6-luna");
    await app.waitUntil(() => app.storage().selectedKey === LUNA_KEY);
    await app.press("id:harness-dialog-close");
    await app.waitFor("id:harness-dialog", { state: "gone" });
    await app.waitFor("id:rail-harness-trigger");
    for (const id of ["rail-harness-trigger", "rail-harness-trigger-text", "rail-harness-trigger-model"]) {
      const frame = app.layout(`id:${id}`);
      expect(frame?.clipped).toBe(false);
      expect(frame !== null && frame.x >= 0 && frame.x + frame.width <= 360).toBe(true);
    }
    expect(app.texts()).toContain("codex · 零工具结构化");
    expect(app.texts()).toContain("openai / gpt-6-luna");
    expect(app.accessibility("id:rail-harness-trigger")?.label).toBe(
      "分析工具与模型：codex · 零工具结构化 · openai / gpt-6-luna",
    );

    await app.press("id:rail-harness-trigger");
    await app.waitFor("id:harness-dialog");
    await app.keyboard.press("escape");
    await app.waitFor("id:harness-dialog", { state: "gone" });
  } finally {
    app.dispose();
  }
}, 60_000);

test("pickSource shows the local preview immediately while the harness check is still discovering", async () => {
  const app = await launch("harness-slow");
  try {
    await app.waitFor("id:rail-harness-trigger");
    expect(app.texts()).toContain(DISCOVERING_SENTENCE);
    expect(app.shows("id:onboarding-harness")).toBe(false);
    await createMind(app);
    await app.press("id:open-import");
    await app.waitFor("id:pick-folder");
    await app.press("id:pick-folder");
    await app.waitFor("id:consent-sentence");
    await app.waitFor("text:" + A.path);
    expect(app.texts()).toContain(DISCOVERING_SENTENCE);
    expect(app.shows("id:consent-confirm")).toBe(false);
    expect(app.shows("id:sheet-busy")).toBe(false);
    expect(app.storage().selectedKey).toBe(undefined);

    await app.host.send("release-discovery", true);
    await app.waitFor("id:consent-confirm");
    await app.waitUntil(() => !app.texts().includes(DISCOVERING_SENTENCE));
    const sentences = app.texts().filter((text) => text.includes("同意后，这"));
    expect(sentences.length).toBe(1);
    expect(sentences[0]).toContain("first.invalid 上的 loopback / synthetic-model");
    await app.waitUntil(() => app.storage().selectedKey === PURE_KEY);
  } finally {
    app.dispose();
  }
}, 60_000);

test("empty and analyzed picks report locally in the sheet while the Rail keeps the active harness and model", async () => {
  for (const [scenario, expected] of [
    ["harness-empty-pick", EMPTY_SENTENCE],
    ["harness-analyzed-pick", ANALYZED_SENTENCE],
  ] as const) {
    const app = await launch(scenario);
    try {
      await app.waitFor("id:rail-harness-trigger");
      await app.press("id:rail-harness-trigger");
      await app.waitFor("id:harness-dialog");
      await app.press("id:rail-harness-select");
      await app.press("text:codex · 零工具结构化");
      await app.waitFor("id:model-picker-input");
      await chooseModelInDialog(app, "luna", "openai / gpt-6-luna");
      await app.waitUntil(() => app.storage().selectedKey === LUNA_KEY);
      await app.press("id:harness-dialog-close");
      await app.waitFor("id:harness-dialog", { state: "gone" });

      await createMind(app);
      expect(app.shows("id:rail-harness-trigger")).toBe(true);
      await app.press("id:open-import");
      await app.waitFor("id:pick-folder");
      await app.press("id:pick-folder");
      await app.waitUntil(() => app.texts().includes(expected));

      expect(app.shows("id:consent-confirm")).toBe(false);
      expect(app.shows("id:rail-harness-unavailable")).toBe(false);
      expect(app.accessibility("id:rail-harness-trigger")?.label).toContain("openai / gpt-6-luna");
      expect(app.texts()).not.toContain(HARNESS_UNAVAILABLE);
      expect(app.storage().selectedKey).toBe(LUNA_KEY);

      await app.press("id:sheet-close");
      await app.waitFor("id:sheet-close", { state: "gone" });
      expect(app.accessibility("id:rail-harness-trigger")?.label).toContain("openai / gpt-6-luna");
    } finally {
      app.dispose();
    }
  }
}, 60_000);

function pickerModels(): SelectorModel[] {
  const pureModel = (
    key: string, provider: string, modelId: string, host: string, api = "openai-completions",
  ): SelectorModel => ({
    key, label: `${provider} / ${modelId}`, provider, modelId,
    tier: "pure_reasoning", harness: "omp", sub: `${host} · ${api}`,
  });
  return [
    pureModel("k-haiku", "amazon-bedrock", "anthropic.claude-haiku-4-5", "白湖工作站", "bedrock-converse"),
    pureModel("k-sonnet", "amazon-bedrock", "anthropic.claude-sonnet-4-6", "白湖工作站", "bedrock-converse"),
    pureModel("k-luna", "openai", "gpt-6-luna", "另一台工作站"),
    pureModel("k-pro", "openai", "gpt-6-pro", "另一台工作站"),
    pureModel("k-deepseek", "deepseek", "deepseek-v4-flash", "本地推理机"),
    {
      key: "k-default", label: "默认模型", provider: null, modelId: "默认模型",
      tier: "structured_shot", harness: "codex", sub: "由 codex 本地配置决定",
    },
  ];
}

function launchModelPicker(
  models: SelectorModel[],
  options: { initialKey?: string | null; width?: number; height?: number; narrow?: boolean } = {},
) {
  return open("./model-picker.fixture.tsx", {
    platform: "macos",
    width: options.width ?? 860,
    height: options.height ?? 760,
    host: {
      params: {
        models: models.map((model) => ({ ...model })),
        initialKey: options.initialKey ?? models[0]?.key ?? null,
        ...(options.narrow === undefined ? {} : { narrow: options.narrow }),
      },
    },
  });
}

/** Returns the frame of the open ModelPicker popup's list scroll viewport. */
function openListPopupBox(app: App): LayoutTreeNode["frame"] | null {
  const hasOption = (node: LayoutTreeNode): boolean =>
    node.testID === "mp-option-0" || node.children.some(hasOption);
  const findScroll = (nodes: LayoutTreeNode[]): LayoutTreeNode["frame"] | null => {
    for (const node of nodes) {
      if (node.type === "scroll" && hasOption(node)) return node.frame;
      const nested = findScroll(node.children);
      if (nested) return nested;
    }
    return null;
  };
  return findScroll(app.layoutTree());
}

test("ModelPicker opens with group headers under filterable=false and top chips, filters by query and chip, and clears", async () => {
  const app = await launchModelPicker(pickerModels(), { initialKey: "k-luna" });
  try {
    await app.waitFor("id:mp-input");
    expect(app.value("id:mp-input")).toBe("openai / gpt-6-luna");
    // External chips stay mounted with the list closed; option rows belong to the popup.
    expect(app.shows("id:mp-chips")).toBe(true);
    expect(app.count("role:option")).toBe(0);
    expect(app.texts().some((t) => t.includes("（如") || t.includes("（例如"))).toBe(false);

    await app.press("id:mp-input");
    await app.waitUntil(() => app.count("role:option") > 0);
    const texts = app.texts();
    // Exact provider titles are SelectItem group headers (chips read "<provider> <count>").
    for (const header of ["amazon-bedrock", "openai", "deepseek", "其他"]) {
      expect(texts).toContain(header);
    }
    expect(texts).toContain("白湖工作站 · bedrock-converse");
    expect(texts).toContain("由 codex 本地配置决定");
    const inputLayout = app.layout("id:mp-input");
    const chipsLayout = app.layout("id:mp-chips");
    if (!inputLayout || !chipsLayout) throw new Error("missing input/chips layout");
    expect(chipsLayout.y).toBeGreaterThanOrEqual(inputLayout.y + inputLayout.height - 1);

    // Multi-token query filters across provider and modelId and updates chip counts.
    await app.type("id:mp-input", "bedrock haiku");
    await app.waitUntil(() => !app.shows("text:anthropic.claude-sonnet-4-6"));
    expect(app.shows("text:anthropic.claude-haiku-4-5")).toBe(true);
    expect(app.texts()).toContain("全部 1");
    expect(app.texts()).toContain("amazon-bedrock 1");

    // The open popup floats over the in-flow chip row; Tab closes it on focus-loss while
    // keeping query and chip so the external clear and chips take pointer presses.
    await app.keyboard.press("tab");
    await app.waitUntil(() => app.count("role:option") === 0);

    // External clear button resets query; reopening shows the full list.
    await app.press("id:mp-clear");
    await app.waitUntil(() => !app.shows("id:mp-clear") && app.texts().includes("全部 6"));
    await app.press("id:mp-input");
    await app.waitUntil(() => app.count("role:option") > 0);
    expect(app.shows("text:anthropic.claude-sonnet-4-6")).toBe(true);
    expect(app.shows("text:gpt-6-luna")).toBe(true);
    await app.keyboard.press("tab");
    await app.waitUntil(() => app.count("role:option") === 0);

    // Provider chip restricts to one provider and sets aria-pressed.
    await app.press("id:mp-chip-amazon-bedrock");
    await app.waitUntil(() => app.accessibility("id:mp-chip-amazon-bedrock")?.pressed === "true");
    expect(app.accessibility("id:mp-chip-all")?.pressed).toBe("false");
    await app.press("id:mp-input");
    await app.waitUntil(() => app.count("role:option") > 0);
    expect(app.shows("text:anthropic.claude-haiku-4-5")).toBe(true);
    expect(app.shows("text:deepseek-v4-flash")).toBe(false);
    expect(app.shows("text:gpt-6-luna")).toBe(false);
    await app.keyboard.press("tab");
    await app.waitUntil(() => app.count("role:option") === 0);

    await app.press("id:mp-chip-all");
    await app.waitUntil(() => app.accessibility("id:mp-chip-all")?.pressed === "true");
    await app.press("id:mp-input");
    await app.waitUntil(() => app.shows("text:gpt-6-luna") && app.shows("text:deepseek-v4-flash"));
  } finally {
    app.dispose();
  }
}, 30_000);

test("ModelPicker selects via Down/Up/Enter and option press, shows full model and one check mark", async () => {
  const app = await launchModelPicker(pickerModels(), { initialKey: "k-haiku" });
  try {
    await app.waitFor("id:mp-input");
    await app.press("id:mp-input");
    await app.waitFor("text:gpt-6-luna");
    await app.keyboard.press("down");
    await app.keyboard.press("down");
    await app.keyboard.press("down");
    await app.keyboard.press("up");
    await app.keyboard.press("enter");

    await app.waitUntil(() => app.value("id:mp-input") === "openai / gpt-6-luna" && app.count("role:option") === 0);
    expect(app.shows("id:mp-chips")).toBe(true);
    expect(app.shows("id:fixture-dialog")).toBe(true);
    expect(app.shows("text:openai / gpt-6-luna")).toBe(true);

    await app.press("id:mp-input");
    await app.waitFor("text:gpt-6-pro");
    expect(app.texts().filter((t) => t === "✓")).toHaveLength(1);

    await app.press("id:mp-option-3");
    await app.waitUntil(() => app.value("id:mp-input") === "openai / gpt-6-pro");
    expect(app.count("role:option")).toBe(0);
  } finally {
    app.dispose();
  }
}, 30_000);

test("ModelPicker Esc closes only the open list, resets query, and a second Esc closes the outer Dialog", async () => {
  const app = await launchModelPicker(pickerModels(), { initialKey: "k-luna" });
  try {
    await app.waitFor("id:mp-input");
    expect(app.shows("id:fixture-dialog")).toBe(true);
    await app.press("id:mp-input");
    await app.waitFor("text:gpt-6-pro");
    await app.type("id:mp-input", "deepseek");
    await app.waitUntil(() => !app.shows("text:gpt-6-pro"));

    await app.keyboard.press("escape");
    await app.waitUntil(() => app.count("role:option") === 0);
    expect(app.shows("id:mp-chips")).toBe(true);
    expect(app.shows("id:fixture-dialog")).toBe(true);

    // Reopening after Esc shows the full unfiltered list (query was reset on close).
    await app.press("id:mp-input");
    await app.waitFor("text:gpt-6-pro");
    await app.keyboard.press("escape");
    await app.waitUntil(() => app.count("role:option") === 0);
    expect(app.shows("id:fixture-dialog")).toBe(true);

    await app.keyboard.press("escape");
    await app.waitFor("id:fixture-dialog", { state: "gone" });
  } finally {
    app.dispose();
  }
}, 30_000);

test("ModelPicker no-match empty state echoes query and chip and 清空搜索条件 restores all models including 默认模型 (I-000472)", async () => {
  const app = await launchModelPicker(pickerModels(), { initialKey: "k-luna" });
  try {
    await app.waitFor("id:mp-input");
    await app.press("id:mp-chip-openai");
    await app.waitUntil(() => app.accessibility("id:mp-chip-openai")?.pressed === "true");
    await app.press("id:mp-input");
    await app.waitUntil(() => app.count("role:option") > 0);
    await app.type("id:mp-input", "  zzz-nonexistent  ");
    await app.waitFor("id:mp-empty");
    expect(app.texts()).toContain("没有匹配「zzz-nonexistent」的模型（openai）");
    expect(app.texts()).not.toContain("gpt-6-luna");

    await app.keyboard.press("tab");
    await app.waitUntil(() => app.count("role:option") === 0);
    await app.press("id:mp-empty-clear");
    await app.waitUntil(() => !app.shows("id:mp-empty") && app.texts().includes("全部 6"));
    expect(app.texts()).toContain("amazon-bedrock 2");
    expect(app.texts()).toContain("deepseek 1");
    expect(app.accessibility("id:mp-chip-all")?.pressed).toBe("true");
    await app.press("id:mp-input");
    await app.waitUntil(() => app.count("role:option") === 6);
    expect(app.shows("text:默认模型")).toBe(true);
    expect(app.shows("id:mp-option-5")).toBe(true);
    for (const id of ["anthropic.claude-haiku-4-5", "anthropic.claude-sonnet-4-6", "gpt-6-luna", "gpt-6-pro", "deepseek-v4-flash", "默认模型"]) {
      expect(app.shows(`text:${id}`)).toBe(true);
    }
  } finally {
    app.dispose();
  }
}, 30_000);

for (const [width, height] of [[860, 760], [360, 680]] as const) {
  test(`ModelPicker I-000470/I-000471 at ${width}x${height}: open list never covers chips and close text matches filter state`, async () => {
    const providers = ["openai", "amazon-bedrock", "deepseek", "google-vertex-ai", "anthropic", "mistral"];
    const models: SelectorModel[] = providers.flatMap((provider, pi) => [
      {
        key: `${provider}-1`, label: `${provider} / model-${provider}-1`, provider, modelId: `model-${provider}-1`,
        tier: "pure_reasoning", harness: "omp", sub: `主机 ${pi} · openai-completions`,
      },
      {
        key: `${provider}-2`, label: `${provider} / model-${provider}-2`, provider, modelId: `model-${provider}-2`,
        tier: "pure_reasoning", harness: "omp", sub: `主机 ${pi} · openai-completions`,
      },
    ]);
    const app = await launchModelPicker(models, { initialKey: "openai-1", width, height });
    try {
      await app.waitFor("id:mp-input");
      // Open the list and press a chip on the last wrapped row by pointer while popup stays open.
      await app.press("id:mp-input");
      await app.waitUntil(() => app.count("role:option") > 0);
      await app.waitUntil(() => {
        const chips = app.layout("id:mp-chips");
        const popup = openListPopupBox(app);
        return !!chips && !!popup && popup.y >= chips.y + chips.height;
      });
      const chipsBox = app.layout("id:mp-chips");
      const popupBox = openListPopupBox(app);
      if (!chipsBox) throw new Error("missing mp-chips layout");
      if (!popupBox) throw new Error("missing open list popup layout");
      expect(popupBox.y).toBeGreaterThanOrEqual(chipsBox.y + chipsBox.height);
      expect(popupBox.height).toBeGreaterThan(0);
      await app.press("id:mp-chip-mistral");
      await app.waitUntil(() => app.accessibility("id:mp-chip-mistral")?.pressed === "true");
      await app.press("id:mp-chip-all");
      await app.waitUntil(() => app.accessibility("id:mp-chip-all")?.pressed === "true");

      // Also Tab-reachable from input while open: Tab closes list on focus loss and lands on 全部.
      await app.press("id:mp-input");
      await app.waitUntil(() => app.count("role:option") > 0);
      await app.keyboard.press("tab");
      await app.keyboard.press("enter");
      await app.waitUntil(() => app.accessibility("id:mp-chip-all")?.pressed === "true");
      expect(app.count("role:option")).toBe(0);

      // I-000471: non-empty query survives focus-loss close in BOTH visible text and filter state.
      await app.type("id:mp-input", "mistral");
      await app.waitUntil(() => app.texts().includes("全部 2"));
      await app.keyboard.press("tab");
      await app.waitUntil(() => app.count("role:option") === 0);
      await app.waitUntil(() => app.value("id:mp-input") === "mistral");
      expect(app.shows("id:mp-clear")).toBe(true);

      // pressOutside close with active chip + query keeps all three consistent.
      await app.press("id:mp-chip-mistral");
      await app.waitUntil(() => app.accessibility("id:mp-chip-mistral")?.pressed === "true");
      await app.press("id:mp-input");
      await app.waitUntil(() => app.count("role:option") > 0);
      await app.press("id:fixture-outside");
      await app.waitUntil(() => app.count("role:option") === 0);
      expect(app.value("id:mp-input")).toBe("mistral");
      expect(app.accessibility("id:mp-chip-mistral")?.pressed).toBe("true");
      expect(app.shows("id:mp-clear")).toBe(true);

      // Clearing restores the full selected model label.
      await app.press("id:mp-clear");
      await app.waitUntil(() => app.value("id:mp-input") === models[0].label);
      expect(app.shows("id:mp-clear")).toBe(false);
      expect(app.accessibility("id:mp-chip-all")?.pressed).toBe("true");

      // Empty query + pressOutside close also shows the full selected model label.
      await app.press("id:mp-input");
      await app.waitUntil(() => app.count("role:option") > 0);
      await app.press("id:fixture-outside");
      await app.waitUntil(() => app.count("role:option") === 0);
      expect(app.value("id:mp-input")).toBe(models[0].label);
      expect(app.shows("id:fixture-dialog")).toBe(true);
    } finally {
      app.dispose();
    }
  }, 30_000);
}

test("ModelPicker I-000470 at 360x680: multi-line wrapped chips never overlap the open list and list stays usable", async () => {
  const providers = [
    "amazon-bedrock", "google-vertex-ai", "azure-openai-service", "openai", "deepseek",
    "anthropic", "mistral-ai", "together-ai", "groq", "openrouter",
  ];
  const models: SelectorModel[] = providers.flatMap((provider, pi) =>
    [1, 2, 3, 4].map((n) => ({
      key: `${provider}-${n}`,
      label: `${provider} / extended-model-identifier-${n}`,
      provider,
      modelId: `extended-model-identifier-${n}`,
      tier: "pure_reasoning" as const,
      harness: "omp",
      sub: `工作站 ${pi} · openai-completions`,
    })),
  );
  const app = await launchModelPicker(models, {
    initialKey: models[0].key, width: 360, height: 680, narrow: true,
  });
  try {
    await app.waitFor("id:mp-input");
    await app.press("id:mp-input");
    await app.waitUntil(() => app.count("role:option") > 0);
    await app.waitUntil(() => {
      const chips = app.layout("id:mp-chips");
      const popup = openListPopupBox(app);
      return !!chips && !!popup && chips.height > 24 && popup.y >= chips.y + chips.height;
    });
    const chipsBox = app.layout("id:mp-chips");
    const popupBox = openListPopupBox(app);
    if (!chipsBox) throw new Error("missing mp-chips layout");
    if (!popupBox) throw new Error("missing open list popup layout");
    expect(chipsBox.height).toBeGreaterThan(24);
    expect(popupBox.y).toBeGreaterThanOrEqual(chipsBox.y + chipsBox.height);
    expect(popupBox.height).toBeGreaterThan(0);
    expect(popupBox.y + popupBox.height).toBeLessThanOrEqual(680);

    // The list below the wrapped chips stays visible and selectable.
    const firstOption = app.layout("id:mp-option-0");
    if (!firstOption) throw new Error("missing first option layout");
    expect(firstOption.clipped).toBe(false);
    expect(firstOption.y).toBeGreaterThanOrEqual(popupBox.y);
    await app.keyboard.press("down");
    await app.keyboard.press("enter");
    await app.waitUntil(() => app.count("role:option") === 0);
    expect(app.value("id:mp-input")).toBe(models[1].label);
  } finally {
    app.dispose();
  }
}, 30_000);

test("ModelPicker 360x680 narrow popup and scrolling list render 42+ models unclipped with full trigger modelId", async () => {
  const providers = ["amazon-bedrock", "openai", "deepseek", "google-vertex-ai"];
  const many: SelectorModel[] = Array.from({ length: 48 }, (_, i) => {
    const provider = providers[i % providers.length];
    const modelId = `${provider}-claude-haiku-extended-model-id-${String(i).padStart(3, "0")}`;
    return {
      key: `m-${i}`, label: `${provider} / ${modelId}`, provider, modelId,
      tier: "pure_reasoning", harness: "omp", sub: `工作站 ${i} · openai-completions`,
    };
  });
  const app = await launchModelPicker(many, {
    initialKey: "m-0", width: 360, height: 680, narrow: true,
  });
  try {
    await app.waitFor("id:mp-input");
    expect(app.value("id:mp-input")).toBe(many[0].label);
    await app.press("id:mp-input");
    await app.waitFor("id:mp-chips");
    expect(app.shows("id:mp-chip-google-vertex-ai")).toBe(true);

    for (const id of ["mp", "mp-input", "mp-chips", "mp-chip-all", "mp-chip-google-vertex-ai"]) {
      const frame = app.layout(`id:${id}`);
      if (!frame) throw new Error(`missing layout for ${id}`);
      expect(frame.clipped).toBe(false);
      expect(frame.x).toBeGreaterThanOrEqual(0);
      expect(frame.x + frame.width).toBeLessThanOrEqual(360);
      expect(frame.y).toBeGreaterThanOrEqual(0);
      expect(frame.y + frame.height).toBeLessThanOrEqual(680);
    }

    // The popup's scrolling list viewport itself stays inside the 360x680 window.
    const findScroll = (nodes: { type: string; frame: { x: number; y: number; width: number; height: number }; children: unknown[] }[]): { x: number; y: number; width: number; height: number } | null => {
      for (const node of nodes) {
        if (node.type === "scroll") return node.frame;
        const nested = findScroll(node.children as typeof nodes);
        if (nested) return nested;
      }
      return null;
    };
    const scroll = findScroll(app.layoutTree() as unknown as { type: string; frame: { x: number; y: number; width: number; height: number }; children: unknown[] }[]);
    if (!scroll) throw new Error("missing popup list scroll viewport");
    expect(scroll.x).toBeGreaterThanOrEqual(0);
    expect(scroll.x + scroll.width).toBeLessThanOrEqual(360);
    expect(scroll.y).toBeGreaterThanOrEqual(0);
    expect(scroll.y + scroll.height).toBeLessThanOrEqual(680);

    // First row sits fully inside the unclipped viewport; its 14px-separated group header is visible above it.
    const firstOption = app.layout("id:mp-option-0");
    if (!firstOption) throw new Error("missing first option layout");
    expect(firstOption.clipped).toBe(false);
    expect(firstOption.y).toBeGreaterThanOrEqual(scroll.y);
    expect(firstOption.y + firstOption.height).toBeLessThanOrEqual(scroll.y + scroll.height + 1);

    // Search narrows to a single match (group header for that provider renders) and selects cleanly.
    await app.type("id:mp-input", "deepseek 006");
    await app.waitUntil(() => app.shows("text:deepseek-claude-haiku-extended-model-id-006") && !app.shows("text:deepseek-claude-haiku-extended-model-id-002"));
    expect(app.texts()).toContain("deepseek");
    await app.keyboard.press("enter");
    await app.waitUntil(() => app.value("id:mp-input") === many[6].label);
    expect(app.shows("id:fixture-dialog")).toBe(true);
  } finally {
    app.dispose();
  }
}, 30_000);

test("settings dialog shows polite discovering sentence and 重新检测 before discovery resolves", async () => {
  const app = await launch("harness-slow");
  try {
    await app.waitFor("id:rail-harness-trigger");
    await app.press("id:rail-harness-trigger");
    await app.waitFor("id:rail-harness-discovering");
    expect(app.count("id:harness-dialog")).toBe(1);
    expect(app.texts()).toContain(DISCOVERING_SENTENCE);
    expect(app.shows("id:rail-harness-refresh")).toBe(true);
    expect(app.shows("id:model-picker-input")).toBe(false);
    expect(app.texts().some((t) => t.includes("（如") || t.includes("（例如"))).toBe(false);
    await app.keyboard.press("escape");
    await app.waitFor("id:harness-dialog", { state: "gone" });
  } finally {
    app.dispose();
  }
}, 30_000);

function manyDialogChoices(): ConsentChoice[] {
  const providers = ["amazon-bedrock", "openai", "deepseek", "google-vertex-ai"];
  const choices: ConsentChoice[] = Array.from({ length: 48 }, (_, i) => {
    const provider = providers[i % providers.length];
    const pad = String(i).padStart(3, "0");
    const modelId = provider === "openai"
      ? `gpt-6-luna-${pad}`
      : provider === "amazon-bedrock"
        ? `claude-haiku-bedrock-${pad}`
        : i === 3
          ? `google-vertex-claude-haiku-ultra-long-context-experimental-preview-${pad}`
          : `${provider}-model-${pad}`;
    return {
      entry: "omp",
      tier: "pure_reasoning" as const,
      target: {
        tier: "pure_reasoning" as const,
        harness: "omp",
        host: `station-${i}.invalid`,
        provider,
        id: modelId,
        api: "openai-completions",
      },
    };
  });
  choices.push({
    entry: "codex",
    tier: "structured_shot" as const,
    target: { tier: "structured_shot" as const, harness: "codex", model: null, permissionMode: "denyAll" as const },
  });
  return choices;
}

function launchHarnessDialogFixture(choices: ConsentChoice[], initialKey: string | null, width: number, height: number) {
  return open("./harness-dialog.fixture.tsx", {
    platform: "macos",
    width,
    height,
    host: {
      params: {
        choices: choices.map((choice) => ({ ...choice })),
        initialKey,
      },
    },
  });
}

test("ModelPicker keyboard Tabs to external chip, clear and 清空搜索条件 with Enter", async () => {
  const choices = manyDialogChoices();
  const app = await launchHarnessDialogFixture(choices, choiceKey(choices[3]), 860, 760);
  try {
    await app.waitFor("id:fixture-import-sheet");
    await app.press("id:fixture-sheet-open-harness");
    await app.waitFor("id:harness-dialog");
    await app.waitFor("id:model-picker-input");
    // External in-flow chips and option rows are independent of popup visibility.
    expect(app.shows("id:model-picker-chips")).toBe(true);
    expect(app.count("role:option")).toBe(0);

    // Pointer press on the input only opens/focuses it; chip, clear and empty-clear
    // activations below use Tab and Enter exclusively (no app.press on them).
    await app.press("id:model-picker-input");
    await app.type("id:model-picker-input", "bedrock");
    await app.waitFor("id:model-picker-clear");
    expect(app.texts()).toContain("全部 12");
    expect(app.texts()).toContain("amazon-bedrock 12");

    // From the input: Tab 1 lands on 全部, Tab 2 on the external amazon-bedrock chip.
    // Tab from the input closes the popup on focus-loss but keeps query and chip.
    await app.keyboard.press("tab");
    await app.keyboard.press("tab");
    await app.keyboard.press("enter");
    await app.waitUntil(() => app.accessibility("id:model-picker-chip-amazon-bedrock")?.pressed === "true");
    expect(app.accessibility("id:model-picker-chip-all")?.pressed).toBe("false");
    expect(app.texts()).toContain("amazon-bedrock 12");
    expect(app.shows("id:model-picker-clear")).toBe(true);

    // Space also presses the focused role=button chip, toggling the chip filter off.
    await app.keyboard.press("space");
    await app.waitUntil(() => app.accessibility("id:model-picker-chip-amazon-bedrock")?.pressed === "false");

    // Next Tab from the last matching chip reaches model-picker-clear.
    await app.keyboard.press("tab");
    await app.keyboard.press("enter");
    await app.waitUntil(() => !app.shows("id:model-picker-clear") && app.texts().includes("全部 48"));
    expect(app.accessibility("id:model-picker-chip-all")?.pressed).toBe("true");
    expect(app.texts()).toContain("openai 12");

    await app.press("id:model-picker-input");
    await app.type("id:model-picker-input", "zzz-nonexistent");
    await app.waitFor("id:model-picker-empty");
    expect(app.texts()).toContain("没有匹配「zzz-nonexistent」的模型");
    // From the input: chip-all (1), × clear (2), 清空搜索条件 (3); query survives Tab close.
    await app.keyboard.press("tab");
    await app.keyboard.press("tab");
    await app.keyboard.press("tab");
    await app.keyboard.press("enter");
    await app.waitUntil(() => !app.shows("id:model-picker-empty") && app.texts().includes("全部 48"));
    expect(app.accessibility("id:model-picker-chip-all")?.pressed).toBe("true");
    expect(app.shows("id:model-picker-clear")).toBe(false);
    expect(app.shows("id:harness-dialog")).toBe(true);
  } finally {
    app.dispose();
  }
}, 30_000);

for (const [width, height] of [[860, 760], [360, 680]] as const) {
  test(`HarnessDialog ${width}x${height}: 42+ models search/keyboard/empty-clear and 3-layer Esc above ImportSheet`, async () => {
    const choices = manyDialogChoices();
    const initialChoice = choices[3];
    const initialLabel = `google-vertex-ai / google-vertex-claude-haiku-ultra-long-context-experimental-preview-003`;
    const app = await launchHarnessDialogFixture(choices, choiceKey(initialChoice), width, height);
    try {
      // Underlying sheet stays mounted; opening from sheet stacks one harness-dialog above it.
      await app.waitFor("id:fixture-import-sheet");
      expect(app.shows("id:harness-dialog")).toBe(false);
      expect(app.accessibility("id:rail-harness-trigger")?.label).toContain(initialLabel);
      await app.press("id:fixture-sheet-open-harness");
      await app.waitFor("id:harness-dialog");
      expect(app.count("id:harness-dialog")).toBe(1);
      expect(app.shows("id:fixture-import-sheet")).toBe(true);

      // Active harness/model/meta: full untruncated active model (wraps at narrow width), no parenthetical examples.
      expect(app.texts()).toContain(initialLabel);
      expect(app.texts()).toContain("主机 station-3.invalid · 协议 openai-completions");
      expect(app.texts()).toContain("omp · 纯推理");
      const activeModelFrame = app.layout("id:rail-model-active");
      if (!activeModelFrame) throw new Error("missing rail-model-active layout");
      expect(activeModelFrame.clipped).toBe(false);
      if (width === 360) expect(activeModelFrame.height).toBeGreaterThan(22);

      // Vertical section hierarchy: sections sit below one another with clear whitespace (gap 16–24 + divider).
      const metaFrame = app.layout("id:harness-dialog-meta");
      const harnessSelectFrame = app.layout("id:rail-harness-select");
      const pickerFrame = app.layout("id:model-picker");
      if (!metaFrame || !harnessSelectFrame || !pickerFrame) throw new Error("missing section layout");
      expect(harnessSelectFrame.y).toBeGreaterThanOrEqual(metaFrame.y + metaFrame.height + 16);
      expect(pickerFrame.y).toBeGreaterThan(harnessSelectFrame.y + harnessSelectFrame.height);

      for (const id of ["harness-dialog-title", "rail-harness-active", "rail-model-active", "rail-harness-select", "model-picker", "model-picker-input"]) {
        const box = app.layout(`id:${id}`);
        if (!box) throw new Error(`missing ${id} layout`);
        expect(box.clipped).toBe(false);
        expect(box.x).toBeGreaterThanOrEqual(0);
        expect(box.x + box.width).toBeLessThanOrEqual(width);
        expect(box.y).toBeGreaterThanOrEqual(0);
        expect(box.y + box.height).toBeLessThanOrEqual(height);
      }

      // Semantic section sits inside the same single settings dialog; pinned footer stays unclipped.
      expect(app.shows("id:semantic-section")).toBe(true);
      expect(app.texts()).toContain("语义检索（可选）");
      expect(app.value("id:semantic-model-input")).toBe("nomic-embed-text");
      expect(app.accessibility("id:semantic-model-input")?.label).toBe("模型");
      for (const id of ["rail-harness-refresh", "harness-dialog-close"]) {
        const box = app.layout(`id:${id}`);
        if (!box) throw new Error(`missing ${id} layout`);
        expect(box.clipped).toBe(false);
        expect(box.y + box.height).toBeLessThanOrEqual(height);
      }

      await app.press("id:model-picker-input");
      await app.waitUntil(() => app.count("role:option") > 0);

      // Query 1: "gpt-6" narrows to the 12 openai models and updates chips (chip row is never virtualized).
      await app.type("id:model-picker-input", "gpt-6");
      await app.waitUntil(() => {
        const texts = app.texts();
        return texts.includes("全部 12") && texts.includes("openai 12") && !texts.includes("amazon-bedrock 12");
      });

      // Focus-loss Tab closes the list while keeping query so clear/empty-clear stay active.
      await app.keyboard.press("tab");
      await app.waitUntil(() => app.count("role:option") === 0);

      // Query 2: cross-provider multi-token "bedrock haiku" matches only amazon-bedrock haiku.
      await app.press("id:model-picker-clear");
      await app.waitUntil(() => app.texts().includes("全部 48"));
      await app.type("id:model-picker-input", "bedrock haiku");
      await app.waitUntil(() => {
        const texts = app.texts();
        return texts.includes("全部 12") && texts.includes("amazon-bedrock 12") &&
          !texts.includes("openai 12") && !texts.includes("google-vertex-ai 12");
      });

      // Query 3: no-match empty state and 清空搜索条件 restores the full 48-model list.
      await app.keyboard.press("tab");
      await app.waitUntil(() => app.count("role:option") === 0);
      await app.press("id:model-picker-clear");
      await app.waitUntil(() => app.texts().includes("全部 48"));
      await app.type("id:model-picker-input", "zzz-nonexistent");
      await app.waitFor("id:model-picker-empty");
      expect(app.texts()).toContain("没有匹配「zzz-nonexistent」的模型");
      expect(app.texts()).toContain("全部 0");
      await app.keyboard.press("tab");
      await app.waitUntil(() => app.count("role:option") === 0);
      await app.press("id:model-picker-empty-clear");
      await app.waitUntil(() => !app.shows("id:model-picker-empty") && app.texts().includes("全部 48"));

      // Keyboard ↓/↑/Enter selects from a 3-item query and closes only the list, keeping dialog + sheet open.
      await app.press("id:model-picker-input");
      await app.type("id:model-picker-input", "luna-00");
      await app.waitUntil(() => app.texts().includes("全部 3") && app.count("role:option") > 0);
      await app.keyboard.press("down");
      await app.keyboard.press("up");
      await app.keyboard.press("enter");
      await app.waitUntil(() => app.count("role:option") === 0);
      const chosenValue = app.value("id:model-picker-input");
      expect(["openai / gpt-6-luna-001", "openai / gpt-6-luna-005", "openai / gpt-6-luna-009"]).toContain(chosenValue);
      expect(chosenValue).not.toBe(initialLabel);
      expect(app.shows("id:harness-dialog")).toBe(true);
      expect(app.shows("id:fixture-import-sheet")).toBe(true);
      expect(app.layout("id:rail-model-active")?.clipped).toBe(false);

      // Esc layering: open list → Esc closes list only; next Esc closes dialog only; sheet survives both.
      await app.press("id:model-picker-input");
      await app.waitUntil(() => app.count("role:option") > 0);
      await app.keyboard.press("escape");
      await app.waitUntil(() => app.count("role:option") === 0);
      expect(app.shows("id:harness-dialog")).toBe(true);
      expect(app.shows("id:fixture-import-sheet")).toBe(true);

      await app.keyboard.press("escape");
      await app.waitFor("id:harness-dialog", { state: "gone" });
      expect(app.shows("id:fixture-import-sheet")).toBe(true);
      expect(app.shows("id:fixture-sheet-marker")).toBe(true);
      expect(app.accessibility("id:rail-harness-trigger")?.label).toContain(chosenValue ?? "");

      // Reopen from sheet, close with 关闭 button, then close sheet itself with Esc.
      await app.press("id:fixture-sheet-open-harness");
      await app.waitFor("id:harness-dialog");
      await app.press("id:harness-dialog-close");
      await app.waitFor("id:harness-dialog", { state: "gone" });
      expect(app.shows("id:fixture-import-sheet")).toBe(true);
      await app.keyboard.press("escape");
      await app.waitFor("id:fixture-import-sheet", { state: "gone" });

      // With no sheet open, the real Rail trigger also opens the same single dialog and Esc closes it.
      await app.press("id:rail-harness-trigger");
      await app.waitFor("id:harness-dialog");
      expect(app.count("id:harness-dialog")).toBe(1);
      for (const id of ["rail-harness-trigger-text", "rail-harness-trigger-model"]) {
        expect(app.layout(`id:${id}`)?.clipped).toBe(false);
      }
      await app.keyboard.press("escape");
      await app.waitFor("id:harness-dialog", { state: "gone" });
      expect(app.texts().some((t) => t.includes("（如") || t.includes("（例如"))).toBe(false);
    } finally {
      app.dispose();
    }
  }, 60_000);
}

test("HarnessDialog single-model collapse hides both switchers and shows the convergence hint", async () => {
  const single: ConsentChoice[] = [manyDialogChoices()[0]];
  const key = choiceKey(single[0]);
  const app = await launchHarnessDialogFixture(single, key, 360, 680);
  try {
    await app.waitFor("id:fixture-import-sheet");
    await app.press("id:fixture-sheet-open-harness");
    await app.waitFor("id:harness-dialog");
    expect(app.shows("id:dialog-single-collapsed")).toBe(true);
    expect(app.texts()).toContain("仅探测到 1 个可用工具与模型，已自动收起选择器。");
    expect(app.shows("id:model-picker-input")).toBe(false);
    expect(app.shows("id:rail-harness-select")).toBe(false);
    expect(app.shows("id:rail-harness-refresh")).toBe(true);
    expect(app.texts()).toContain("amazon-bedrock / claude-haiku-bedrock-000");
    expect(app.texts()).toContain("主机 station-0.invalid · 协议 openai-completions");
    for (const id of ["rail-harness-active", "rail-model-active", "dialog-single-collapsed", "rail-harness-refresh", "harness-dialog-close"]) {
      const box = app.layout(`id:${id}`);
      expect(box?.clipped).toBe(false);
      expect(box !== null && box.x + box.width <= 360).toBe(true);
    }
  } finally {
    app.dispose();
  }
}, 30_000);

test("official icon on ready entries renders rail, dialog and consent icons while keeping labels", async () => {
  const app = await launch("harness-multi");
  try {
    await app.waitFor("id:rail-harness-trigger");
    expect(app.count("id:rail-harness-icon")).toBe(1);
    expect(app.shows("id:rail-harness-trigger-text")).toBe(true);
    expect(app.shows("id:rail-harness-trigger-model")).toBe(true);
    expect(app.accessibility("id:rail-harness-trigger")?.label).toBe(
      "分析工具与模型：omp · 纯推理 · loopback / synthetic-model",
    );

    await app.press("id:rail-harness-trigger");
    await app.waitFor("id:harness-dialog");
    expect(app.count("id:harness-dialog-icon")).toBe(1);
    expect(app.shows("id:harness-dialog-brand")).toBe(true);
    expect(app.shows("id:rail-harness-active")).toBe(true);
    expect(app.shows("id:rail-model-active")).toBe(true);
    expect(app.shows("id:harness-dialog-meta")).toBe(true);

    await app.press("id:rail-harness-select");
    await app.press("text:codex · 零工具结构化");
    await app.waitUntil(() => app.storage().selectedKey === DEFAULT_KEY);
    expect(app.count("id:harness-dialog-icon")).toBe(1);
    expect(app.shows("id:rail-harness-active")).toBe(true);
    expect(app.shows("id:harness-dialog-meta")).toBe(true);

    await app.keyboard.press("escape");
    await app.waitFor("id:harness-dialog", { state: "gone" });
    expect(app.accessibility("id:rail-harness-trigger")?.label).toBe(
      "分析工具与模型：codex · 零工具结构化 · 默认模型",
    );

    await createMind(app);
    await selectFolder(app);
    expect(app.count("id:consent-harness-icon")).toBe(1);
    expect(app.shows("id:rail-harness-trigger")).toBe(true);
    expect(app.shows("id:rail-harness-trigger-text")).toBe(true);
    expect(app.shows("id:rail-harness-trigger-model")).toBe(true);
  } finally {
    app.dispose();
  }
}, 60_000);

test("brand meta line shows shortName and vendor from harnessMeta in the dialog", async () => {
  const app = await launch("harness-multi");
  try {
    await app.waitFor("id:rail-harness-trigger");
    await app.press("id:rail-harness-trigger");
    await app.waitFor("id:harness-dialog");

    const omp = harnessMeta("omp");
    if (omp === null) throw new Error("harnessMeta(omp) returned null");
    const ompBrand = app.texts("id:harness-dialog-brand").join("");
    expect(ompBrand.length).toBeGreaterThan(0);
    expect(ompBrand).toContain(omp.shortName);
    expect(ompBrand).toContain(omp.vendor);

    await app.press("id:rail-harness-select");
    await app.press("text:codex · 零工具结构化");
    await app.waitUntil(() => app.storage().selectedKey === DEFAULT_KEY);
    const codex = harnessMeta("codex");
    if (codex === null) throw new Error("harnessMeta(codex) returned null");
    const codexBrand = app.texts("id:harness-dialog-brand").join("");
    expect(codexBrand).toContain(codex.shortName);
    expect(codexBrand).toContain(codex.vendor);
  } finally {
    app.dispose();
  }
}, 30_000);

test("monogram fallback renders prime-agent initials in rail and dialog with a clean brand line", async () => {
  const app = await launch("harness-prime");
  try {
    await app.waitFor("id:rail-harness-trigger");
    expect(app.count("id:rail-harness-icon")).toBe(1);
    const fallback = harnessIconOrFallback("prime-agent");
    const initials = (fallback.initials ?? "").trim();
    expect(initials.length).toBeGreaterThan(0);
    expect(app.texts("id:rail-harness-icon").join("")).toContain(initials);

    await app.press("id:rail-harness-trigger");
    await app.waitFor("id:harness-dialog");
    expect(app.count("id:harness-dialog-icon")).toBe(1);
    expect(app.texts("id:harness-dialog-icon").join("")).toContain(initials);

    const meta = harnessMeta("prime-agent");
    if (meta === null) throw new Error("harnessMeta(prime-agent) returned null");
    const brand = app.texts("id:harness-dialog-brand").join("");
    const parts = [meta.shortName.trim(), meta.vendor.trim()].filter((part) => part.length > 0);
    for (const part of parts) expect(brand).toContain(part);
    const trimmed = brand.trim();
    if (trimmed.length > 0) {
      expect(trimmed.startsWith("·")).toBe(false);
      expect(trimmed.endsWith("·")).toBe(false);
      expect(trimmed.includes("· ·")).toBe(false);
    }
  } finally {
    app.dispose();
  }
}, 30_000);

for (const [width, height] of [[860, 760], [360, 680]] as const) {
  for (const scenario of ["harness-multi", "harness-prime"] as const) {
    test(`${scenario} icons and brand stay unclipped at ${width}x${height}`, async () => {
      const app = await launch(scenario, { width, height });
      try {
        await app.waitFor("id:rail-harness-trigger");
        for (const id of ["rail-harness-trigger", "rail-harness-icon", "rail-harness-trigger-text", "rail-harness-trigger-model"]) {
          expectUnclipped(app, id, width);
        }
        await app.press("id:rail-harness-trigger");
        await app.waitFor("id:harness-dialog");
        for (const id of ["harness-dialog-icon", "harness-dialog-brand"]) {
          expectUnclipped(app, id, width);
        }
        await app.keyboard.press("escape");
        await app.waitFor("id:harness-dialog", { state: "gone" });

        await createMind(app);
        await selectFolder(app);
        expectUnclipped(app, "consent-harness-icon", width);
      } finally {
        app.dispose();
      }
    }, 60_000);
  }
}

test("codex rail icon stays inside the 360x680 narrow rail after selecting codex", async () => {
  const app = await launch("harness-multi", { width: 360, height: 680 });
  try {
    await app.waitFor("id:rail-harness-trigger");
    await app.press("id:rail-harness-trigger");
    await app.waitFor("id:harness-dialog");
    await app.press("id:rail-harness-select");
    await app.press("text:codex · 零工具结构化");
    await app.waitUntil(() => app.storage().selectedKey === DEFAULT_KEY);
    await app.press("id:harness-dialog-close");
    await app.waitFor("id:harness-dialog", { state: "gone" });
    await app.waitFor("id:rail-harness-trigger");
    expect(app.count("id:rail-harness-icon")).toBe(1);
    expectUnclipped(app, "rail-harness-icon", 360);
  } finally {
    app.dispose();
  }
}, 60_000);

test("unknown harness id renders an initials monogram in rail and dialog with no brand meta", async () => {
  const app = await launch("harness-unknown");
  try {
    await app.waitFor("id:rail-harness-trigger");
    expect(app.count("id:rail-harness-icon")).toBe(1);
    const initials = (harnessIconOrFallback("unknown-harness").initials ?? "").trim();
    expect(initials.length).toBeGreaterThan(0);
    const railTexts = app.texts().join("\n");
    expect(railTexts).toContain(initials);

    await app.press("id:rail-harness-trigger");
    await app.waitFor("id:harness-dialog");
    expect(app.count("id:harness-dialog-icon")).toBe(1);
    expect(app.texts("id:harness-dialog-icon").join("")).toContain(initials);
    const brand = app.texts("id:harness-dialog-brand").join("").trim();
    expect(brand).toBe("");
    const joined = app.texts().join(" ");
    for (const forbidden of ["undefined", "null", "Error"]) {
      expect(joined).not.toContain(forbidden);
    }
  } finally {
    app.dispose();
  }
}, 30_000);

test("keyboard reaches the rail trigger and escapes the dialog while icons stay decorative", async () => {
  const app = await launch("harness-refresh");
  try {
    await app.waitFor("id:rail-harness-trigger");
    expectDecorative(app, "rail-harness-icon");
    await app.waitFor("id:name");
    await app.type("id:name", NAME);
    await app.keyboard.press("shift+tab");
    await app.keyboard.press("enter");
    await app.waitFor("id:harness-dialog");
    expect(app.count("id:harness-dialog-icon")).toBe(1);
    expectDecorative(app, "harness-dialog-icon");
    for (let step = 0; step < 4; step++) {
      await app.keyboard.press("tab");
      expectDecorative(app, "harness-dialog-icon");
    }
    await app.keyboard.press("escape");
    await app.waitFor("id:harness-dialog", { state: "gone" });

    await createMind(app);
    await selectFolder(app);
    expect(app.count("id:consent-harness-icon")).toBe(1);
    expectDecorative(app, "consent-harness-icon");
  } finally {
    app.dispose();
  }
}, 60_000);

test("auth-missing unavailable state shows sanitized login hints and an expandable catalog", async () => {
  const app = await launch("harness-auth");
  try {
    await app.waitFor("id:onboarding-harness-unavailable");
    await app.press("id:onboarding-harness-open");
    await app.waitFor("id:harness-dialog");
    expect(app.count("id:harness-unavailable-hints")).toBe(1);
    expect(app.shows("id:rail-harness-unavailable")).toBe(true);
    expect(app.texts()).toContain("本机 harness 的认证当前不可用，这次请求没有发出。请完成登录后重新检测。");
    expect(app.texts()).toContain("已隐藏本地路径、密钥与不可用模型列表。");
    expectHintShown(app, "loginHint");
    const joined = app.texts().join(" ");
    for (const forbidden of ["HOST_AUTH_UNAVAILABLE", "/private", "token=", "secret"]) {
      expect(joined).not.toContain(forbidden);
    }
    await expandCatalog(app, "loginHint");
    const expanded = app.texts().join(" ");
    for (const forbidden of ["HOST_AUTH_UNAVAILABLE", "/private", "token=", "secret"]) {
      expect(expanded).not.toContain(forbidden);
    }
  } finally {
    app.dispose();
  }
}, 30_000);

test("unavailable state shows sanitized install hints and an expandable catalog", async () => {
  const app = await launch("harness-unavailable");
  try {
    await app.waitFor("id:onboarding-harness-unavailable");
    await app.press("id:onboarding-harness-open");
    await app.waitFor("id:harness-dialog");
    expect(app.count("id:harness-unavailable-hints")).toBe(1);
    expect(app.shows("id:rail-harness-unavailable")).toBe(true);
    expectHintShown(app, "installHint");
    const joined = app.texts().join(" ");
    for (const forbidden of ["REFUSED", "/private", "token=", "secret"]) {
      expect(joined).not.toContain(forbidden);
    }
    await expandCatalog(app, "installHint");
    const expanded = app.texts().join(" ");
    for (const forbidden of ["REFUSED", "/private", "token=", "secret"]) {
      expect(expanded).not.toContain(forbidden);
    }
  } finally {
    app.dispose();
  }
}, 30_000);

test("unavailable hints stay unclipped and scrollable at 360x680", async () => {
  for (const [scenario, field] of [
    ["harness-auth", "loginHint"],
    ["harness-unavailable", "installHint"],
  ] as const) {
    const app = await launch(scenario, { width: 360, height: 680 });
    try {
      await app.waitFor("id:onboarding-harness-unavailable");
      await app.press("id:onboarding-harness-open");
      await app.waitFor("id:harness-dialog");
      expect(app.count("id:harness-unavailable-hints")).toBe(1);
      expectUnclipped(app, "harness-unavailable-hints", 360);
      const scroll = scrollContaining(app, "harness-unavailable-hints");
      expect(scroll).not.toBeNull();
      if (scroll) {
        expect(scroll.frame.x).toBeGreaterThanOrEqual(0);
        expect(scroll.frame.x + scroll.frame.width).toBeLessThanOrEqual(360);
        expect(scroll.frame.y).toBeGreaterThanOrEqual(0);
        expect(scroll.frame.y + scroll.frame.height).toBeLessThanOrEqual(680);
      }
      await expandCatalog(app, field);
      const expandedHints = app.layout("id:harness-unavailable-hints");
      expect(expandedHints).not.toBeNull();
      if (!expandedHints) throw new Error("missing layout for harness-unavailable-hints");
      expect(expandedHints.hidden).toBe(false);
      expect(expandedHints.x).toBeGreaterThanOrEqual(0);
      expect(expandedHints.x + expandedHints.width).toBeLessThanOrEqual(360);
      const expandedScroll = scrollContaining(app, "harness-unavailable-hints");
      expect(expandedScroll).not.toBeNull();
      if (expandedScroll) {
        expect(expandedScroll.testID).toBe("harness-dialog-scroll");
        expect(expandedScroll.clipped).toBe(false);
        expect(expandedScroll.frame.x).toBeGreaterThanOrEqual(0);
        expect(expandedScroll.frame.x + expandedScroll.frame.width).toBeLessThanOrEqual(360);
        expect(expandedScroll.frame.y).toBeGreaterThanOrEqual(0);
        expect(expandedScroll.frame.y + expandedScroll.frame.height).toBeLessThanOrEqual(680);
      }
      expectUnclipped(app, "harness-dialog-close", 360);
      expectUnclipped(app, "rail-harness-refresh", 360);
      await app.keyboard.press("escape");
      await app.waitFor("id:harness-dialog", { state: "gone" });
    } finally {
      app.dispose();
    }
  }
}, 60_000);

function expectIconSubtree(app: App, testID: string, monogram: boolean) {
  const find = (nodes: LayoutTreeNode[]): LayoutTreeNode | null => {
    for (const node of nodes) {
      if (node.testID === testID) return node;
      const nested = find(node.children);
      if (nested) return nested;
    }
    return null;
  };
  const node = find(app.layoutTree());
  expect(node).not.toBeNull();
  if (!node) throw new Error(`missing layout node ${testID}`);
  const types: string[] = [];
  const collect = (current: LayoutTreeNode) => {
    types.push(current.type);
    for (const child of current.children) collect(child);
  };
  collect(node);
  if (monogram) expect(types).toContain("text");
  else expect(types).not.toContain("text");
}

test("official harness icons render no monogram text while fallbacks render initials", async () => {
  const official = await launch("harness-multi");
  try {
    await official.waitFor("id:rail-harness-trigger");
    expectIconSubtree(official, "rail-harness-icon", false);
    await official.press("id:rail-harness-trigger");
    await official.waitFor("id:harness-dialog");
    expectIconSubtree(official, "harness-dialog-icon", false);
    await official.press("id:rail-harness-select");
    await official.press("text:codex · 零工具结构化");
    await official.waitUntil(() => official.storage().selectedKey === DEFAULT_KEY);
    expectIconSubtree(official, "harness-dialog-icon", false);
    await official.press("id:harness-dialog-close");
    await official.waitFor("id:harness-dialog", { state: "gone" });
    expectIconSubtree(official, "rail-harness-icon", false);
  } finally {
    official.dispose();
  }

  for (const [scenario, entry] of [
    ["harness-prime", "prime-agent"],
    ["harness-unknown", "unknown-harness"],
  ] as const) {
    const app = await launch(scenario);
    try {
      await app.waitFor("id:rail-harness-trigger");
      const initials = (harnessIconOrFallback(entry).initials ?? "").trim();
      expect(initials.length).toBeGreaterThan(0);
      expectIconSubtree(app, "rail-harness-icon", true);
      expect(app.texts().join("\n")).toContain(initials);
      await app.press("id:rail-harness-trigger");
      await app.waitFor("id:harness-dialog");
      expectIconSubtree(app, "harness-dialog-icon", true);
      expect(app.texts().join("\n")).toContain(initials);
    } finally {
      app.dispose();
    }
  }
}, 120_000);

test("catalog hints stay free of local paths, credentials and raw error codes", () => {
  const forbidden = [
    "/Users/",
    "/private/",
    "C:\\",
    "token=",
    "Bearer ",
    "api_key",
    "HOST_AUTH_UNAVAILABLE",
    "REFUSED",
    "PROBE_",
    "UNTRUSTED_",
  ];
  let loginHints = 0;
  let installHints = 0;
  for (const entry of harnessCatalog()) {
    for (const raw of [entry.loginHint, entry.installHint]) {
      const hint = (raw ?? "").trim();
      if (hint.length === 0) continue;
      for (const marker of forbidden) {
        expect(hint.includes(marker)).toBe(false);
      }
    }
    if ((entry.loginHint ?? "").trim().length > 0) loginHints++;
    if ((entry.installHint ?? "").trim().length > 0) installHints++;
  }
  expect(loginHints).toBeGreaterThan(0);
  expect(installHints).toBeGreaterThan(0);
});

for (const [width, height] of [[860, 760], [360, 680]] as const) {
  for (const [scenario, field] of [
    ["harness-auth", "loginHint"],
    ["harness-unavailable", "installHint"],
  ] as const) {
    test(`${scenario} hints render below the privacy line at ${width}x${height}`, async () => {
      const app = await launch(scenario, { width, height });
      try {
        await app.waitFor("id:onboarding-harness-unavailable");
        await app.press("id:onboarding-harness-open");
        await app.waitFor("id:harness-dialog");
        const unavailable = app.layout("id:rail-harness-unavailable");
        const privacy = app.layout("id:harness-unavailable-privacy");
        const hints = app.layout("id:harness-unavailable-hints");
        expect(unavailable).not.toBeNull();
        expect(privacy).not.toBeNull();
        expect(hints).not.toBeNull();
        if (!unavailable || !privacy || !hints) throw new Error("missing unavailable layout");
        expect(unavailable.y).toBeLessThan(privacy.y);
        expect(privacy.y).toBeLessThan(hints.y);

        const texts = app.texts();
        const privacyIndex = texts.findIndex((text) =>
          text.includes("已隐藏本地路径、密钥与不可用模型列表。")
        );
        expect(privacyIndex).toBeGreaterThanOrEqual(0);
        const rendered = harnessCatalog()
          .filter((entry) => (entry[field] ?? "").trim().length > 0)
          .slice(0, 3);
        const hintIndexes = rendered
          .map((entry) => texts.findIndex((text) => text.includes((entry[field] ?? "").trim())))
          .filter((index) => index >= 0);
        expect(hintIndexes.length).toBeGreaterThan(0);
        expect(Math.min(...hintIndexes)).toBeGreaterThan(privacyIndex);
      } finally {
        app.dispose();
      }
    }, 60_000);
  }
}
