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

interface FakeHost extends TurnHost {
  readonly frames: { callId: string | undefined; request: RoleFrameRequest }[];
  readonly closed: boolean;
}

/** A host whose one turn is answered by `turn`, or throws what `turn` throws. */
function hostOf(turn: (callId: string | undefined) => Promise<HostTurn>): FakeHost {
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

function completed(text: string): HostTurn {
  return {
    text,
    delivery: "sent",
    stopReason: "end_turn",
    frames: [],
  };
}

test("the turn forwards the request's own frame and call, and keeps a valid output", async () => {
  const host = hostOf(async () => completed('{"answer":"experienced"}'));
  const result = await answerRequest(host, REQUEST);
  expect(result).toEqual({ kind: "reply", reply: { kind: "output", value: { answer: "experienced" }, detail: null } });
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
    expect(result.kind === "reply" && result.reply.kind).toBe("failed");
    expect(JSON.stringify(result).includes(message)).toBe(false);
    expect(JSON.stringify(result).includes("private-")).toBe(false);
  }
}, 30_000);

test("a destination the host refuses sends nothing and is no failed call", async () => {
  const host = hostOf(async () => {
    throw new HubRefusal("PRELUDE_MODEL_UNREADABLE", "the session model is missing: private-token");
  });
  const result = await answerRequest(host, REQUEST);
  expect(result).toEqual({ kind: "unknown_destination" });
}, 30_000);

test("a changed destination asks again instead of failing the call", async () => {
  for (const code of ["DESTINATION_CHANGED", "UPSTREAM_CHANGED"]) {
    const host = hostOf(async () => {
      throw new DestinationChanged(code, "the session destination differs from the consent");
    });
    const result = await answerRequest(host, REQUEST);
    expect(result).toEqual({ kind: "destination_changed" });
  }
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
  });
}, 30_000);

test("a call that never answers hits the deadline and is retryable", async () => {
  const host = hostOf(async () => new Promise<HostTurn>(() => {}));
  const started = Date.now();
  const result = await answerRequest(host, REQUEST, 40);
  expect(Date.now() - started).toBeLessThan(5_000);
  expect(result.kind === "reply" && result.reply.kind).toBe("failed");
}, 30_000);
