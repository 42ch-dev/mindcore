// Mounted AC-9 coverage: startup discovery, persistent onboarding/rail visibility,
// shared selection and Storage persistence, refresh, keyboard, narrow layout,
// import-sheet sync and unchanged fail-closed consent.
import { expect, open, test, type App } from "nsh/test";
import { ANALYZED_SENTENCE, DISCOVERING_SENTENCE, EMPTY_SENTENCE, choiceKey } from "./consent";
import { HARNESS_AUTH_MISSING, HARNESS_UNAVAILABLE } from "./harness";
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

test("startup discovery shows the active harness, trust tier and model on onboarding and rail for one target", async () => {
  const app = await launch("harness-single");
  try {
    await app.waitFor("id:onboarding-harness-active");
    await app.waitFor("id:rail-harness-active");
    const texts = app.texts();
    expect(texts).toContain("omp · 纯推理");
    expect(texts).toContain("loopback / synthetic-model");
    expect(app.shows("id:onboarding-harness-select")).toBe(false);
    expect(app.shows("id:onboarding-model-select")).toBe(false);
    expect(app.shows("id:rail-harness-select")).toBe(false);
    expect(app.shows("id:onboarding-harness-refresh")).toBe(true);
    expect(app.shows("id:rail-harness-refresh")).toBe(true);
    await app.waitUntil(() => app.storage().selectedKey === PURE_KEY);
    await createMind(app);
    const station = await readStation(app);
    expect(station.runs).toEqual([]);
    expect(station.sent).toEqual([]);
    expect(station.production.documentCount).toBe(0);
  } finally {
    app.dispose();
  }
}, 30_000);

test("onboarding, rail, storage and the import sheet share one selection without sending", async () => {
  const app = await launch("harness-multi");
  try {
    await app.waitFor("id:onboarding-harness-active");
    await app.waitFor("id:rail-harness-active");
    expect(app.shows("id:onboarding-harness-select")).toBe(true);
    expect(app.shows("id:onboarding-model-select")).toBe(false);
    expect(app.shows("id:rail-harness-select")).toBe(true);

    // Onboarding switches harness; the rail and Storage follow.
    await app.press("id:onboarding-harness-select");
    await app.press("text:codex · 零工具结构化");
    await app.waitFor("id:onboarding-model-select");
    await app.waitUntil(() => app.storage().selectedKey === DEFAULT_KEY);
    expect(app.texts().filter((text) => text === "codex · 零工具结构化").length).toBeGreaterThanOrEqual(4);

    // Onboarding switches model; both surfaces name the exact model.
    await app.press("id:onboarding-model-select");
    await app.press("text:openai / gpt-6-luna");
    await app.waitUntil(() => app.storage().selectedKey === LUNA_KEY);
    expect(app.texts()).toContain("openai / gpt-6-luna");

    // The rail switches harness and model through the same shared key.
    await app.press("id:rail-model-select");
    await app.press("text:默认模型");
    await app.waitUntil(() => app.storage().selectedKey === DEFAULT_KEY);
    expect(app.texts()).toContain("默认模型");
    await app.press("id:rail-model-select");
    await app.press("text:openai / gpt-6-luna");
    await app.waitUntil(() => app.storage().selectedKey === LUNA_KEY);

    await createMind(app);
    await app.waitFor("id:rail-harness-active");
    await selectFolder(app);
    await app.waitUntil(() => !app.texts().includes(DISCOVERING_SENTENCE));
    // The sheet opens on the shared selection and names the exact Tier 2 target.
    expect(app.texts()).toContain("codex · 零工具结构化");
    expect(app.texts()).toContain("openai / gpt-6-luna");
    const sentences = app.texts().filter((text) => text.includes("同意后，这"));
    expect(sentences.length).toBe(1);
    expect(sentences[0]).toContain("将通过 codex 以零工具权限模式（denyAll）和模型 openai / gpt-6-luna 读取");
    expect(sentences[0]).not.toContain("first.invalid");

    // A choice made in the sheet updates Storage and the persistent rail selection.
    await app.press("id:model-select");
    await app.press("text:默认模型");
    await app.waitUntil(() => app.storage().selectedKey === DEFAULT_KEY);
    const updated = app.texts().filter((text) => text.includes("同意后，这"));
    expect(updated.length).toBe(1);
    expect(updated[0]).toContain("模型 codex 的默认模型");
    await app.press("id:sheet-close");
    await app.waitFor("id:sheet-close", { state: "gone" });
    await app.waitFor("id:rail-model-active");
    expect(app.texts()).toContain("默认模型");

    // Selecting a preference and closing the sheet never authorizes a disclosure or run.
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
    await restored.waitFor("id:onboarding-harness-active");
    await restored.waitFor("id:rail-harness-active");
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
    await stale.waitFor("id:onboarding-harness-active");
    expect(stale.texts()).toContain("omp · 纯推理");
    expect(stale.texts()).toContain("loopback / synthetic-model");
    await stale.waitUntil(() => stale.storage().selectedKey === PURE_KEY);
  } finally {
    stale.dispose();
  }
}, 30_000);

