// The sanitized form of the destination a user agrees to: the origin's host of
// the configured base URL, the provider, the model and its API.
//
// Nothing here reads a settings file or guesses at a default.
import type { HostDestination, ResolvedDestination } from "../reasoning/hub";

export type { HostDestination, ResolvedDestination } from "../reasoning/hub";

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

