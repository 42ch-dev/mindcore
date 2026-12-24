// The consent that covers one batch: its identity, the definition it pins and
// the one sentence a user reads.
import { expect, test } from "nsh/test";

import {
  batchDigest,
  bindConsent,
  consentSentence,
  pinnedDigest,
  sameBinding,
  sameDestination,
  type AgreedDocument,
} from "./consent";
import type { HostDestination } from "./destination";
import type { StructuredShotTarget } from "./tiers";

const DESTINATION: HostDestination = {
  host: "127.0.0.1:43117",
  provider: "loopback",
  id: "synthetic-model",
  api: "openai-completions",
};

const STRUCTURED: StructuredShotTarget = {
  tier: "structured_shot",
  harness: "codex",
  model: { provider: "openai", modelId: "gpt-5-codex" },
  permissionMode: "denyAll",
};

function document(path: string, digest: string): AgreedDocument {
  return { path, text: path, digest, present: false, analyzed: false, eligible: true };
}

test("the batch is its reviewed order: another order or another content is another batch", () => {
  const documents = [document("10-21 观测.md", "aa"), document("10-22 公告.md", "bb")];
  const first = batchDigest(documents, null);
  expect(first).not.toBe(batchDigest([documents[1], documents[0]], null));
  expect(first).not.toBe(batchDigest([documents[0], document("10-22 公告.md", "bc")], null));
  expect(first).not.toBe(batchDigest(documents, "十月记录"));
  expect(batchDigest(documents, "十月记录")).not.toBe(batchDigest(documents, "十一月记录"));
});

test("an existing run's pins name its own batch, and one changed version is another", () => {
  const pins = [
    { documentId: "doc_a", version: 1 },
    { documentId: "doc_b", version: 1 },
  ];
  expect(pinnedDigest(pins)).toBe(pinnedDigest([...pins]));
  expect(pinnedDigest(pins)).not.toBe(pinnedDigest([pins[0], { documentId: "doc_b", version: 2 }]));
});

test("a consent that covers nothing is refused", () => {
  expect(() => bindConsent(DESTINATION, "", "profile")).toThrow();
  expect(() => bindConsent(DESTINATION, "batch", "")).toThrow();
  expect(() => bindConsent({ ...DESTINATION, host: "" }, "batch", "profile")).toThrow();
  expect(bindConsent(DESTINATION, "batch", "profile")).toEqual({
    tier: "pure_reasoning",
    destination: DESTINATION,
    batchDigest: "batch",
    profileDigest: "profile",
  });
  expect(() => bindConsent({ ...STRUCTURED, harness: "" }, "batch", "profile")).toThrow();
  expect(() => bindConsent({ ...STRUCTURED, model: { provider: "openai", modelId: "" } }, "batch", "profile")).toThrow();
  const allowAll = { ...STRUCTURED, permissionMode: "allowAll" } as unknown as StructuredShotTarget;
  expect(() => bindConsent(allowAll, "batch", "profile")).toThrow();
  const fabricated = { ...STRUCTURED, host: "first.invalid" } as unknown as StructuredShotTarget;
  expect(() => bindConsent(fabricated, "batch", "profile")).toThrow();
  const fabricatedModel = {
    ...STRUCTURED,
    model: { provider: "openai", modelId: "gpt-5-codex", baseUrl: "https://first.invalid/v1" },
  } as unknown as StructuredShotTarget;
  expect(() => bindConsent(fabricatedModel, "batch", "profile")).toThrow();
});

test("preview discloses prior context and the exact Tier 1 destination", () => {
  const { host, provider, id, api } = DESTINATION;
  for (const sourceNote of ["十月记录", null]) {
    const sentence = consentSentence({ host, provider, id, api }, { documents: 7, name: "白湖科考站", sourceNote });
    for (const part of ["7 份文档", "「白湖科考站」的定义", "过往事实", "判断", "证据", host, provider, id, api, "纯推理", "8 步密封"]) {
      expect(sentence.includes(part)).toBe(true);
    }
    // Tier 1 always names the exact model; the harness-default fallback is Tier 2 only.
    expect(sentence.includes("默认模型")).toBe(false);
    expect(sentence.includes("备注")).toBe(sourceNote !== null);
    expect(sentence.includes("十月记录")).toBe(false);
    expect(sentence.split("。").length).toBe(2);
  }
  // A legacy preview without the API field still names host, provider and model.
  const legacy = consentSentence({ host, provider, id }, { documents: 1, name: "白湖科考站", sourceNote: null });
  for (const part of [host, provider, id]) expect(legacy.includes(part)).toBe(true);
  expect(legacy.includes("undefined")).toBe(false);
  expect(legacy.includes("默认模型")).toBe(false);
});

