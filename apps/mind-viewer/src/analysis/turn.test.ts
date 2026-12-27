// One role call: the library's request forwarded verbatim, the completed turn
// parsed once, and every other ending answered as the failed reply the library
// retries — with a destination refusal kept apart because nothing was sent.
import { expect, test } from "nsh/test";
import type { RoleRequest } from "mindcore";

import {
  DestinationChanged,
  HubRefusal,
  type HostTurn,
  type ResolvedDestination,
  type RoleFrameRequest,
} from "../reasoning/hub";
import type { StructuredShotTarget } from "./tiers";
import { answerRequest, type TurnHost } from "./turn";

const SCHEMA = {
  type: "object",
  properties: { answer: { type: "string", minLength: 1 } },
  required: ["answer"],
  additionalProperties: false,
};

const REQUEST: RoleRequest = {
  callId: "call-access-1",
  documentId: "doc_one",
  role: "access",
  systemPrompt: "the library's own methodology",
  outputSchema: SCHEMA,
  payload: '{"leg":"access","document_head":"# 观测\\n"}',
};

const STRUCTURED: StructuredShotTarget = {
  tier: "structured_shot",
  harness: "codex",
  model: { provider: "loopback", modelId: "synthetic-model" },
  permissionMode: "denyAll",
};

interface FakeHost extends TurnHost {
  readonly frames: { callId: string | undefined; request: RoleFrameRequest }[];
  readonly closed: boolean;
}

/** A host whose one turn is answered by `turn`, or throws what `turn` throws. */
function hostOf(
  turn: (callId: string | undefined) => Promise<HostTurn>,
  structured?: StructuredShotTarget,
): FakeHost {
  const frames: { callId: string | undefined; request: RoleFrameRequest }[] = [];
  const prepared: ResolvedDestination = {
    provider: "loopback",
    modelId: "synthetic-model",
    api: "openai-completions",
    baseUrl: "http://127.0.0.1:43117/v1",
  };
  let closed = false;
  return {
    frames,
    ...(structured === undefined ? {} : { structured }),
    get closed() {
      return closed;
    },
    async prepare() {
      return prepared;
    },
    async prompt(request, callId) {
      frames.push({ callId, request });
      return turn(callId);
    },
    close() {
      closed = true;
    },
  };
}

function completed(text: string, delivery: "blocked" | "sent" = "sent"): HostTurn {
  return {
    text,
    delivery,
    stopReason: "end_turn",
    frames: [],
  };
}

test("the turn forwards the request's own frame and call, and keeps a valid output", async () => {
  const host = hostOf(async () => completed('{"answer":"experienced"}'));
  const result = await answerRequest(host, REQUEST);
  expect(result).toEqual({
    kind: "reply",
    reply: { kind: "output", value: { answer: "experienced" }, detail: null },
    delivery: "sent",
  });
  // The payload, prompt and schema are the library's; the driver authored none of them.
  expect(host.frames.length).toBe(1);
  expect(host.frames[0].callId).toBe("call-access-1");
  expect(host.frames[0].request).toEqual({
    systemPrompt: REQUEST.systemPrompt,
    outputSchema: REQUEST.outputSchema,
    payload: REQUEST.payload,
  });
}, 30_000);

test("a reply that is not one JSON document is a failed call, never a repair", async () => {
  const host = hostOf(async () => completed('```json\n{"answer":"x"}\n```'));
  const result = await answerRequest(host, REQUEST);
  expect(result.kind).toBe("reply");
  if (result.kind === "reply") {
    expect(result.reply.kind).toBe("failed");
    expect(result.reply.value).toBeNull();
    expect(result.written).toBe(true);
    expect(result.delivery).toBe("sent");
  }
}, 30_000);

test("a reply outside the schema is a failed call", async () => {
  for (const text of ['{"answer":""}', '{"answer":"x","extra":1}', '{"other":"x"}', "[]"]) {
    const host = hostOf(async () => completed(text));
    const result = await answerRequest(host, REQUEST);
    expect(result.kind === "reply" && result.reply.kind).toBe("failed");
  }
}, 30_000);

