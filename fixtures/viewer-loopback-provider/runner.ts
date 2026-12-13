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
  let phase = "check the isolated agent configuration";
  try {
    if (agentDir.length === 0) {
      throw new Error("PI_CODING_AGENT_DIR is not configured");
    }
    if (process.env.MIND_VIEWER_OMP?.endsWith("/unconfigured/bin/omp")) {
      phase = "discover the unconfigured destination";
      const destination = await readDestination({ dataDir });
      phase = "record the unconfigured destination result";
      await Storage.setItem("boundary", JSON.stringify({ closed: destination === null }));
      return;
    }
    if (process.env.MIND_VIEWER_OMP?.endsWith("/wrong/bin/omp")) {
      phase = "start the host with a mismatched destination";
      host = await startOmpHost({
        dataDir,
        consent: { ...consent, baseUrl: `${consent.baseUrl}/not-approved` },
        thinking: "off",
      });
      try {
        phase = "refuse the mismatched destination";
        await host.prompt(roleRequest, "wrong-destination");
      } catch (error) {
        if (!(error instanceof HostRefusal)) throw error;
        phase = "record the destination refusal";
        await Storage.setItem("boundary", JSON.stringify({ refusal: error.message }));
        return;
      }
      throw new Error("the host sent a prompt to an unapproved destination");
    }
    phase = "discover models without the overlay";
    const control = await discoverModelsWithoutOverlay({ dataDir, consent, thinking: "off" });
    phase = "start the pinned host";
    host = await startOmpHost({ dataDir, consent, thinking: "off" });
    phase = "encode the role frame";
    const frame = encodeFrame(buildFrame(roleRequest));
    phase = "run the first role call";
    const first = await host.prompt(roleRequest, "call-1");
    phase = "run the second role call";
    const second = await host.prompt(roleRequest, "call-1");
    phase = "record the role call results";
    await Storage.setItem(
      "boundary",
      JSON.stringify({ frame, control, prompts: [first, second] }),
    );
  } catch (error) {
    const reason = error instanceof HostRefusal
      ? error.message
      : `the isolated host operation failed: ${phase}`;
    await Storage.setItem("boundary", JSON.stringify({ error: reason }));
  } finally {
    host?.close();
  }
})();