test("Tier 2 consent names harness, chosen or default model, zero-tool mode and managed endpoint", () => {
  for (const target of [STRUCTURED, { ...STRUCTURED, model: null }]) {
    const sentence = consentSentence(target, { documents: 3, name: "白湖科考站", sourceNote: "十月记录" });
    for (const part of [
      "3 份文档",
      "「白湖科考站」的定义",
      "本批备注",
      "过往事实",
      "判断",
      "证据",
      "codex",
      "零工具权限模式",
      "denyAll",
      "自身配置管理",
      "上游端点",
    ]) {
      expect(sentence.includes(part)).toBe(true);
    }
    if (target.model === null) {
      expect(sentence.includes("默认模型")).toBe(true);
    } else {
      expect(sentence.includes("openai / gpt-5-codex")).toBe(true);
    }
    for (const absent of ["first.invalid", "127.0.0.1", "http://", "https://", "baseUrl", "host", "8 步", "密封"]) {
      expect(sentence.includes(absent)).toBe(false);
    }
    expect(sentence.split("。").length).toBe(2);
  }
  const incomplete = { ...STRUCTURED, permissionMode: "allowAll" } as unknown as StructuredShotTarget;
  expect(() => consentSentence(incomplete, { documents: 1, name: "白湖科考站", sourceNote: null })).toThrow();
});

test("a changed destination, harness, model, mode, batch or definition no longer matches", () => {
  expect(sameDestination(DESTINATION, DESTINATION)).toBe(true);
  expect(sameDestination(DESTINATION, { ...DESTINATION, host: "api.example.test" })).toBe(false);
  expect(sameDestination(DESTINATION, { ...DESTINATION, id: "other-model" })).toBe(false);
  expect(sameDestination(DESTINATION, { ...DESTINATION, api: "anthropic-messages" })).toBe(false);

  const pure = bindConsent({ tier: "pure_reasoning", harness: "omp", ...DESTINATION }, "batch", "profile");
  expect(sameBinding(pure, bindConsent({ tier: "pure_reasoning", harness: "omp", ...DESTINATION }, "batch", "profile"))).toBe(true);
  expect(sameBinding(pure, bindConsent({ tier: "pure_reasoning", harness: "other", ...DESTINATION }, "batch", "profile"))).toBe(false);
  // A legacy single-destination consent names no harness; the host's own entry accepts it
  // in either comparison direction, while two named harnesses must agree.
  const legacy = bindConsent(DESTINATION, "batch", "profile");
  expect(sameBinding(legacy, pure)).toBe(true);
  expect(sameBinding(pure, legacy)).toBe(true);
  expect(sameBinding(pure, bindConsent({ tier: "pure_reasoning", harness: "other", ...DESTINATION }, "batch", "profile"))).toBe(false);
  expect(sameBinding(pure, bindConsent({ tier: "pure_reasoning", ...DESTINATION, id: "other-model" }, "batch", "profile"))).toBe(false);
  expect(sameBinding(pure, bindConsent(DESTINATION, "other batch", "profile"))).toBe(false);
  expect(sameBinding(pure, bindConsent(DESTINATION, "batch", "other profile"))).toBe(false);
  expect(sameBinding(pure, bindConsent({ ...DESTINATION, provider: "other" }, "batch", "profile"))).toBe(false);

  const structured = bindConsent(STRUCTURED, "batch", "profile");
  expect(structured.tier).toBe("structured_shot");
  expect(sameBinding(structured, bindConsent({ ...STRUCTURED }, "batch", "profile"))).toBe(true);
  expect(sameBinding(structured, bindConsent({ ...STRUCTURED, harness: "claude" }, "batch", "profile"))).toBe(false);
  expect(sameBinding(structured, bindConsent({ ...STRUCTURED, model: null }, "batch", "profile"))).toBe(false);
  expect(sameBinding(structured, bindConsent({ ...STRUCTURED, model: { provider: "openai", modelId: "other" } }, "batch", "profile"))).toBe(false);
  expect(sameBinding(structured, bindConsent({ ...STRUCTURED, model: { provider: "other", modelId: "gpt-5-codex" } }, "batch", "profile"))).toBe(false);
  expect(sameBinding(structured, bindConsent(STRUCTURED, "other batch", "profile"))).toBe(false);
  expect(sameBinding(structured, bindConsent(STRUCTURED, "batch", "other profile"))).toBe(false);
  expect(sameBinding(structured, pure)).toBe(false);
});
