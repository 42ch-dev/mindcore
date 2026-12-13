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
  const first = batchDigest([document("10-21 观测.md", "aa"), document("10-22 公告.md", "bb")]);
  expect(first).toBe(batchDigest([document("10-21 观测.md", "aa"), document("10-22 公告.md", "bb")]));
  expect(first).not.toBe(
    batchDigest([document("10-22 公告.md", "bb"), document("10-21 观测.md", "aa")]),
  );
  expect(first).not.toBe(
    batchDigest([document("10-21 观测.md", "aa"), document("10-22 公告.md", "bc")]),
  );
  expect(batchDigest([])).toBe(batchDigest([]));
  expect(/^[0-9a-f]{64}$/.test(first)).toBe(true);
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

test("the sentence names host, provider and model together, and the material sent", () => {
  const binding = bindConsent(DESTINATION, batchDigest([document("a.md", "aa")]), "profile");
  expect(
    consentSentence(binding, { documents: 7, name: "白湖科考站", sourceNote: "十月记录" }),
  ).toBe(
    "同意后，这 7 份文档、「白湖科考站」的定义和本批备注将发送到 127.0.0.1:43117 上的 loopback / synthetic-model。",
  );
  // Without a note the sentence names none, so it never claims material that is not sent.
  expect(consentSentence(binding, { documents: 1, name: "白湖", sourceNote: null })).toBe(
    "同意后，这 1 份文档和「白湖」的定义将发送到 127.0.0.1:43117 上的 loopback / synthetic-model。",
  );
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
