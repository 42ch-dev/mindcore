import { expect, test } from "nsh/test";
import { RpcInbox } from "./process";

const pin = {
  provider: "loopback",
  modelId: "synthetic-model",
  api: "openai-completions",
  baseUrl: "http://127.0.0.1:43117/v1",
};
const assistant = { role: "assistant", provider: pin.provider, model: pin.modelId };
const response = { type: "response", id: "wire-1", success: true };
const result = { type: "prompt_result", id: response.id, status: "completed", sessionSettled: true };

function prompt() {
  const inbox = new RpcInbox(pin);
  inbox.begin(response.id);
  inbox.receive(response);
  expect(inbox.read("response")).toEqual(response);
  return inbox;
}

test("ready can arrive before first use without admitting an early protocol response", () => {
  const inbox = new RpcInbox(pin);
  const ready = { type: "ready", supportedProtocolVersions: [2] };
  inbox.receive(ready);
  inbox.receive({ type: "response", id: "protocol", success: true });
  expect(inbox.read("ready")).toEqual(ready);
  inbox.begin("protocol");
  expect(inbox.read("response")).toBe(undefined);
  inbox.receive({ type: "response", id: "protocol", success: false });
  expect(inbox.read("response")?.success).toBe(false);
});

test("a settled turn cannot supply the next attempt's response, result or identity", () => {
  const inbox = prompt();
  inbox.receive({ type: "message_end", message: assistant });
  inbox.receive(result);
  expect(inbox.read("prompt_result")).toEqual(result);
  inbox.begin("wire-2");
  inbox.receive(response);
  inbox.receive(result);
  expect(inbox.read("response")).toBe(undefined);
  expect(inbox.read("prompt_result")).toBe(undefined);
  inbox.receive({ ...response, id: "wire-2" });
  inbox.receive({ type: "message_end", message: { role: "user" } });
  inbox.receive({ ...result, id: "wire-2" });
  expect(() => inbox.read("prompt_result")).toThrow("assistant identity is missing");
});

test("a fallback remains fatal even after a pinned answer and settled result", () => {
  const inbox = prompt();
  inbox.receive({ type: "retry_fallback_applied" });
  inbox.receive({ type: "message_end", message: assistant });
  inbox.receive(result);
  expect(() => inbox.read("prompt_result")).toThrow("fallback");
  expect(() => inbox.begin("text-2")).toThrow("fallback");
});

test("a completed foreign assistant cannot be admitted or hidden by a later pinned answer", () => {
  for (const changed of [
    { provider: "other" }, { model: "other" }, { model: undefined },
    { upstreamProvider: "other" }, { upstreamModel: "other" },
  ]) {
    for (const followedByPinned of [false, true]) {
      const inbox = prompt();
      inbox.receive({ type: "message_end", message: { ...assistant, ...changed } });
      if (followedByPinned) inbox.receive({ type: "message_end", message: assistant });
      inbox.receive(result);
      expect(() => inbox.read("prompt_result")).toThrow("differs from the consent");
      expect(() => inbox.begin("text-2")).toThrow("differs from the consent");
    }
  }
});
