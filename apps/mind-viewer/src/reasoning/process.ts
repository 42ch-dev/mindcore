// The real omp host process: an application-owned run directory with one
// app-written `.env` (NULL_PROMPT=true), an application-owned overlay, and
// the RPC session. Every prompt is preceded by the session controls and the
// preflight; a refusal, close, exit or write failure writes nothing further.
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
  /** The library's role-call identity; it may repeat across retries. */
  callId?: string;
  /** The fresh wire command id used for this attempt. */
  wireId: string;
}

export interface OmpHost {
  readonly pid: number;
  /** Clears context and verifies the empty system/tools/history and pinned model. */
  prepare(): Promise<PreparedDestination>;
  /** Verifies again, sends one exact frame, and returns the completed turn. */
  prompt(request: RoleFrameRequest, callId?: string): Promise<HostTurn>;
  /** The currently available model selectors; the fixture control uses it. */
  availableModels(): Promise<string[]>;
  /** Progress frames only; command responses (including get_state) stay internal. */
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
  private wake: (() => void) | null = null;
  private fatal: Error | null = null;
  private counter = 0;
  private ready: Promise<void> | null = null;
  private closed = false;
  private queue: Promise<unknown> = Promise.resolve();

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
          if (frame.type !== "response") {
            for (const listener of this.listeners) {
              listener(frame);
            }
          }
        }
        if (completed.length > 0) {
          this.signal();
        }
      } catch (error) {
        this.fatal = error instanceof Error ? error : new Error(String(error));
        this.signal();
      }
    });
    child.on("exit", () => {
      if (!this.closed) {
        this.fatal ??= new Error("the omp process exited");
        this.signal();
      }
    });
  }

  private signal(): void {
    const wake = this.wake;
    this.wake = null;
    wake?.();
  }

  private async waitFor(
    predicate: (frame: JsonFrame) => boolean,
    ms: number,
    start = 0,
  ): Promise<JsonFrame> {
    const deadline = Date.now() + ms;
    while (Date.now() < deadline) {
      if (this.fatal) {
        throw this.fatal;
      }
      const found = this.frames.slice(start).find(predicate);
      if (found) {
        return found;
      }
      const { promise, resolve } = Promise.withResolvers<void>();
      this.wake = resolve;
      const timer = setTimeout(() => {
        if (this.wake === resolve) {
          this.wake = null;
        }
        resolve();
      }, 25);
      await promise;
      clearTimeout(timer);
    }
    throw new Error("the omp frame timed out");
  }

  private write(line: string): void {
    if (this.closed) {
      throw new Error("the omp host is closed");
    }
    if (this.fatal) {
      throw this.fatal;
    }
    try {
      this.child.write(line);
    } catch (error) {
      this.fatal = error instanceof Error ? error : new Error(String(error));
      this.signal();
      throw this.fatal;
    }
  }

  private async request(
    id: string,
    command: Record<string, unknown>,
    ms = 10_000,
  ): Promise<Record<string, unknown>> {
    const start = this.frames.length;
    this.write(`${JSON.stringify({ id, ...command })}\n`);
    const frame = await this.waitFor(
      (candidate) => candidate.type === "response" && candidate.id === id,
      ms,
      start,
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

  private async disableSessionControls(n: number): Promise<void> {
    const fast = await this.request(`fast-${n}`, { type: "set_fast_mode", enabled: false });
    if (fast.enabled !== undefined && fast.enabled !== false) {
      throw new Error("fast mode could not be disabled");
    }
    const compact = await this.request(`compact-${n}`, {
      type: "set_auto_compaction",
      enabled: false,
    });
    if (compact.enabled !== undefined && compact.enabled !== false) {
      throw new Error("auto-compaction could not be disabled");
    }
  }

  private async verify(): Promise<PreludeDecision> {
    await this.ensureReady();
    const n = ++this.counter;
    await this.disableSessionControls(n);
    await this.request(`clear-${n}`, { type: "clear_context" });
    const state = await this.request(`state-${n}`, { type: "get_state" });
    const models = await this.request(`models-${n}`, { type: "get_available_models" });
    return checkPrelude(state, models, this.consent);
  }

  private runExclusive<T>(work: () => Promise<T>): Promise<T> {
    const start = () => {
      this.frames.length = 0;
      return work();
    };
    const run = this.queue.then(start, start);
    this.queue = run.then(
      () => undefined,
      () => undefined,
    );
    return run;
  }

  prepare(): Promise<PreparedDestination> {
    return this.runExclusive(async () => {
      const decision = await this.verify();
      if (!decision.ok) {
        throw new HostRefusal(decision.reason);
      }
      return decision.value;
    });
  }

  availableModels(): Promise<string[]> {
    return this.runExclusive(async () => {
      await this.ensureReady();
      const data = await this.request(`models-${++this.counter}`, {
        type: "get_available_models",
      });
      const models = object(data)?.models;
      if (!Array.isArray(models)) {
        throw new Error("the model list is missing");
      }
      return models.map((entry) => {
        const model = object(entry) ?? {};
        return `${stringValue(model.provider) ?? "?"}/${stringValue(model.id) ?? "?"}`;
      });
    });
  }

  prompt(request: RoleFrameRequest, callId?: string): Promise<HostTurn> {
    return this.runExclusive(async () => {
      const decision = await this.verify();
      if (!decision.ok) {
        throw new HostRefusal(decision.reason);
      }
      const wireId = `wire-${++this.counter}`;
      const message = encodeFrame(buildFrame(request));
      const start = this.frames.length;
      const prepared = sendRolePrompt(
        (line) => {
          this.write(line);
        },
        decision,
        wireId,
        message,
      );
      const response = await this.waitFor(
        (frame) => frame.type === "response" && frame.id === wireId,
        10_000,
        start,
      );
      if (response.success !== true || object(response.data)?.agentInvoked === false) {
        throw new Error("the prompt was not accepted as a role call");
      }
      const result = await this.waitFor(
        (frame) => frame.type === "prompt_result" && frame.id === wireId,
        60_000,
        start,
      );
      if (result.status !== "completed" || result.sessionSettled !== true) {
        throw new Error(`the prompt ended ${stringValue(result.status) ?? "without a status"}`);
      }
      const assistants = this.frames
        .slice(start)
        .filter((frame) => frame.type === "message_end")
        .map((frame) => object(frame.message))
        .filter((message): message is Record<string, unknown> => message?.role === "assistant");
      const assistant = assistants[assistants.length - 1];
      const provider = assistant ? stringValue(assistant.provider) : undefined;
      const modelId = assistant ? stringValue(assistant.model) : undefined;
      if (provider !== this.consent.provider || modelId !== this.consent.modelId) {
        throw new Error("the assistant identity differs from the consent");
      }
      const upstreamProvider = assistant ? stringValue(assistant.upstreamProvider) : undefined;
      const upstreamModel = assistant ? stringValue(assistant.upstreamModel) : undefined;
      if (upstreamProvider !== undefined && upstreamProvider !== this.consent.provider) {
        throw new Error("the upstream provider differs from the consent");
      }
      if (upstreamModel !== undefined && upstreamModel !== this.consent.modelId) {
        throw new Error("the upstream model differs from the consent");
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
        callId,
        wireId,
      };
    });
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
    this.fatal ??= new Error("the omp host is closed");
    this.signal();
    try {
      this.child.end();
    } catch {}
    // Native Shell's ChildProcess.kill ends the child's process group
    // (SIGTERM, then SIGKILL after 250 ms), so this closes the omp tree.
    try {
      this.child.kill();
    } catch {}
  }
}

async function spawnSession(options: OmpHostOptions, useOverlay: boolean): Promise<Session> {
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
  if (useOverlay) {
    await fs.writeFile(overlayPath, renderOverlay(options.consent));
  }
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
  ];
  if (useOverlay) {
    args.push("--config", overlayPath);
  }
  args.push("--system-prompt", "", "--append-system-prompt", "", "--offline");
  const child = process.spawn("omp", args, { stdin: "pipe", lines: true, cwd: runDir });
  return new Session(child, options.consent);
}

export async function startOmpHost(options: OmpHostOptions): Promise<OmpHost> {
  return spawnSession(options, true);
}

/**
 * The fixture-only, read-only model control: the same synthetic agent
 * directory with no application overlay. It returns the available model
 * selectors and closes; it exposes no prompt path, so no material can be
 * sent through a no-overlay process even when its catalogue is one model.
 */
export async function discoverModelsWithoutOverlay(options: OmpHostOptions): Promise<string[]> {
  const session = await spawnSession(options, false);
  try {
    return await session.availableModels();
  } finally {
    session.close();
  }
}
