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

const DESTINATION: HostDestination = {
  host: "127.0.0.1:43117",
  provider: "loopback",
  id: "synthetic-model",
  api: "openai-completions",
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
    destination: DESTINATION,
    batchDigest: "batch",
    profileDigest: "profile",
  });
});

test("preview discloses prior context and the destination using only display fields", () => {
  const { host, provider, id } = DESTINATION;
  for (const sourceNote of ["十月记录", null]) {
    const sentence = consentSentence({ host, provider, id }, { documents: 7, name: "白湖科考站", sourceNote });
    for (const part of ["7 份文档", "「白湖科考站」的定义", "过往事实", "判断", "证据", host, provider, id]) {
      expect(sentence.includes(part)).toBe(true);
    }
    expect(sentence.includes("备注")).toBe(sourceNote !== null);
    expect(sentence.includes("十月记录")).toBe(false);
  }
});

test("a changed host, batch or definition no longer matches the consent", () => {
  const binding = bindConsent(DESTINATION, "batch", "profile");
  expect(sameDestination(binding.destination, DESTINATION)).toBe(true);
  expect(sameDestination(binding.destination, { ...DESTINATION, host: "api.example.test" })).toBe(
    false,
  );
  expect(
    sameDestination(binding.destination, { ...DESTINATION, id: "other-model" }),
  ).toBe(false);
  expect(sameBinding(binding, bindConsent(DESTINATION, "batch", "profile"))).toBe(true);
  expect(sameBinding(binding, bindConsent(DESTINATION, "other batch", "profile"))).toBe(false);
  expect(sameBinding(binding, bindConsent(DESTINATION, "batch", "other profile"))).toBe(false);
  expect(
    sameBinding(binding, bindConsent({ ...DESTINATION, provider: "other" }, "batch", "profile")),
  ).toBe(false);
});
