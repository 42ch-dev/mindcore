import { expect, test } from "nsh/test";
import {
  checkPrelude,
  DestinationChanged,
  HostRefusal,
  sendRolePrompt,
  type HostConsent,
} from "./prelude";

type Record_ = Record<string, unknown>;

const consent: HostConsent = {
  provider: "loopback",
  modelId: "synthetic-model",
  api: "openai-completions",
  baseUrl: "http://127.0.0.1:43117/v1",
};

function model(overrides: Record_ = {}): Record_ {
  return {
    provider: consent.provider,
    id: consent.modelId,
    api: consent.api,
    baseUrl: consent.baseUrl,
    ...overrides,
  };
}

function state(overrides: Record_ = {}): Record_ {
  return {
    systemPrompt: [],
    dumpTools: [],
    messageCount: 0,
    model: model(),
    ...overrides,
  };
}

function models(list: unknown[] = [model()]): Record_ {
  return { models: list };
}

test("accepts the exact empty, pinned state", () => {
  const decision = checkPrelude(state(), models(), consent);
  expect(decision.ok).toBe(true);
  if (decision.ok) {
    expect(decision.value.systemPrompt).toEqual([]);
    expect(decision.value.tools).toEqual([]);
    expect(decision.value.messageCount).toBe(0);
    expect(decision.value.available).toEqual(["loopback/synthetic-model"]);
  }
});

test("a missing field is a refusal, not an empty set", () => {
  const decisions = [
    checkPrelude(state({ systemPrompt: undefined }), models(), consent),
    checkPrelude(state({ dumpTools: undefined }), models(), consent),
    checkPrelude(state({ messageCount: undefined }), models(), consent),
    checkPrelude(state({ model: undefined }), models(), consent),
    checkPrelude(undefined, models(), consent),
    checkPrelude(state(), undefined, consent),
    checkPrelude(state(), { models: undefined }, consent),
  ];
  for (const decision of decisions) {
    expect(decision.ok).toBe(false);
  }
});

test("ambient system prompt, tools or history refuse", () => {
  const decisions = [
    checkPrelude(state({ systemPrompt: [{ type: "text", text: "ambient" }] }), models(), consent),
    checkPrelude(state({ dumpTools: [{ name: "bash" }] }), models(), consent),
    checkPrelude(state({ messageCount: 1 }), models(), consent),
  ];
  for (const decision of decisions) {
    expect(decision.ok).toBe(false);
  }
});

test("a destination that differs from the consent refuses", () => {
  for (const field of ["provider", "id", "api", "baseUrl"] as const) {
    const changed = model({ [field]: "other" });
    const decisions = [
      checkPrelude(state({ model: changed }), models([changed]), consent),
      checkPrelude(state(), models([changed]), consent),
    ];
    for (const decision of decisions) {
      expect(decision.ok).toBe(false);
    }
  }
});

test("only an agreed single replacement requires new consent, even for a path change", () => {
  for (const update of [
    { provider: "other" },
    { id: "other" },
    { api: "other" },
    { baseUrl: "http://127.0.0.1:43118/v1" },
    { baseUrl: `${consent.baseUrl}/not-approved` },
  ]) {
    const replacement = model(update);
    const decision = checkPrelude(state({ model: replacement }), models([replacement]), consent);
    const writes: string[] = [];
    try {
      sendRolePrompt((line) => writes.push(line), decision, "p1", '{"a":1}');
      throw new Error("sent to a changed destination");
    } catch (error) {
      expect(error instanceof DestinationChanged).toBe(true);
      expect(error instanceof HostRefusal).toBe(true);
      expect((error as Error).message).toBe("the session destination differs from the consent");
    }
    expect(writes).toEqual([]);
  }
});

test("unverified replacements are close-only, not a destination to approve", () => {
  const changed = model({ id: "other" });
  const snapshot = state({ model: changed });
  const decisions = [
    checkPrelude(snapshot, undefined, consent),
    checkPrelude(snapshot, models([]), consent),
    checkPrelude(snapshot, models([changed, model()]), consent),
    checkPrelude(snapshot, models(), consent),
    checkPrelude(state(), models([changed]), consent),
    checkPrelude({ ...snapshot, dumpTools: undefined }, models([changed]), consent),
  ];
  for (const update of [{ id: "" }, { provider: null }, { api: 1 }, { baseUrl: "not a URL" }]) {
    const invalid = model(update);
    decisions.push(checkPrelude(state({ model: invalid }), models([invalid]), consent));
  }
  for (const decision of decisions) {
    if (decision.ok) throw new Error("accepted an unverified destination");
    expect(decision.refusal instanceof HostRefusal).toBe(true);
    expect(decision.refusal instanceof DestinationChanged).toBe(false);
  }
});

test("the model list must hold the pinned model alone", () => {
  const decisions = [
    checkPrelude(state(), models([]), consent),
    checkPrelude(state(), models([model(), model()]), consent),
    checkPrelude(state(), models([model({ id: "other-model" })]), consent),
  ];
  for (const decision of decisions) {
    expect(decision.ok).toBe(false);
  }
});

test("an invalid prelude writes no prompt at all", () => {
  const writes: string[] = [];
  const invalid = checkPrelude(
    state({ systemPrompt: [{ type: "text", text: "ambient" }] }),
    models(),
    consent,
  );
  expect(() => sendRolePrompt((line) => writes.push(line), invalid, "p1", '{"a":1}')).toThrow(
    "system prompt is not explicitly empty",
  );
  expect(writes.length).toBe(0);
});

test("a valid prelude writes exactly one prompt frame", () => {
  const writes: string[] = [];
  const decision = checkPrelude(state(), models(), consent);
  const prepared = sendRolePrompt((line) => writes.push(line), decision, "p1", '{"a":1}');
  expect(prepared.available).toEqual(["loopback/synthetic-model"]);
  expect(writes.length).toBe(1);
  expect(JSON.parse(writes[0])).toEqual({ id: "p1", type: "prompt", message: '{"a":1}' });
});

test("a message with a literal @ is not written", () => {
  const writes: string[] = [];
  const decision = checkPrelude(state(), models(), consent);
  expect(() => sendRolePrompt((line) => writes.push(line), decision, "p1", '{"a":"@"}')).toThrow();
  expect(writes.length).toBe(0);
});
