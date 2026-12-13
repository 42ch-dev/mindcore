// The real omp host process: an application-owned run directory with one
// app-written `.env` (NULL_PROMPT=true), an application-owned overlay, and
// the RPC session. Every prompt is preceded by the preflight; a refusal
// writes nothing.
import process, { type ChildProcess } from "process";
import fs from "fs/promises";
import { join } from "path";
import { buildFrame, encodeFrame, type RoleFrameRequest } from "./frame";
import { FrameAssembler, type JsonFrame } from "./frames";
import {
  checkPrelude,
  sendRolePrompt,
  HostRefusal,
  type HostConsent,
  type PreparedDestination,
  type PreludeDecision,
} from "./prelude";
import { OVERLAY_FILE_NAME, renderOverlay } from "./overlay";

export type ThinkingLevel = "off" | "minimal" | "low" | "medium" | "high" | "xhigh" | "max";

export interface OmpHostOptions {
  /** The app's data directory; the run directory and overlay live under it. */
  dataDir: string;
  consent: HostConsent;
  thinking?: ThinkingLevel;
}

export interface HostTurn {
  status: "completed";
  text: string;
  provider: string;
  modelId: string;
  settled: true;
  prepared: PreparedDestination;
}

export interface OmpHost {
  readonly pid: number;
  /** Clears context and verifies the empty system/tools/history and pinned model. */
  prepare(): Promise<PreparedDestination>;
  /** Verifies again, sends one exact frame, and returns the completed turn. */
  prompt(request: RoleFrameRequest, id?: string): Promise<HostTurn>;
  onFrame(listener: (frame: JsonFrame) => void): () => void;
  close(): void;
}

export { HostRefusal } from "./prelude";
export type { HostConsent, PreparedDestination } from "./prelude";

function object(value: unknown): Record<string, unknown> | null {
  return value !== null && typeof value === "object" && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : null;
}

function stringValue(value: unknown): string | undefined {
  return typeof value === "string" ? value : undefined;
}

const THINKING_LEVELS: ThinkingLevel[] = [
  "off",
  "minimal",
  "low",
  "medium",
  "high",
  "xhigh",
  "max",
];

class Session implements OmpHost {
  readonly pid: number;
  private readonly consent: HostConsent;
  private readonly child: ChildProcess;
  private readonly assembler = new FrameAssembler();
  private readonly frames: JsonFrame[] = [];
  private readonly listeners = new Set<(frame: JsonFrame) => void>();
  private readonly waiters: Array<() => void> = [];
  private fatal: Error | null = null;
  private counter = 0;
  private ready: Promise<void> | null = null;
  private closed = false;

  constructor(child: ChildProcess, consent: HostConsent) {
    this.child = child;
    this.pid = child.pid;
    this.consent = consent;
    child.on("stdout", (line: string) => {
      if (line.length === 0) {
        return;
      }
      try {
        const completed = this.assembler.pushLine(line);
        for (const frame of completed) {
          this.frames.push(frame);
          for (const listener of this.listeners) {
            listener(frame);
          }
        }
        if (completed.length > 0) {
          this.wake();
        }
      } catch (error) {
        this.fatal = error instanceof Error ? error : new Error(String(error));
        this.wake();
      }
    });
  }

  private wake(): void {
    for (const resolve of this.waiters.splice(0)) {
      resolve();
    }
  }

  private async waitFor(predicate: (frame: JsonFrame) => boolean, ms: number): Promise<JsonFrame> {
    const deadline = Date.now() + ms;
    while (Date.now() < deadline) {
      if (this.fatal) {
        throw this.fatal;
      }
      const found = this.frames.find(predicate);
      if (found) {
        return found;
      }
      const { promise, resolve } = Promise.withResolvers<void>();
      this.waiters.push(resolve);
      setTimeout(resolve, 25);
      await promise;
    }
    throw new Error("the omp frame timed out");
  }

  private async request(
    id: string,
    command: Record<string, unknown>,
    ms = 10_000,
  ): Promise<Record<string, unknown>> {
    if (this.closed) {
      throw new Error("the omp host is closed");
    }
    this.child.write(`${JSON.stringify({ id, ...command })}\n`);
    const frame = await this.waitFor(
      (candidate) => candidate.type === "response" && candidate.id === id,
      ms,
    );
    if (frame.success !== true) {
      throw new Error(`${stringValue(command.type) ?? "command"} failed`);
    }
    return object(frame.data) ?? {};
  }

