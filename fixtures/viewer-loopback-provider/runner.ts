// The non-UI app module the staged process-boundary test opens. The fixture
// runner copies it into the ephemeral app copy, where the shipping
// capabilities apply. It drives one real omp RPC session against the
// loopback-only provider fixture and writes a compact result to Storage.
import { Storage } from "nsh";
import process from "process";
import { dirname, join } from "path";
import fs from "fs/promises";

type Json = Record<string, unknown>;

interface BoundaryResult {
  ready?: string;
  provider?: string;
  modelId?: string;
  api?: string;
  baseUrl?: string;
  messageCount?: number;
  tools?: unknown[];
  available?: string[];
  status?: string;
  settled?: boolean;
  agentInvoked?: boolean;
  text?: string;
  error?: string;
}

const agentDir = process.env.PI_CODING_AGENT_DIR ?? "";
const stageRoot = dirname(agentDir);
const cwd = join(stageRoot, "data", "run");
const overlay = join(agentDir, "overlay.yml");
const synthetic = { instructions: "return the loopback fixture JSON", output_schema: { type: "object" } };
const args = [
  "--mode", "rpc", "--no-session", "--no-tools", "--no-context-files", "--no-rules",
  "--no-skills", "--no-extensions", "--no-lsp", "--no-pty", "--no-judge", "--no-spotlight",
  "--no-title", "--no-ui", "--thinking", "off", "--model", "loopback/synthetic-model",
  "--config", overlay, "--system-prompt", "mind-viewer synthetic role prompt", "--offline",
];

function object(value: unknown): Json | null {
  return value !== null && typeof value === "object" && !Array.isArray(value)
    ? (value as Json)
    : null;
}

function stringValue(value: unknown): string | undefined {
  return typeof value === "string" ? value : undefined;
}

async function run(): Promise<BoundaryResult> {
  if (agentDir.length === 0) {
    throw new Error("PI_CODING_AGENT_DIR is not configured");
  }
  await fs.mkdir(cwd, { recursive: true });
  const frames: Json[] = [];
  const stderr: string[] = [];
  const child = process.spawn("omp", args, { stdin: "pipe", lines: true, cwd });
  const waitFor = async (predicate: (frame: Json) => boolean, ms: number): Promise<Json> => {
    const deadline = Date.now() + ms;
    while (Date.now() < deadline) {
      const frame = frames.find(predicate);
      if (frame) {
        return frame;
      }
      const { promise, resolve } = Promise.withResolvers<void>();
      setTimeout(resolve, 25);
      await promise;
    }
    const kinds = frames.map((frame) => stringValue(frame.type) ?? "unknown").join(", ");
    throw new Error(`timed out waiting for an omp frame; received ${kinds || "none"}`);
  };
  const request = async (id: string, command: Json): Promise<Json> => {
    child.write(`${JSON.stringify({ id, ...command })}\n`);
    const frame = await waitFor((reply) => reply.type === "response" && reply.id === id, 10_000);
    if (frame.success !== true) {
      throw new Error(`${stringValue(command.type) ?? "command"} failed: ${stringValue(frame.error) ?? "unknown"}`);
    }
    return object(frame.data) ?? {};
  };
  try {
    child.on("stdout", (line: string) => {
      try {
        const frame = object(JSON.parse(line));
        if (frame) {
          frames.push(frame);
        }
      } catch {}
    });
    child.on("stderr", (line: string) => {
      if (stderr.length < 8) {
        stderr.push(line.slice(0, 300));
      }
    });

    const ready = await waitFor((frame) => frame.type === "ready", 60_000);
    const state = await request("state", { type: "get_state" });
    const models = await request("models", { type: "get_available_models" });
    await request("clear", { type: "clear_context" });
    child.write(`${JSON.stringify({ id: "p1", type: "prompt", message: JSON.stringify(synthetic) })}\n`);
    const promptResponse = await waitFor((frame) => frame.type === "response" && frame.id === "p1", 10_000);
    if (promptResponse.success !== true) {
      throw new Error(`prompt failed: ${stringValue(promptResponse.error) ?? "unknown"}`);
    }
    const promptResult = await waitFor((frame) => frame.type === "prompt_result" && frame.id === "p1", 60_000);
    const text = await request("text", { type: "get_last_assistant_text" });
    const model = object(state.model) ?? {};
    const available = (Array.isArray(models.models) ? models.models : []).map((entry) => {
      const candidate = object(entry) ?? {};
      return `${stringValue(candidate.provider) ?? "?"}/${stringValue(candidate.id) ?? "?"}`;
    });
    return {
      ready: stringValue(ready.type),
      provider: stringValue(model.provider),
      modelId: stringValue(model.id),
      api: stringValue(model.api),
      baseUrl: stringValue(model.baseUrl),
      messageCount: typeof state.messageCount === "number" ? state.messageCount : undefined,
      tools: Array.isArray(state.dumpTools) ? state.dumpTools : undefined,
      available,
      status: stringValue(promptResult.status),
      settled: promptResult.sessionSettled === true,
      agentInvoked: promptResult.agentInvoked === true,
      text: stringValue(text.text),
    };
  } catch (error) {
    const suffix = stderr.length > 0 ? `\nomp stderr:\n${stderr.join("\n")}` : "";
    throw new Error(`${String(error)}${suffix}`);
  } finally {
    try {
      child.end();
    } catch {}
    try {
      child.kill();
    } catch {}
  }
}

(async () => {
  try {
    const result = await run();
    await Storage.setItem("boundary", JSON.stringify(result));
  } catch (error) {
    const result: BoundaryResult = { error: String(error) };
    await Storage.setItem("boundary", JSON.stringify(result));
  }
})();
