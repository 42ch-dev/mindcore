import { expect, test } from "nsh/test";
import { FrameAssembler } from "./frames";

function chunk(id: string, index: number, count: number, byteLength: number, text: string) {
  return JSON.stringify({
    type: "rpc_chunk",
    chunkId: id,
    index,
    count,
    byteLength,
    data: Buffer.from(text, "utf8").toString("base64"),
  });
}

test("passes a normal frame through", () => {
  const assembler = new FrameAssembler();
  const frame = { type: "response", id: "a", success: true };
  expect(assembler.pushLine(JSON.stringify(frame))).toEqual([frame]);
});

test("reassembles a chunked frame in order", () => {
  const text = JSON.stringify({
    type: "response",
    id: "c",
    success: true,
    data: { text: "记忆@\\\"" },
  });
  const half = Math.ceil(text.length / 2);
  const first = text.slice(0, half);
  const second = text.slice(half);
  const size = Buffer.byteLength(text, "utf8");
  const assembler = new FrameAssembler();
  expect(assembler.pushLine(chunk("c1", 0, 2, size, first))).toEqual([]);
  expect(assembler.pushLine(chunk("c1", 1, 2, size, second))).toEqual([
    JSON.parse(text),
  ]);
});

test("refuses an oversized reassembled frame", () => {
  const assembler = new FrameAssembler({ maxReassembledBytes: 4 });
  expect(() => assembler.pushLine(chunk("big", 0, 1, 5, "hello"))).toThrow(
    "exceeds the byte limit",
  );
});

test("refuses a missing first chunk and a repeated index", () => {
  const assembler = new FrameAssembler();
  expect(() => assembler.pushLine(chunk("gap", 1, 2, 4, "x"))).toThrow();
  expect(assembler.pushLine(chunk("dup", 0, 2, 4, "x"))).toEqual([]);
  expect(() => assembler.pushLine(chunk("dup", 0, 2, 4, "y"))).toThrow();
});

test("refuses a line past the line budget", () => {
  const assembler = new FrameAssembler({ maxLineBytes: 4 });
  expect(() => assembler.pushLine("12345")).toThrow("line exceeds");
});

test("refuses too many pending chunk ids", () => {
  const assembler = new FrameAssembler({ maxPendingChunks: 1 });
  expect(assembler.pushLine(chunk("a", 0, 2, 4, "x"))).toEqual([]);
  expect(() => assembler.pushLine(chunk("b", 0, 2, 4, "x"))).toThrow("too many pending");
});

test("refuses a wrong byte length and a malformed line", () => {
  const assembler = new FrameAssembler();
  expect(() => assembler.pushLine(chunk("short", 0, 1, 99, "x"))).toThrow();
  expect(() => assembler.pushLine("not-json")).toThrow();
});

test("releases pending bytes when a frame completes", () => {
  const assembler = new FrameAssembler({ maxReassembledBytes: 2 });
  expect(assembler.pushLine(chunk("a", 0, 2, 2, "{"))).toEqual([]);
  expect(assembler.pushLine(chunk("a", 1, 2, 2, "}"))).toEqual([{}]);
  expect(assembler.pushLine(chunk("b", 0, 1, 2, "{}"))).toEqual([{}]);
});

test("refuses interleaved frames past the aggregate byte limit", () => {
  const assembler = new FrameAssembler({ maxReassembledBytes: 2 });
  expect(assembler.pushLine(chunk("a", 0, 2, 2, "{"))).toEqual([]);
  expect(assembler.pushLine(chunk("b", 0, 2, 2, "{"))).toEqual([]);
  expect(() => assembler.pushLine(chunk("a", 1, 2, 2, "}"))).toThrow(
    "exceeds the byte limit",
  );
  expect(assembler.pushLine(chunk("b", 1, 2, 2, "}"))).toEqual([{}]);
});

test("releases a frame's pending bytes after a per-frame overflow", () => {
  const assembler = new FrameAssembler({ maxReassembledBytes: 3 });
  expect(assembler.pushLine(chunk("a", 0, 2, 2, "ab"))).toEqual([]);
  expect(() => assembler.pushLine(chunk("a", 1, 2, 2, "cd"))).toThrow(
    "exceeds the byte limit",
  );
  expect(assembler.pushLine(chunk("b", 0, 1, 2, "{}"))).toEqual([{}]);
});
