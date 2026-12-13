// The destination the host's omp actually resolves, and the sanitized form a
// user agrees to: the origin's host of the configured base URL, the provider,
// the model and its API.
//
// Nothing here reads a settings file or guesses at a default. The destination is
// the model member of the process's own `get_state`, read from one read-only
// process that is started without a pinned model and closed before this
// answers: no prompt is ever written to it. The full base URL stays in memory
// for the preflight alone; the path, query and credentials never leave this
// module.
import fs from "fs/promises";
import { join } from "path";
import process, { type ChildProcess } from "process";

import { FrameAssembler, type JsonFrame } from "../reasoning/frames";

/** The destination the omp process reported; held in memory for the preflight alone. */
export interface ResolvedDestination {
  provider: string;
  modelId: string;
  api: string;
  baseUrl: string;
}

/** What the consent may show: a host, a provider, a model and an API, nothing else. */
export interface HostDestination {
  /** The base URL's origin host, port included; the path, query and credentials are dropped. */
  host: string;
  provider: string;
  id: string;
  api: string;
}

/** What one destination read needs: the app's data directory, and how long omp may take. */
export interface DestinationReadOptions {
  /** The application's data directory; the read refuses an empty one. */
  dataDir: string;
  /** How long the read-only process may take to name its destination; default 30 s. */
  timeoutMs?: number;
}

const DISCOVERY_TIMEOUT_MS = 30_000;

/** The overlay file a destination read writes beside the run's own. */
const DISCOVERY_OVERLAY_FILE_NAME = "destination.yml";

/**
 * The destination-independent overlay a read-only process starts with: startup
 * traffic off, fallback and the advisor irrelevant because no prompt is sent.
 * The pinned model, its enabled-model restriction and the provider's
 * server-side switch belong to the run's own overlay, written once the
 * destination is known.
 */
const DISCOVERY_OVERLAY = [
  "retry:",
  "  modelFallback: false",
  "  fallbackOn: any",
  "advisor:",
  "  enabled: false",
  "magicKeywords:",
  "  enabled: false",
  "models:",
  "  offline: true",
  "  noJudge: true",
  "  noSpotlight: true",
  "update:",
  "  auto: false",
  "telemetry:",
  "  otlpExportEnabled: false",
  "",
].join("\n");

function object(value: unknown): Record<string, unknown> | null {
  return value !== null && typeof value === "object" && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : null;
}

function text(record: Record<string, unknown>, key: string): string | null {
  const value = record[key];
  return typeof value === "string" && value.length > 0 ? value : null;
}

/**
 * Reads the destination off one `get_state` model member, or answers `null`
 * when any of the four names is missing: an unset model is the unknown
 * destination, never a default.
 */
export function destinationFromModel(model: unknown): ResolvedDestination | null {
  const record = object(model);
  if (record === null) {
    return null;
  }
  const provider = text(record, "provider");
  const id = text(record, "id");
  const api = text(record, "api");
  const baseUrl = text(record, "baseUrl");
  if (provider === null || id === null || api === null || baseUrl === null) {
    return null;
  }
  return { provider, modelId: id, api, baseUrl };
}

/** The sanitized destination, or `null` when there is no origin host to name. */
export function sanitizeDestination(resolved: ResolvedDestination): HostDestination | null {
  if (
    resolved.provider.length === 0 ||
    resolved.modelId.length === 0 ||
    resolved.api.length === 0
  ) {
    return null;
  }
  let url: URL;
  try {
    url = new URL(resolved.baseUrl);
  } catch {
    return null;
  }
  if (url.host.length === 0) {
    return null;
  }
  return { host: url.host, provider: resolved.provider, id: resolved.modelId, api: resolved.api };
}

/**
 * Reads the destination one read-only omp process resolves, or answers `null`
 * when the process names none.
 *
 * The process starts under the same isolation flags the run uses, minus the
 * pinned model: no tools, no ambient instructions, no session, offline. It
 * answers `get_state` once and is closed; no prompt, payload or document is
 * written to it, so nothing leaves the machine here.
 */
export async function readDestination(
  options: DestinationReadOptions,
): Promise<ResolvedDestination | null> {
  if (options.dataDir.length === 0) {
    return null;
  }
  const runDir = join(options.dataDir, "destination");
  const overlayPath = join(options.dataDir, DISCOVERY_OVERLAY_FILE_NAME);
  let child: ChildProcess | null = null;
  try {
    await fs.mkdir(runDir, { recursive: true });
    await fs.writeFile(overlayPath, DISCOVERY_OVERLAY);
    child = process.spawn(
      "omp",
      [
        "--mode",
        "rpc",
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
        "--thinking",
        "off",
        "--config",
        overlayPath,
        "--system-prompt",
        "",
        "--append-system-prompt",
        "",
        "--offline",
      ],
      { stdin: "pipe", lines: true, cwd: runDir },
    );
    return await stateOf(child, options.timeoutMs ?? DISCOVERY_TIMEOUT_MS);
  } catch {
    return null;
  } finally {
    if (child !== null) {
      try {
        child.end();
      } catch {}
      try {
        child.kill();
      } catch {}
    }
  }
}

/** The handshake and the one state read of a read-only process. */
async function stateOf(
  child: ChildProcess,
  timeoutMs: number,
): Promise<ResolvedDestination | null> {
  const assembler = new FrameAssembler();
  const frames: JsonFrame[] = [];
  let wake: (() => void) | null = null;
  let fatal: Error | null = null;
  const signal = () => {
    const waiting = wake;
    wake = null;
    waiting?.();
  };
  child.on("stdout", (line: string) => {
    if (line.length === 0) {
      return;
    }
    try {
      for (const frame of assembler.pushLine(line)) {
        frames.push(frame);
      }
      signal();
    } catch (error) {
      fatal = error instanceof Error ? error : new Error(String(error));
      signal();
    }
  });
  child.on("exit", () => {
    fatal ??= new Error("the omp process exited before it named a destination");
    signal();
  });

  const deadline = Date.now() + timeoutMs;
  const waitFor = async (predicate: (frame: JsonFrame) => boolean): Promise<JsonFrame> => {
    while (Date.now() < deadline) {
      if (fatal !== null) {
        throw fatal;
      }
      const found = frames.find(predicate);
      if (found !== undefined) {
        return found;
      }
      const { promise, resolve } = Promise.withResolvers<void>();
      wake = resolve;
      const timer = setTimeout(() => {
        if (wake === resolve) {
          wake = null;
        }
        resolve();
      }, 25);
      await promise;
      clearTimeout(timer);
    }
    throw new Error("the omp destination read timed out");
  };

  const ready = await waitFor((frame) => frame.type === "ready");
  const supported = ready.supportedProtocolVersions;
  if (Array.isArray(supported) && !supported.includes(2)) {
    throw new Error("the omp RPC protocol does not support version 2");
  }
  child.write(`${JSON.stringify({ id: "negotiate", type: "negotiate_protocol", protocolVersion: 2 })}\n`);
  const negotiated = await waitFor(
    (frame) => frame.type === "response" && frame.id === "negotiate",
  );
  if (negotiated.success !== true) {
    throw new Error("the omp protocol negotiation failed");
  }
  child.write(`${JSON.stringify({ id: "destination", type: "get_state" })}\n`);
  const state = await waitFor((frame) => frame.type === "response" && frame.id === "destination");
  if (state.success !== true) {
    return null;
  }
  return destinationFromModel(object(state.data)?.model);
}