test("an abort, a stream end or a foreign identity is a failed call the library retries", async () => {
  for (const message of [
    "the prompt ended aborted",
    "the omp process exited",
    "the assistant identity differs from the consent",
    "Authorization: Bearer private-token; /private/path?key=private-query",
  ]) {
    const host = hostOf(async () => {
      throw new Error(message);
    });
    const result = await answerRequest(host, REQUEST);
    expect(result.kind === "reply" && result.reply.kind === "failed" && result.delivery === "blocked").toBe(true);
    expect(JSON.stringify(result).includes(message)).toBe(false);
    expect(JSON.stringify(result).includes("private-")).toBe(false);
  }
}, 30_000);

test("a destination the host refuses sends nothing and is no failed call", async () => {
  const host = hostOf(async () => {
    throw new HubRefusal("PRELUDE_MODEL_UNREADABLE", "the session model is missing: private-token");
  });
  const result = await answerRequest(host, REQUEST);
  expect(result).toEqual({
    kind: "unknown_destination",
    code: "PRELUDE_MODEL_UNREADABLE",
    delivery: "blocked",
  });
}, 30_000);

test("host authentication and untrusted-file refusals map to blocked refusals without leaking detail", async () => {
  for (const code of ["HOST_AUTH_UNAVAILABLE", "UNTRUSTED_FILE"]) {
    const host = hostOf(async () => {
      throw new HubRefusal(code, "private path /Users/someone/secret");
    });
    const result = await answerRequest(host, REQUEST);
    expect(result).toEqual({ kind: "refused", code, delivery: "blocked" });
    expect(JSON.stringify(result).includes("private")).toBe(false);
  }
}, 30_000);

test("a changed destination asks again instead of failing the call", async () => {
  for (const [code, expected] of [
    ["DESTINATION_CHANGED", "destination_changed"],
    ["UPSTREAM_CHANGED", "upstream_changed"],
  ] as const) {
    const host = hostOf(async () => {
      throw new DestinationChanged(code, "the session destination differs from the consent");
    });
    const result = await answerRequest(host, REQUEST);
    expect(result).toEqual({ kind: expected, code, delivery: "blocked" });
  }
}, 30_000);

test("destination and preflight refusals after dispatch preserve delivery sent", async () => {
  const destinationChanged = new DestinationChanged("DESTINATION_CHANGED", "changed");
  destinationChanged.delivery = "sent";
  const upstreamChanged = new DestinationChanged("UPSTREAM_CHANGED", "changed");
  upstreamChanged.delivery = "sent";
  const preflight = new HubRefusal("PRELUDE_MODEL_UNREADABLE", "unreadable");
  preflight.delivery = "sent";
  const plainDestination = new HubRefusal("DESTINATION_CHANGED", "changed");
  plainDestination.delivery = "sent";
  const auth = new HubRefusal("HOST_AUTH_UNAVAILABLE", "auth");
  auth.delivery = "sent";

  for (const error of [destinationChanged, upstreamChanged, preflight, plainDestination, auth]) {
    const host = hostOf(async () => {
      throw error;
    });
    const result = await answerRequest(host, REQUEST);
    expect(result).toEqual({
      kind: "reply",
      reply: { kind: "failed", value: null, detail: "the role call failed" },
      written: true,
      timedOut: false,
      delivery: "sent",
    });
  }
}, 30_000);

test("a structured shot validates the strict schema before any prompt byte is sent", async () => {
  const loose: RoleRequest = {
    ...REQUEST,
    outputSchema: {
      type: "object",
      properties: { answer: { type: "string" } },
      required: ["answer"],
    },
  };
  for (const schema of [
    loose.outputSchema,
    { type: "object", properties: { answer: { oneOf: [{ type: "string" }] } }, required: ["answer"], additionalProperties: false },
    { type: "object", properties: { answer: { const: "x" } }, required: ["answer"], additionalProperties: false },
  ]) {
    const host = hostOf(async () => completed('{"answer":"x"}'), STRUCTURED);
    const result = await answerRequest(host, { ...REQUEST, outputSchema: schema });
    expect(result.kind).toBe("reply");
    if (result.kind === "reply") {
      expect(result.reply.kind).toBe("failed");
      expect(result.written).toBe(false);
      expect(result.delivery).toBe("blocked");
    }
    expect(host.frames.length).toBe(0);
  }
}, 30_000);

