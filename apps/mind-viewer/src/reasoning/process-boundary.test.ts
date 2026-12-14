// The Native Shell host boundary: two exact role calls through the app's
// own process adapter against the loopback-only provider. The fixture runner
// stages this test in an ephemeral copy and substitutes the write root plus
// the test-only environment read name; a headless nsh test has no app data
// directory.
import { expect, open, test } from "nsh/test";
import { FolderSource } from "folder-source";
import { MindcoreClient } from "mindcore";
import { dirname, join } from "path";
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
  callId?: string;
  wireId?: string;
}

interface BoundaryWire {
  error?: string;
  refusal?: string;
  closed?: boolean;
  frame?: string;
  control?: string[];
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

// Import both registered native modules even when the process test is skipped.
if (typeof FolderSource.pick !== "function" || MindcoreClient.parseRefusal(new Error("plain")) !== null) {
  throw new Error("the current app's native modules are unavailable");
}

async function boundaryCase() {
  // The fixture supplies the current wrapper path independently of the agent.
  if (!omp || !omp.endsWith("/bin/omp") || agentDir !== join(dirname(dirname(omp)), "agent")) {
    throw new Error(
      "synthetic staging is not configured (PI_CODING_AGENT_DIR is not the fixture stage); refusing to launch omp; run fixtures/viewer-loopback-provider/run.mjs",
    );
  }
  const app = await open("./process-boundary.runner.ts", { platform: "linux" });
  const deadline = Date.now() + 410_000;
  let boundary: BoundaryWire | null = null;
  while (Date.now() < deadline) {
    const raw = app.storage().boundary;
    if (raw) {
      boundary = parseBoundary(raw);
      break;
    }
    // A headless integration test: the app writes the result when the real
    // child answers, so there is no deterministic clock to advance here.
    await new Promise<void>((resolve) => setTimeout(resolve, 100));
  }
  if (boundary === null) {
    throw new Error("the process-boundary runner wrote no result");
  }
  if (typeof boundary.error === "string" && boundary.error.length > 0) {
    throw new Error(boundary.error);
  }
  if (omp.endsWith("/unconfigured/bin/omp")) {
    expect(boundary.closed).toBe(true);
    return;
  }
  if (omp.endsWith("/wrong/bin/omp")) {
    expect(boundary.refusal).toBe("the session destination differs from the consent");
    return;
  }
  const frame = boundary.frame;
  if (typeof frame !== "string") {
    throw new Error("the runner did not report the exact prompt frame");
  }
  expect(frame.startsWith("{")).toBe(true);
  expect(frame.includes("@")).toBe(false);
  const parsedFrame = JSON.parse(frame);
  expect(parsedFrame.output_schema).toEqual({ type: "object" });
  expect(parsedFrame.source).toBe("/help\n@sentinel.txt");
  const instructions = parsedFrame.instructions;
  if (typeof instructions !== "string") {
    throw new Error("the frame instructions are not a string");
  }
  expect(instructions).toContain("@mention");
  expect(instructions).toContain("\\@");
  expect(instructions).toContain('"quote"');
  expect(instructions).toContain("记忆");
  const control = boundary.control;
  if (!Array.isArray(control)) {
    throw new Error("the no-overlay control did not report its models");
  }
  expect([...control].sort()).toEqual(["loopback/other-model", "loopback/synthetic-model"]);
  const prompts = boundary.prompts;
  if (!Array.isArray(prompts) || prompts.length !== 2) {
    throw new Error("the runner did not complete two role calls");
  }
  for (const prompt of prompts) {
    expect(prompt.status).toBe("completed");
    expect(prompt.settled).toBe(true);
    expect(prompt.provider).toBe("loopback");
    expect(prompt.modelId).toBe("synthetic-model");
    const parsed = JSON.parse(prompt.text);
    expect(parsed.answer).toBe("loopback-ok");
    expect(parsed.echo).toBe(true);
    expect(typeof parsed.call).toBe("number");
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
  const [first, second] = prompts;
  expect(first.callId).toBe("call-1");
  expect(second.callId).toBe("call-2");
  expect(first.callId).not.toBe(second.callId);
  if (typeof first.wireId !== "string" || typeof second.wireId !== "string") {
    throw new Error("the runner did not report a wire id per call");
  }
  expect(first.wireId).not.toBe(second.wireId);
  expect(JSON.parse(first.text).call).not.toBe(JSON.parse(second.text).call);
}

if (omp) {
  const title = omp.endsWith("/wrong/bin/omp") ? "refuse a mismatched destination"
    : omp.endsWith("/unconfigured/bin/omp") ? "close without a configured provider" : name;
  test(title, boundaryCase, 450_000);
} else {
  test.skip(skipName, boundaryCase, 450_000);
}
