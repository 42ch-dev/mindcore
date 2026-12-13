// The non-UI app module the staged process-boundary test opens. The fixture
// runner copies it into the ephemeral app copy, where the shipping
// capabilities apply. It uses the host process adapter to run two exact role
// calls against the loopback-only provider and writes a compact result to
// Storage.
import { Storage } from "nsh";
import process from "process";
import { dirname, join } from "path";
import { discoverModelsWithoutOverlay, HostRefusal, startOmpHost, type OmpHost } from "./process";
import { buildFrame, encodeFrame } from "./frame";
import { readDestination } from "../analysis/destination";

const agentDir = process.env.PI_CODING_AGENT_DIR ?? "";
const stageRoot = dirname(agentDir);
const dataDir = join(dirname(stageRoot), "data");
const consent = {
  provider: "loopback",
  modelId: "synthetic-model",
  api: "openai-completions",
  baseUrl: "http://127.0.0.1:43117/v1",
};
const roleRequest = {
  systemPrompt: 'return the loopback fixture JSON with @mention, \\@ literal, "quote" and 记忆',
  outputSchema: { type: "object" },
  payload: JSON.stringify({ source: "/help\n@sentinel.txt" }),
};

(async () => {
  let host: OmpHost | undefined;
  try {
    if (agentDir.length === 0) {
      throw new Error("PI_CODING_AGENT_DIR is not configured");
    }
    if (process.env.MIND_VIEWER_OMP?.endsWith("/unconfigured/bin/omp")) {
      const destination = await readDestination({ dataDir });
      await Storage.setItem("boundary", JSON.stringify({ closed: destination === null }));
      return;
    }
    if (process.env.MIND_VIEWER_OMP?.endsWith("/wrong/bin/omp")) {
      host = await startOmpHost({
        dataDir,
        consent: { ...consent, baseUrl: `${consent.baseUrl}/not-approved` },
        thinking: "off",
      });
      try {
        await host.prompt(roleRequest, "wrong-destination");
      } catch (error) {
        if (!(error instanceof HostRefusal)) throw error;
        await Storage.setItem("boundary", JSON.stringify({ refusal: error.message }));
        return;
      }
      throw new Error("the host sent a prompt to an unapproved destination");
    }
    const control = await discoverModelsWithoutOverlay({ dataDir, consent, thinking: "off" });
    host = await startOmpHost({ dataDir, consent, thinking: "off" });
    const frame = encodeFrame(buildFrame(roleRequest));
    const first = await host.prompt(roleRequest, "call-1");
    const second = await host.prompt(roleRequest, "call-1");
    await Storage.setItem(
      "boundary",
      JSON.stringify({ frame, control, prompts: [first, second] }),
    );
  } catch (error) {
    const reason = error instanceof HostRefusal ? error.message : "the isolated host operation failed";
    await Storage.setItem("boundary", JSON.stringify({ error: reason }));
  } finally {
    host?.close();
  }
})();