test("a structured shot with a strict schema and a closed reply succeeds", async () => {
  const host = hostOf(async () => completed('{"answer":"x"}'), STRUCTURED);
  const result = await answerRequest(host, REQUEST);
  expect(result).toEqual({
    kind: "reply",
    reply: { kind: "output", value: { answer: "x" }, detail: null },
    delivery: "sent",
  });
  expect(host.frames.length).toBe(1);
}, 30_000);

test("a completed turn whose delivery stayed blocked is retried, never trusted", async () => {
  const host = hostOf(async () => completed('{"answer":"x"}', "blocked"));
  const result = await answerRequest(host, REQUEST);
  expect(result.kind).toBe("reply");
  if (result.kind === "reply") {
    expect(result.reply.kind).toBe("failed");
    expect(result.written).toBe(false);
    expect(result.delivery).toBe("blocked");
  }
}, 30_000);

test("a malformed structured target is refused before any prompt byte is sent", async () => {
  const invalid = { ...STRUCTURED, permissionMode: "allowAll" } as unknown as StructuredShotTarget;
  const host = hostOf(async () => completed('{"answer":"x"}'), invalid);
  const result = await answerRequest(host, REQUEST);
  expect(result).toEqual({ kind: "refused", code: "INVALID_INPUT", delivery: "blocked" });
  expect(host.frames.length).toBe(0);
}, 30_000);

test("a turn that times out after acceptance stays retryable and writes nothing new", async () => {
  const host = hostOf(async () => {
    const error = new HubRefusal("TIMEOUT", "the turn timed out");
    error.delivery = "sent";
    throw error;
  });
  const result = await answerRequest(host, REQUEST);
  expect(result).toEqual({
    kind: "reply",
    reply: { kind: "failed", value: null, detail: "the role call timed out" },
    written: true,
    timedOut: true,
    cause: "timeout",
    delivery: "sent",
  });
}, 30_000);

test("a non-preflight refusal before acceptance is blocked and retryable", async () => {
  const host = hostOf(async () => {
    throw new HubRefusal("PROTOCOL_ERROR", "private detail");
  });
  const result = await answerRequest(host, REQUEST);
  expect(result).toEqual({
    kind: "reply",
    reply: { kind: "failed", value: null, detail: "the role call failed with a protocol error" },
    written: false,
    timedOut: false,
    cause: "protocol_error",
    delivery: "blocked",
  });
  expect(JSON.stringify(result).includes("private")).toBe(false);
  expect(JSON.stringify(result).includes("PROTOCOL_ERROR")).toBe(false);
}, 30_000);

test("all five actionable refusal codes map to typed causes and honest delivery", async () => {
  const cases = [
    ["RATE_LIMITED", "rate_limited", "the role call was rate limited"],
    ["QUOTA_EXCEEDED", "quota_exceeded", "the role call exceeded quota"],
    ["MODEL_NOT_FOUND", "model_not_found", "the requested model was not found"],
    ["CONTEXT_OVERFLOW", "context_overflow", "the role call exceeded the context window"],
    ["PROTOCOL_ERROR", "protocol_error", "the role call failed with a protocol error"],
  ] as const;

  for (const [code, cause, detail] of cases) {
    for (const delivery of ["blocked", "sent"] as const) {
      const host = hostOf(async () => {
        const error = new HubRefusal(code, `Bearer secret /Users/private/${code}`);
        error.delivery = delivery;
        throw error;
      });
      const result = await answerRequest(host, REQUEST);
      expect(result).toEqual({
        kind: "reply",
        reply: { kind: "failed", value: null, detail },
        written: delivery === "sent",
        timedOut: false,
        cause,
        delivery,
      });
      const serialized = JSON.stringify(result);
      expect(serialized.includes(code)).toBe(false);
      expect(serialized.includes("secret")).toBe(false);
      expect(serialized.includes("/Users/")).toBe(false);
    }
  }
}, 30_000);

test("a call that never answers hits the deadline and is retryable", async () => {
  const host = hostOf(async () => new Promise<HostTurn>(() => {}));
  const started = Date.now();
  const result = await answerRequest(host, REQUEST, 40);
  expect(Date.now() - started).toBeLessThan(5_000);
  expect(result.kind).toBe("reply");
  if (result.kind === "reply") {
    expect(result.reply.kind).toBe("failed");
    expect(result.timedOut).toBe(true);
    expect(result.delivery).toBe("blocked");
  }
}, 30_000);
