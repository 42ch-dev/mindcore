// The Native Shell to omp process boundary: one real omp child against a
// loopback-only provider fixture. The fixture runner stages this test in an
// ephemeral copy of the app and substitutes only the ${dataDir} write root
// plus a test-only environment read name; the shipping manifest cannot spawn
// under a headless test because a test engine has no app data directory.
import { expect, open, test } from "nsh/test";
import process from "process";

const omp = process.env.MIND_VIEWER_OMP;
const agentDir = process.env.PI_CODING_AGENT_DIR;
const name = "exchange a synthetic request with the loopback omp provider";
const skipName = `${name} — skipped: MIND_VIEWER_OMP is not configured or granted to this app; run fixtures/viewer-loopback-provider/run.mjs`;

function object(value: unknown): Record<string, unknown> | null {
  return value !== null && typeof value === "object" && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : null;
}

function stringField(record: Record<string, unknown>, key: string): string {
  const value = record[key];
  if (typeof value !== "string") {
    throw new Error(`the boundary result field ${key} is not a string`);
  }
  return value;
}

async function boundaryCase() {
  if (!agentDir) {
    throw new Error(
      "synthetic staging is not configured (PI_CODING_AGENT_DIR is not set); refusing to launch omp; run fixtures/viewer-loopback-provider/run.mjs",
    );
  }
  const app = await open("./process-boundary.runner.ts", { platform: "linux" });
  const deadline = Date.now() + 210_000;
  let boundary: Record<string, unknown> | null = null;
  while (Date.now() < deadline) {
    const raw = app.storage().boundary;
    if (raw) {
      boundary = object(JSON.parse(raw));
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
  const error = boundary.error;
  if (typeof error === "string" && error.length > 0) {
    throw new Error(error);
  }
  expect(stringField(boundary, "ready")).toBe("ready");
  expect(stringField(boundary, "provider")).toBe("loopback");
  expect(stringField(boundary, "modelId")).toBe("synthetic-model");
  expect(stringField(boundary, "api")).toBe("openai-completions");
  expect(stringField(boundary, "baseUrl")).toBe("http://127.0.0.1:43117/v1");
  expect(boundary.messageCount).toBe(0);
  expect(boundary.tools).toEqual([]);
  expect(boundary.available).toEqual(["loopback/synthetic-model"]);
  expect(stringField(boundary, "status")).toBe("completed");
  expect(boundary.settled).toBe(true);
  expect(boundary.agentInvoked).toBe(true);
  expect(JSON.parse(stringField(boundary, "text"))).toEqual({ answer: "loopback-ok", echo: true });
}

if (omp) {
  test(name, boundaryCase, 240_000);
} else {
  test.skip(skipName, boundaryCase, 240_000);
}
