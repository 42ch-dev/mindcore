import { expect, test } from "nsh/test";
import { DISCOVERING_SENTENCE, choiceKey, type ConsentChoice } from "./consent";
import {
  HARNESS_AUTH_MISSING,
  HARNESS_UNAVAILABLE,
  HARNESS_UNTRUSTED,
  SELECTED_KEY_STORAGE,
  harnessSentence,
  harnessViewOf,
  memoryPreferences,
} from "./harness";

const pure: ConsentChoice = {
  entry: "omp",
  tier: "pure_reasoning",
  target: {
    tier: "pure_reasoning",
    harness: "omp",
    host: "first.invalid",
    provider: "loopback",
    id: "synthetic-model",
    api: "openai-completions",
  },
};

const codexDefault: ConsentChoice = {
  entry: "codex",
  tier: "structured_shot",
  target: { tier: "structured_shot", harness: "codex", model: null, permissionMode: "denyAll" },
};

const luna: ConsentChoice = {
  entry: "codex",
  tier: "structured_shot",
  target: {
    tier: "structured_shot",
    harness: "codex",
    model: { provider: "openai", modelId: "gpt-6-luna" },
    permissionMode: "denyAll",
  },
};

test("harness view always names the active harness, trust tier and model even for one choice", () => {
  const view = harnessViewOf(false, { choices: [pure] }, null);
  expect(view.status).toBe("ready");
  expect(view.sentence).toBe("");
  expect(view.activeHarness).toBe("omp · 纯推理");
  expect(view.activeModel).toBe("loopback / synthetic-model");
  expect(view.selector.visible).toBe(false);
  expect(view.selector.harnesses).toHaveLength(1);
  expect(view.selector.models).toHaveLength(1);
  expect(view.selector.selectedKey).toBe(choiceKey(pure));
});

test("harness view prefers the persisted target, falls back from stale keys and exposes every switcher", () => {
  const offer = { choices: [codexDefault, luna, pure] };
  const kept = harnessViewOf(false, offer, choiceKey(luna));
  expect(kept.activeHarness).toBe("codex · 零工具结构化");
  expect(kept.activeModel).toBe("openai / gpt-6-luna");
  expect(kept.selector.harnesses.map((harness) => harness.entry)).toEqual(["codex", "omp"]);
  expect(kept.selector.models.map((model) => model.label)).toEqual(["默认模型", "openai / gpt-6-luna"]);

  const stale = harnessViewOf(false, offer, JSON.stringify(["structured_shot", "gone", "codex", null, null, "denyAll"]));
  expect(stale.activeHarness).toBe("omp · 纯推理");
  expect(stale.activeModel).toBe("loopback / synthetic-model");
  expect(stale.selector.selectedKey).toBe(choiceKey(pure));

  const codexOnly = harnessViewOf(false, { choices: [codexDefault, luna] }, null);
  expect(codexOnly.activeHarness).toBe("codex · 零工具结构化");
  expect(codexOnly.activeModel).toBe("默认模型");
  expect(codexOnly.selector.models.map((model) => model.label)).toEqual(["默认模型", "openai / gpt-6-luna"]);
  expect(codexOnly.selector.visible).toBe(true);
});

test("harness view renders discovering and sanitized unavailable/auth-missing states without host details", () => {
  const discovering = harnessViewOf(true, { choices: [pure] }, null);
  expect(discovering.status).toBe("discovering");
  expect(discovering.sentence).toBe(DISCOVERING_SENTENCE);
  expect(discovering.activeHarness).toBe(null);
  expect(discovering.activeModel).toBe(null);

  const auth = harnessViewOf(false, { choices: [], failure: "HOST_AUTH_UNAVAILABLE" }, null);
  expect(auth.status).toBe("unavailable");
  expect(auth.sentence).toBe(HARNESS_AUTH_MISSING);
  expect(auth.sentence).not.toContain("HOST_AUTH_UNAVAILABLE");

  const unknown = harnessViewOf(false, { choices: [], failure: "REFUSED /private/host?token=secret" }, null);
  expect(unknown.status).toBe("unavailable");
  expect(unknown.sentence).toBe(HARNESS_UNAVAILABLE);
  expect(unknown.sentence).not.toContain("/private");
  expect(unknown.sentence).not.toContain("token=");
  expect(harnessSentence("UNTRUSTED_FILE")).toBe(HARNESS_UNTRUSTED);
  expect(harnessSentence(null)).toBe(HARNESS_UNAVAILABLE);
  expect(harnessSentence("PROBE_FAILED", "probe_timeout")).toContain("超时");
  expect(harnessSentence("PROBE_FAILED", "probe_timeout")).not.toContain("probe_timeout");
  expect(harnessSentence("PROBE_FAILED", "/private/path" as never)).not.toContain("/private");
  const timedOut = harnessViewOf(false, { choices: [], failure: "PROBE_FAILED", failureReason: "probe_timeout" }, null);
  expect(timedOut.status).toBe("unavailable");
  expect(timedOut.sentence).toContain("超时");
  expect(timedOut.sentence).not.toContain("PROBE_FAILED");
});

test("the persisted preference key round-trips through a preference store", async () => {
  expect(SELECTED_KEY_STORAGE).toBe("selectedKey");
  const store = memoryPreferences();
  expect(await store.get()).toBe(null);
  await store.set(choiceKey(luna));
  expect(await store.get()).toBe(choiceKey(luna));
  expect(store.value).toBe(choiceKey(luna));
});
