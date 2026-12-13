// The Native Shell host boundary: two exact role calls through the app's
// own process adapter against the loopback-only provider. The fixture runner
// stages this test in an ephemeral copy and substitutes the write root plus
// the test-only environment read name; a headless nsh test has no app data
// directory.
import { expect, open, test } from "nsh/test";
import process from "process";

const omp = process.env.MIND_VIEWER_OMP;
const agentDir = process.env.PI_CODING_AGENT_DIR;
const name = "run two exact role frames through the isolated omp host";
const skipName = `${name} — skipped: MIND_VIEWER_OMP is not configured or granted to this app; run fixtures/viewer-loopback-provider/run.mjs`;

interface PreparedWire {
  provider: string;
  modelId: string;
  api: string;
  baseUrl: string;
  systemPrompt: unknown[];
  tools: unknown[];
  messageCount: number;
  available: string[];
}

interface PromptWire {
  status: string;
  text: string;
  provider: string;
  modelId: string;
  settled: boolean;
  prepared: PreparedWire;
}

interface BoundaryWire {
  error?: string;
  frame?: string;
  prompts?: PromptWire[];
}

function object(value: unknown): Record<string, unknown> | null {
  return value !== null && typeof value === "object" && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : null;
}

function parseBoundary(raw: string): BoundaryWire {
  const value = object(JSON.parse(raw));
  if (value === null) {
    throw new Error("the process-boundary runner wrote no result object");
  }
  // The runner writes this exact shape; every field is asserted below.
  return value as BoundaryWire;
}

async function boundaryCase() {
  if (!agentDir) {
    throw new Error(
      "synthetic staging is not configured (PI_CODING_AGENT_DIR is not set); refusing to launch omp; run fixtures/viewer-loopback-provider/run.mjs",
    );
  }
  const app = await open("./process-boundary.runner.ts", { platform: "linux" });
  const deadline = Date.now() + 210_000;
  let boundary: BoundaryWire | null = null;
  while (Date.now() < deadline) {
    const raw = app.storage().boundary;
    if (raw) {
      boundary = parseBoundary(raw);
      break;
    }
    // A headless integration test: the app writes the result when the real
    // child answers, so there is no deterministic clock to advance here.
    const { promise, resolve } = Promise.withResolvers<void>();
    setTimeout(resolve, 100);
    await promise;
  }
  if (boundary === null) {
    throw new Error("the process-boundary runner wrote no result");
  }
  if (typeof boundary.error === "string" && boundary.error.length > 0) {
    throw new Error(boundary.error);
  }
  const frame = boundary.frame;
  if (typeof frame !== "string") {
    throw new Error("the runner did not report the exact prompt frame");
  }
  expect(frame.startsWith("{")).toBe(true);
  expect(frame.includes("@")).toBe(false);
  const parsedFrame = JSON.parse(frame);
  expect(parsedFrame.output_schema).toEqual({ type: "object" });
  const instructions = parsedFrame.instructions;
  if (typeof instructions !== "string") {
    throw new Error("the frame instructions are not a string");
  }
  expect(instructions).toContain("@mention");
  expect(instructions).toContain("\\@");
  expect(instructions).toContain('"quote"');
  expect(instructions).toContain("记忆");
  const prompts = boundary.prompts;
  if (!Array.isArray(prompts) || prompts.length !== 2) {
    throw new Error("the runner did not complete two role calls");
  }
  for (const prompt of prompts) {
    expect(prompt.status).toBe("completed");
    expect(prompt.settled).toBe(true);
    expect(prompt.provider).toBe("loopback");
    expect(prompt.modelId).toBe("synthetic-model");
    expect(JSON.parse(prompt.text)).toEqual({ answer: "loopback-ok", echo: true });
    const prepared = prompt.prepared;
    expect(prepared.systemPrompt).toEqual([]);
    expect(prepared.tools).toEqual([]);
    expect(prepared.messageCount).toBe(0);
    expect(prepared.provider).toBe("loopback");
    expect(prepared.modelId).toBe("synthetic-model");
    expect(prepared.api).toBe("openai-completions");
    expect(prepared.baseUrl).toBe("http://127.0.0.1:43117/v1");
    expect(prepared.available).toEqual(["loopback/synthetic-model"]);
  }
}

if (omp) {
  test(name, boundaryCase, 240_000);
} else {
  test.skip(skipName, boundaryCase, 240_000);
}
