// The non-UI app module the staged process-boundary test opens. The fixture
// runner copies it into the ephemeral app copy, where the shipping
// capabilities apply. It uses the hub boundary to run two exact role calls
// against the loopback-only provider and writes a compact result to Storage.
import { Storage } from "nsh";
import process from "process";
import { dirname, join } from "path";
import {
  closeHub,
  discoverHarnesses,
  HubRefusal,
  listModels,
  openHub,
  selectTier1Candidate,
  startHubHost,
  type HarnessHost,
} from "./hub";
import { readDestination } from "../analysis/destination";

const agentDir = process.env.PI_CODING_AGENT_DIR ?? "";
const stageRoot = dirname(agentDir);
const dataDir = join(dirname(stageRoot), "data");
const consent = {
  provider: "loopback",
  modelId: "synthetic-model",
  api: "openai-completions",
  baseUrl: "http://127.0.0.1:43119/v1",
};
const roleRequest = {
  systemPrompt: 'return the loopback fixture JSON with @mention, \\@ literal, "quote" and 记忆',
  outputSchema: { type: "object" },
  payload: JSON.stringify({ source: "/help\n@sentinel.txt" }),
};

function escapeAt(json: string): string {
  let inString = false;
  let escaped = false;
  let out = "";
  for (const char of json) {
    if (inString) {
      if (escaped) {
        escaped = false;
        out += char;
      } else if (char === "\\") {
        escaped = true;
        out += char;
      } else if (char === '"') {
        inString = false;
        out += char;
      } else if (char === "@") {
        out += "\\u0040";
      } else {
        out += char;
      }
    } else {
      if (char === '"') inString = true;
      out += char;
    }
  }
  return out;
}

function roleFrame(): string {
  const payload = JSON.parse(roleRequest.payload) as Record<string, unknown>;
  return escapeAt(JSON.stringify({
    ...payload,
    instructions: roleRequest.systemPrompt,
    output_schema: roleRequest.outputSchema,
  }));
}

(async () => {
  let host: HarnessHost | undefined;
  let phase = "check the isolated agent configuration";
  try {
    if (agentDir.length === 0) {
      throw new Error("PI_CODING_AGENT_DIR is not configured");
    }
    if (process.env.MIND_VIEWER_OMP?.endsWith("/unconfigured/bin/omp")) {
      phase = "discover the unconfigured destination";
      const destination = await readDestination({ cwd: dataDir });
      phase = "record the unconfigured destination result";
      await Storage.setItem("boundary", JSON.stringify({ closed: destination === null }));
      return;
    }
    if (process.env.MIND_VIEWER_OMP?.endsWith("/wrong/bin/omp")) {
      phase = "start the host with a mismatched destination";
      host = await startHubHost({
        cwd: dataDir,
        destination: { ...consent, baseUrl: `${consent.baseUrl}/not-approved` },
      });
      try {
        phase = "refuse the mismatched destination";
        await host.prompt(roleRequest, "wrong-destination");
      } catch (error) {
        if (!(error instanceof HubRefusal)) throw error;
        phase = "record the destination refusal";
        await Storage.setItem(
          "boundary",
          JSON.stringify({ refusal: error.message, code: error.code }),
        );
        return;
      }
      throw new Error("the host sent a prompt to an unapproved destination");
    }
    phase = "discover models without an overlay";
    const hub = await openHub({ cwd: dataDir });
    let control: string[];
    try {
      const report = await discoverHarnesses(hub);
      const candidate = selectTier1Candidate(report);
      if (candidate === null) throw new Error("no ready pure-reasoning harness found");
      const catalog = await listModels(hub, candidate.runtime);
      control = catalog.choices.map((choice) => `${choice.provider}/${choice.modelId}`);
    } finally {
      await closeHub(hub);
    }
    phase = "start the pinned host";
    host = await startHubHost({ cwd: dataDir, destination: consent });
    phase = "encode the role frame";
    const frame = roleFrame();
    phase = "run the first role call";
    const first = await host.prompt(roleRequest, "call-1");
    phase = "run the second role call";
    const second = await host.prompt(roleRequest, "call-2");
    phase = "record the role call results";
    await Storage.setItem(
      "boundary",
      JSON.stringify({ frame, control, prompts: [first, second] }),
    );
  } catch (error) {
    const reason = error instanceof HubRefusal
      ? error.message
      : `the isolated host operation failed: ${phase}`;
    await Storage.setItem("boundary", JSON.stringify({ error: reason }));
  } finally {
    if (host) await host.close();
  }
})();
