// The isolated process boundary for the non-annotated loopback scenarios:
// two exact role frames through the generated hub host, the unconfigured
// destination read and the mismatched-destination refusal. The fixture runner
// copies this test and runner.ts into an ephemeral app copy; a headless nsh
// test has no app data directory of its own.
import { expect, open, test } from "nsh/test";
import { FolderSource } from "folder-source";
import { MindcoreClient } from "mindcore";
import { dirname, join } from "path";
import process from "process";

const omp = process.env.MIND_VIEWER_OMP;
const agentDir = process.env.PI_CODING_AGENT_DIR;
const name = omp?.endsWith("/wrong/bin/omp")
  ? "refuse a mismatched destination"
  : omp?.endsWith("/unconfigured/bin/omp")
    ? "close without a configured provider"
    : "run two exact role frames through the isolated omp host";
const skipName = `${name} — skipped: MIND_VIEWER_OMP is not configured or granted to this app; run fixtures/viewer-loopback-provider/run.mjs`;

interface BoundaryWire {
  error?: string;
  closed?: boolean;
  refusal?: string;
  code?: string;
  frame?: string;
  control?: string[];
  prompts?: {
    text: string;
    delivery?: string;
    stopReason?: string;
  }[];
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
  return value as BoundaryWire;
}

if (
  typeof FolderSource.pick !== "function" ||
  MindcoreClient.parseRefusal(new Error("plain")) !== null
) {
  throw new Error("the current app's native modules are unavailable");
}

async function boundaryCase() {
  if (!omp || !omp.endsWith("/bin/omp") || agentDir !== join(dirname(dirname(omp)), "agent")) {
    throw new Error(
      `synthetic staging is not configured (PI_CODING_AGENT_DIR is not the fixture stage); refusing to launch omp; run fixtures/viewer-loopback-provider/run.mjs`,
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
    // Integration test: the real child answers asynchronously, so no in-memory
    // clock advance can replace waiting for its storage result.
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
  if (omp.endsWith("/unconfigured/bin/omp")) {
    expect(boundary.closed).toBe(true);
    return;
  }
  if (omp.endsWith("/wrong/bin/omp")) {
    expect(boundary.code).toBe("UPSTREAM_CHANGED");
    expect(boundary.refusal).toBe("upstream differs from consent");
    return;
  }
  const frame = boundary.frame;
  if (typeof frame !== "string") {
    throw new Error("the runner did not report the exact prompt frame");
  }
  expect(frame.startsWith("{")).toBe(true);
  expect(frame.includes("@")).toBe(false);
  const parsedFrame = JSON.parse(frame);
  expect(parsedFrame.instructions).toBe(
    'return the loopback fixture JSON with @mention, \\@ literal, "quote" and 记忆',
  );
  expect(parsedFrame.output_schema).toEqual({ type: "object" });
  expect(parsedFrame.source).toBe("/help\n@sentinel.txt");
  const control = boundary.control;
  if (!Array.isArray(control)) {
    throw new Error("the no-overlay control did not report its models");
  }
  expect([...control].sort()).toEqual([
    "loopback/other-model",
    "loopback/synthetic-model",
  ]);
  const prompts = boundary.prompts;
  if (!Array.isArray(prompts) || prompts.length !== 2) {
    throw new Error("the runner did not complete two role calls");
  }
  for (const prompt of prompts) {
    expect(prompt.delivery).toBe("sent");
    expect(prompt.stopReason).toBe("end_turn");
    const parsed = JSON.parse(prompt.text);
    expect(parsed.answer).toBe("loopback-ok");
    expect(parsed.echo).toBe(true);
    expect(typeof parsed.call).toBe("number");
  }
  const [first, second] = prompts;
  expect(JSON.parse(first.text).call).not.toBe(JSON.parse(second.text).call);
}

if (omp) {
  test(name, boundaryCase, 450_000);
} else {
  test.skip(skipName, boundaryCase, 450_000);
}
