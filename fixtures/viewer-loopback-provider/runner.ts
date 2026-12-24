// The non-UI app module the staged process-boundary test opens. The fixture
// runner copies it into the ephemeral app copy, where the shipping
// capabilities apply. It drives the production window host to run two exact
// role calls against the loopback-only provider and writes a compact result
// to Storage.
import type { ModelCatalogView } from "agents-hub";
import { Storage } from "nsh";
import process from "process";
import { dirname, join } from "path";
import { HubRefusal, openHub, type HubLike } from "./hub";
import type { PureReasoningTarget } from "../analysis/tiers";
import type { TurnHost } from "../analysis/turn";
import { createWindowHost, type WindowHost } from "../state/windowFlow";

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

let sharedHub: HubLike | undefined;
let sharedCatalog: Promise<ModelCatalogView> | undefined;

async function shared(cwd: string): Promise<HubLike> {
  sharedHub ??= await openHub({ cwd });
  return sharedHub;
}

// Keep one hub boundary and one catalog read across discovery and start, so the
// fixture launch counts stay the ones the launcher asserts.
async function cachedHub(cwd: string): Promise<HubLike> {
  const hub = await shared(cwd);
  return {
    discover: () => hub.discover(),
    inspectProfile: (runtime, profile) => hub.inspectProfile(runtime, profile),
    listModels: (runtime) => {
      sharedCatalog ??= hub.listModels(runtime);
      return sharedCatalog;
    },
    openSession: (runtime, contract) => hub.openSession(runtime, contract),
    close: async () => {},
  };
}

// The mismatched-destination scenario serves a catalog whose upstream differs
// from the pinned consent, so the kernel refuses before writing a prompt.
async function mismatchedHub(cwd: string): Promise<HubLike> {
  const hub = await shared(cwd);
  const catalog: ModelCatalogView = {
    providers: [{
      id: consent.provider,
      models: [{
        modelId: consent.modelId,
        api: consent.api,
        baseUrl: `${consent.baseUrl}/not-approved`,
      }],
    }],
    source: "omp_rpc_available_models",
    customizable: true,
    readonlyReason: null,
  };
  return {
    discover: () => hub.discover(),
    inspectProfile: (runtime, profile) => hub.inspectProfile(runtime, profile),
    listModels: async () => catalog,
    openSession: (runtime, contract) => hub.openSession(runtime, contract),
    close: async () => {},
  };
}

async function discover(windowHost: WindowHost) {
  const discovery = await windowHost.discover();
  if (discovery === null || !("choices" in discovery)) {
    throw new Error("no harness choices were discovered");
  }
  const choices = discovery.choices;
  const configured = choices.find((choice) =>
    choice.tier === "pure_reasoning" && choice.target.tier === "pure_reasoning" &&
    choice.target.provider === consent.provider && choice.target.id === consent.modelId);
  if (configured === undefined) {
    throw new Error("no configured loopback model was discovered");
  }
  const control = choices.flatMap((choice) =>
    choice.tier === "pure_reasoning" && choice.target.tier === "pure_reasoning"
      ? [`${choice.target.provider}/${choice.target.id}`]
      : []);
  return { configured, control };
}

(async () => {
  let host: TurnHost | undefined;
  let phase = "check the isolated agent configuration";
  try {
    if (agentDir.length === 0) {
      throw new Error("PI_CODING_AGENT_DIR is not configured");
    }
    const unconfigured = process.env.MIND_VIEWER_OMP?.endsWith("/unconfigured/bin/omp") ?? false;
    const wrong = process.env.MIND_VIEWER_OMP?.endsWith("/wrong/bin/omp") ?? false;
    if (unconfigured) {
      const windowHost = createWindowHost({ cwd: dataDir, pick: async () => null });
      phase = "discover the unconfigured destination";
      const discovery = await windowHost.discover();
      const open = discovery !== null && "choices" in discovery &&
        discovery.choices.some((choice) =>
          choice.tier === "pure_reasoning" && choice.target.tier === "pure_reasoning" &&
          choice.destination !== undefined);
      const closed = !open;
      phase = "record the unconfigured destination result";
      await Storage.setItem("boundary", JSON.stringify({ closed }));
      return;
    }
    const windowHost = createWindowHost({
      cwd: dataDir,
      pick: async () => null,
      connect: wrong ? mismatchedHub : cachedHub,
    });
    const startTarget = windowHost.startTarget;
    if (startTarget === undefined) {
      throw new Error("the window host has no target entry");
    }
    if (wrong) {
      const target: PureReasoningTarget = {
        tier: "pure_reasoning",
        harness: "omp",
        host: new URL(consent.baseUrl).host,
        provider: consent.provider,
        id: consent.modelId,
        api: consent.api,
      };
      phase = "start the host with a mismatched destination";
      host = await startTarget.call(windowHost, target, "wrong-destination");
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
    const { configured, control } = await discover(windowHost);
    phase = "start the pinned host";
    host = await startTarget.call(windowHost, configured.target, "pinned");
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
    if (sharedHub) await sharedHub.close();
  }
})();