test("auth-missing and unavailable harness states are sanitized and keep 重新检测", async () => {
  const auth = await launch("harness-auth");
  try {
    await auth.waitFor("id:onboarding-harness-unavailable");
    await auth.waitFor("id:rail-harness-unavailable");
    const text = auth.texts().join(" ");
    expect(auth.texts()).toContain(HARNESS_AUTH_MISSING);
    expect(text).not.toContain("HOST_AUTH_UNAVAILABLE");
    expect(text).not.toContain("/private");
    expect(auth.shows("id:onboarding-harness-refresh")).toBe(true);
    expect(auth.shows("id:rail-harness-refresh")).toBe(true);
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
  } finally {
    unavailable.dispose();
  }
}, 30_000);

test("重新检测 refreshes offered harnesses and recovers from an auth-missing runtime", async () => {
  const refreshed = await launch("harness-refresh");
  try {
    await refreshed.waitFor("id:onboarding-harness-active");
    expect(refreshed.shows("id:onboarding-harness-select")).toBe(false);
    await refreshed.press("id:onboarding-harness-refresh");
    await refreshed.waitFor("id:onboarding-harness-select");
    await refreshed.waitFor("id:onboarding-harness-active");
    expect(refreshed.texts()).toContain("omp · 纯推理");
  } finally {
    refreshed.dispose();
  }
  const recovered = await launch("harness-recover");
  try {
    await recovered.waitFor("id:onboarding-harness-unavailable");
    expect(recovered.texts()).toContain(HARNESS_AUTH_MISSING);
    await recovered.press("id:onboarding-harness-refresh");
    await recovered.waitFor("id:onboarding-harness-active");
    expect(recovered.texts()).toContain("omp · 纯推理");
    expect(recovered.shows("id:onboarding-harness-select")).toBe(true);
    await recovered.waitUntil(() => recovered.storage().selectedKey === PURE_KEY);
  } finally {
    recovered.dispose();
  }
}, 30_000);

test("keyboard focus reaches the onboarding refresh and harness picker", async () => {
  const app = await launch("harness-refresh");
  try {
    await app.waitFor("id:onboarding-harness-active");
    await app.type("id:name", NAME);
    // Reverse tab order from 名称: 重新检测, then (after refresh adds it) the harness picker.
    await app.keyboard.press("shift+tab");
    await app.keyboard.press("enter");
    await app.waitFor("id:onboarding-harness-select");
    expect(app.shows("id:onboarding-harness-select")).toBe(true);
    await app.type("id:name", "追加");
    await app.keyboard.press("shift+tab");
    await app.keyboard.press("shift+tab");
    await app.keyboard.press("enter");
    expect(app.texts()).toContain("codex · 零工具结构化");
  } finally {
    app.dispose();
  }
}, 30_000);

