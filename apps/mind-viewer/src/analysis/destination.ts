// The destination the host's pure-reasoning harness resolves, and the sanitized
// form a user agrees to: the origin's host of the configured base URL, the
// provider, the model and its API.
//
// Nothing here reads a settings file or guesses at a default. The destination is
// the exact provider/model/API/base-url of one ready Tier 1 (`pure_reasoning`)
// harness catalog, read through `agents-hub`; no prompt is ever sent.
import type { AgentsHub } from "agents-hub";
import {
  closeHub,
  openHub,
  resolveTier1,
  type HostDestination,
  type ResolvedDestination,
} from "../reasoning/hub";

export type { HostDestination, ResolvedDestination } from "../reasoning/hub";

/** What one destination read needs: the working directory for the hub boundary. */
export interface DestinationReadOptions {
  /** The application's working directory; an empty one names no destination. */
  cwd: string;
  /** Optional provider/model to keep when the catalog holds more than one model. */
  preferred?: { provider: string; modelId: string };
}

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
 * Reads one exact destination off a model-shaped record, or answers `null`
 * when any of the four names is missing: an unset model is the unknown
 * destination, never a default.
 */
export function destinationFromModel(model: unknown): ResolvedDestination | null {
  const record = object(model);
  if (record === null) {
    return null;
  }
  const provider = text(record, "provider");
  const id = "id" in record ? text(record, "id") : text(record, "modelId");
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
 * Reads the exact destination the first ready Tier 1 harness advertises, or
 * answers `null` when no harness, model catalog or exact destination is usable.
 * Discovery and catalog reads send no prompt and close the hub boundary before
 * returning.
 */
export async function readDestination(
  options: DestinationReadOptions,
): Promise<ResolvedDestination | null> {
  if (options.cwd.length === 0) {
    return null;
  }
  let hub: AgentsHub | null = null;
  try {
    hub = await openHub({ cwd: options.cwd });
    const resolved = await resolveTier1(hub, options.preferred);
    return resolved?.destination ?? null;
  } catch {
    return null;
  } finally {
    if (hub !== null) {
      try {
        await closeHub(hub);
      } catch {
        // Reading a destination never leaks a disposal failure.
      }
    }
  }
}
