// The pre-prompt check: the destination, empty tools, empty history and
// explicitly empty system context must all hold, or nothing is sent. A
// missing field is a refusal, never an empty set.
import { assertPromptMessage } from "./frame";

export interface HostConsent {
  provider: string;
  modelId: string;
  api: string;
  baseUrl: string;
}

export interface PreparedDestination {
  provider: string;
  modelId: string;
  api: string;
  baseUrl: string;
  systemPrompt: [];
  tools: [];
  messageCount: 0;
  available: string[];
}

export type PreludeDecision =
  | { ok: true; value: PreparedDestination }
  | { ok: false; refusal: HostRefusal };

export class HostRefusal extends Error {}
export class DestinationChanged extends HostRefusal {}

function refuse(reason: string): PreludeDecision {
  return { ok: false, refusal: new HostRefusal(reason) };
}

function object(value: unknown): Record<string, unknown> | null {
  return value !== null && typeof value === "object" && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : null;
}

function readableModel(model: Record<string, unknown>): boolean {
  for (const field of ["provider", "id", "api"]) {
    const value = model[field];
    if (typeof value !== "string" || value.trim().length === 0) return false;
  }
  if (typeof model.baseUrl !== "string") return false;
  try {
    return new URL(model.baseUrl).host.length > 0;
  } catch {
    return false;
  }
}

/**
 * Checks one `get_state` snapshot and one `get_available_models` response
 * against the consent-bound destination.
 */
export function checkPrelude(
  state: unknown,
  availableModels: unknown,
  consent: HostConsent,
): PreludeDecision {
  const snapshot = object(state);
  if (snapshot === null) {
    return refuse("the session state is missing");
  }
  if (!Array.isArray(snapshot.systemPrompt) || snapshot.systemPrompt.length !== 0) {
    return refuse("the system prompt is not explicitly empty");
  }
  if (!Array.isArray(snapshot.dumpTools) || snapshot.dumpTools.length !== 0) {
    return refuse("the tool surface is not explicitly empty");
  }
  if (snapshot.messageCount !== 0) {
    return refuse("the session history is not empty");
  }
  const model = object(snapshot.model);
  if (model === null || !readableModel(model)) {
    return refuse("the session model is missing or unreadable");
  }
  const models = object(availableModels)?.models;
  if (!Array.isArray(models) || models.length !== 1) {
    return refuse("the model list does not hold the pinned model alone");
  }
  const only = object(models[0]);
  if (
    only === null || only.provider !== model.provider || only.id !== model.id ||
    only.api !== model.api || only.baseUrl !== model.baseUrl
  ) {
    return refuse("the available model differs from the session");
  }
  if (
    model.provider !== consent.provider || model.id !== consent.modelId ||
    model.api !== consent.api || model.baseUrl !== consent.baseUrl
  ) {
    return {
      ok: false,
      refusal: new DestinationChanged("the session destination differs from the consent"),
    };
  }
  return {
    ok: true,
    value: {
      provider: consent.provider,
      modelId: consent.modelId,
      api: consent.api,
      baseUrl: consent.baseUrl,
      systemPrompt: [],
      tools: [],
      messageCount: 0,
      available: [`${consent.provider}/${consent.modelId}`],
    },
  };
}

/**
 * Writes one prompt line only after a successful prelude. Callers cannot
 * bypass the check by passing a raw state.
 */
export function sendRolePrompt(
  write: (line: string) => void,
  decision: PreludeDecision,
  id: string,
  message: string,
): PreparedDestination {
  if (!decision.ok) {
    throw decision.refusal;
  }
  assertPromptMessage(message);
  write(`${JSON.stringify({ id, type: "prompt", message })}\n`);
  return decision.value;
}