test("narrow layout keeps a compact rail trigger, dialog controls unclipped and keyboard operable", async () => {
  const app = await launch("harness-multi", { width: 360, height: 680 });
  try {
    await app.waitFor("id:onboarding-harness-active");
    await app.waitFor("id:rail-harness-trigger");
    expect(app.texts()).toContain("omp · 纯推理 · loopback / synthetic-model");
    expect(app.accessibility("id:rail-harness-trigger")?.label).toBe(
      "分析工具与模型：omp · 纯推理 · loopback / synthetic-model",
    );
    expect(app.shows("label:分析工具与模型：omp · 纯推理 · loopback / synthetic-model")).toBe(true);
    for (const id of ["rail-harness-trigger", "rail-harness-trigger-text"]) {
      const frame = app.layout(`id:${id}`);
      expect(frame?.clipped).toBe(false);
      expect(frame !== null && frame.x >= 0 && frame.x + frame.width <= 360).toBe(true);
    }
    expect(app.layout("id:rail-harness-trigger")?.clipped).toBe(false);
    expect(app.layout("id:onboarding-harness-active")?.clipped).toBe(false);
    expect(app.layout("id:onboarding-harness-select")?.clipped).toBe(false);

    // Keyboard reaches the compact trigger from 名称 and opens the dialog.
    await app.type("id:name", NAME);
    await app.keyboard.press("shift+tab");
    await app.keyboard.press("shift+tab");
    await app.keyboard.press("shift+tab");
    await app.keyboard.press("enter");
    await app.waitFor("id:harness-dialog");
    await app.waitFor("id:rail-harness-active");
    for (const id of ["rail-harness-select", "rail-harness-refresh", "rail-harness-active"]) {
      expect(app.layout(`id:${id}`)?.clipped).toBe(false);
    }
    await app.press("id:rail-harness-select");
    await app.press("text:codex · 零工具结构化");
    await app.waitFor("id:rail-model-select");
    await app.press("id:rail-model-select");
    await app.press("text:openai / gpt-6-luna");
    await app.waitUntil(() => app.storage().selectedKey === LUNA_KEY);
    expect(app.texts()).toContain("openai / gpt-6-luna");
    await app.press("id:rail-harness-refresh");
    await app.waitFor("id:rail-harness-active");
    await app.press("id:harness-dialog-close");
    await app.waitFor("id:harness-dialog", { state: "gone" });
    await app.waitFor("id:rail-harness-trigger");
    expect(app.layout("id:rail-harness-trigger")?.clipped).toBe(false);
    expect(app.texts()).toContain("codex · 零工具结构化");
    expect(app.texts()).toContain("codex · 零工具结构化 · openai / gpt-6-luna");
    expect(app.accessibility("id:rail-harness-trigger")?.label).toBe(
      "分析工具与模型：codex · 零工具结构化 · openai / gpt-6-luna",
    );
    for (const id of ["rail-harness-trigger", "rail-harness-trigger-text"]) {
      const frame = app.layout(`id:${id}`);
      expect(frame?.clipped).toBe(false);
      expect(frame !== null && frame.x >= 0 && frame.x + frame.width <= 360).toBe(true);
    }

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
    await app.waitFor("id:onboarding-harness-discovering");
    expect(app.texts()).toContain(DISCOVERING_SENTENCE);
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
      await app.waitFor("id:rail-harness-active");
      await app.press("id:rail-harness-select");
      await app.press("text:codex · 零工具结构化");
      await app.waitFor("id:rail-model-select");
      await app.press("id:rail-model-select");
      await app.press("text:openai / gpt-6-luna");
      await app.waitUntil(() => app.storage().selectedKey === LUNA_KEY);

      await createMind(app);
      await app.waitFor("id:rail-harness-active");
      await app.press("id:open-import");
      await app.waitFor("id:pick-folder");
      await app.press("id:pick-folder");
      await app.waitUntil(() => app.texts().includes(expected));

      expect(app.shows("id:consent-confirm")).toBe(false);
      expect(app.shows("id:rail-harness-unavailable")).toBe(false);
      expect(app.shows("id:rail-harness-active")).toBe(true);
      expect(app.texts()).not.toContain(HARNESS_UNAVAILABLE);
      expect(app.texts()).toContain("codex · 零工具结构化");
      expect(app.texts()).toContain("openai / gpt-6-luna");
      expect(app.storage().selectedKey).toBe(LUNA_KEY);

      await app.press("id:sheet-close");
      await app.waitFor("id:sheet-close", { state: "gone" });
      expect(app.shows("id:rail-harness-active")).toBe(true);
      expect(app.texts()).toContain("openai / gpt-6-luna");
    } finally {
      app.dispose();
    }
  }
}, 60_000);
