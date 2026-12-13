import { expect, test } from "nsh/test";
import { assertPromptMessage, buildFrame, encodeFrame, escapeAt } from "./frame";

const frame = {
  instructions: "read @mention and \\@ literal",
  output_schema: { type: "object" },
  text: "quote \" and 记忆@ and \\@",
  nested: { at: "@", backslash: "\\\\" },
};

test("escapeAt keeps one JSON document, removes every literal @ and preserves text", () => {
  const encoded = escapeAt(JSON.stringify(frame));
  expect(encoded.includes("@")).toBe(false);
  expect(JSON.parse(encoded)).toEqual(frame);
  expect(encoded.startsWith("{")).toBe(true);
});

test("escapeAt preserves a backslash before @ as text", () => {
  const value = { at: "@", slashAt: "\\@", quote: "\"", multibyte: "记忆@" };
  const encoded = escapeAt(JSON.stringify(value));
  expect(encoded.includes("@")).toBe(false);
  expect(JSON.parse(encoded)).toEqual(value);
});

test("buildFrame spreads the payload after the library fields", () => {
  const built = buildFrame({
    systemPrompt: "role instructions",
    outputSchema: { type: "object" },
    payload: '{"instructions":"payload wins","a":1}',
  });
  expect(built).toEqual({
    instructions: "payload wins",
    output_schema: { type: "object" },
    a: 1,
  });
});

test("a payload that is not an object is refused", () => {
  expect(() =>
    buildFrame({ systemPrompt: "role", outputSchema: {}, payload: "[1,2]" }),
  ).toThrow();
});

test("a message that would not start with { is not a prompt", () => {
  expect(() => assertPromptMessage("not-json")).toThrow();
  expect(() => assertPromptMessage('{"a":"@"}')).toThrow();
  expect(() => assertPromptMessage('{"a":"\\u0040"}')).not.toThrow();
});

test("assertPromptMessage proves the message decodes to the frame", () => {
  const value = { a: "@", b: "\\@", c: "记忆" };
  const message = escapeAt(JSON.stringify(value));
  expect(() => assertPromptMessage(message, value)).not.toThrow();
  expect(() => assertPromptMessage('{"a":"x"}', value)).toThrow("does not decode");
});

test("encodeFrame produces one exact JSON document", () => {
  const built = buildFrame({
    systemPrompt: "return the loopback fixture JSON",
    outputSchema: { type: "object" },
    payload: "{}",
  });
  const encoded = encodeFrame(built);
  expect(encoded.startsWith("{")).toBe(true);
  expect(encoded.includes("@")).toBe(false);
  expect(JSON.parse(encoded)).toEqual(built);
});
