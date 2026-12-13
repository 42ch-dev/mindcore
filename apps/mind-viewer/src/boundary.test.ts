import { open, test } from "nsh/test";
import process from "process";

const name = "drive the annotated October batch through the isolated omp host";
const fixture = "fixtures/viewer-loopback-provider/run.mjs";

async function boundary() {
  const agentDir = process.env.PI_CODING_AGENT_DIR;
  if (!agentDir || !/\/mind-viewer-process-boundary\.[^/]+\/agent$/.test(agentDir)) {
    throw new Error(`synthetic staging is not configured; refusing to launch omp; run ${fixture}`);
  }
  const app = await open("./boundary.runner.ts", { platform: "linux" });
  const deadline = Date.now() + 420_000;
  while (Date.now() < deadline) {
    const result = app.storage().batch;
    if (result === "verified") return;
    if (result) throw new Error(result);
    // The headless engine exposes storage snapshots, not a real child completion event.
    await new Promise<void>((resolve) => setTimeout(resolve, 100));
  }
  throw new Error("the staged October batch did not finish");
}

if (process.env.MIND_VIEWER_OMP) {
  test(name, boundary, 450_000);
} else {
  test.skip(`${name} — skipped: MIND_VIEWER_OMP is not configured or granted to this app; run ${fixture}`, boundary);
}