  private async ensureReady(): Promise<void> {
    if (this.ready) {
      return this.ready;
    }
    this.ready = (async () => {
      const ready = await this.waitFor((frame) => frame.type === "ready", 60_000);
      const supported = ready.supportedProtocolVersions;
      if (Array.isArray(supported) && !supported.includes(2)) {
        throw new Error("the omp RPC protocol does not support version 2");
      }
      await this.request("protocol", { type: "negotiate_protocol", protocolVersion: 2 });
    })();
    return this.ready;
  }

  private async verify(): Promise<PreludeDecision> {
    await this.ensureReady();
    const n = ++this.counter;
    await this.request(`clear-${n}`, { type: "clear_context" });
    const state = await this.request(`state-${n}`, { type: "get_state" });
    const models = await this.request(`models-${n}`, { type: "get_available_models" });
    return checkPrelude(state, models, this.consent);
  }

  async prepare(): Promise<PreparedDestination> {
    const decision = await this.verify();
    if (!decision.ok) {
      throw new HostRefusal(decision.reason);
    }
    return decision.value;
  }

  async prompt(request: RoleFrameRequest, id?: string): Promise<HostTurn> {
    const name = id ?? `prompt-${++this.counter}`;
    const decision = await this.verify();
    const message = encodeFrame(buildFrame(request));
    const prepared = sendRolePrompt(
      (line) => {
        this.child.write(line);
      },
      decision,
      name,
      message,
    );
    const response = await this.waitFor(
      (frame) => frame.type === "response" && frame.id === name,
      10_000,
    );
    if (response.success !== true || object(response.data)?.agentInvoked === false) {
      throw new Error("the prompt was not accepted as a role call");
    }
    const result = await this.waitFor(
      (frame) => frame.type === "prompt_result" && frame.id === name,
      60_000,
    );
    if (result.status !== "completed" || result.sessionSettled !== true) {
      throw new Error(`the prompt ended ${stringValue(result.status) ?? "without a status"}`);
    }
    const assistants = this.frames
      .filter((frame) => frame.type === "message_end")
      .map((frame) => object(frame.message))
      .filter((message): message is Record<string, unknown> => message?.role === "assistant");
    const assistant = assistants[assistants.length - 1];
    const provider = assistant ? stringValue(assistant.provider) : undefined;
    const modelId = assistant ? stringValue(assistant.model) : undefined;
    if (provider !== this.consent.provider || modelId !== this.consent.modelId) {
      throw new Error("the assistant identity differs from the consent");
    }
    const textData = await this.request(`text-${++this.counter}`, {
      type: "get_last_assistant_text",
    });
    const text = stringValue(textData.text);
    if (text === undefined) {
      throw new Error("the assistant text is missing");
    }
    return {
      status: "completed",
      text,
      provider,
      modelId,
      settled: true,
      prepared,
    };
  }

  onFrame(listener: (frame: JsonFrame) => void): () => void {
    this.listeners.add(listener);
    return () => {
      this.listeners.delete(listener);
    };
  }

  close(): void {
    if (this.closed) {
      return;
    }
    this.closed = true;
    try {
      this.child.end();
    } catch {}
    try {
      this.child.kill();
    } catch {}
  }
}

export async function startOmpHost(options: OmpHostOptions): Promise<OmpHost> {
  if (options.dataDir.length === 0) {
    throw new Error("the app data directory is missing");
  }
  for (const value of [
    options.consent.provider,
    options.consent.modelId,
    options.consent.api,
    options.consent.baseUrl,
  ]) {
    if (value.length === 0) {
      throw new Error("the consent destination is incomplete");
    }
  }
  const thinking = options.thinking ?? "off";
  if (!THINKING_LEVELS.includes(thinking)) {
    throw new Error("the thinking level must be explicit");
  }
  const runDir = join(options.dataDir, "run");
  const overlayPath = join(options.dataDir, OVERLAY_FILE_NAME);
  await fs.mkdir(runDir, { recursive: true });
  await fs.writeFile(join(runDir, ".env"), "NULL_PROMPT=true\n");
  await fs.writeFile(overlayPath, renderOverlay(options.consent));
  const args = [
    "--mode", "rpc",
    "--no-session",
    "--no-tools",
    "--no-context-files",
    "--no-rules",
    "--no-skills",
    "--no-extensions",
    "--no-lsp",
    "--no-pty",
    "--no-judge",
    "--no-spotlight",
    "--no-title",
    "--no-ui",
    "--thinking", thinking,
    "--model", `${options.consent.provider}/${options.consent.modelId}`,
    "--config", overlayPath,
    "--system-prompt", "",
    "--append-system-prompt", "",
    "--offline",
  ];
  const child = process.spawn("omp", args, { stdin: "pipe", lines: true, cwd: runDir });
  return new Session(child, options.consent);
}
