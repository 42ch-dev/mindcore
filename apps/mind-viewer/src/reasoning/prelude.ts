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
  | { ok: false; reason: string };

export class HostRefusal extends Error {}

function object(value: unknown): Record<string, unknown> | null {
  return value !== null && typeof value === "object" && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : null;
}

function stringField(record: Record<string, unknown>, key: string): string | null {
  const value = record[key];
  return typeof value === "string" ? value : null;
}

function destinationMatches(record: Record<string, unknown>, consent: HostConsent): boolean {
  return (
    stringField(record, "provider") === consent.provider &&
    stringField(record, "id") === consent.modelId &&
    stringField(record, "api") === consent.api &&
    stringField(record, "baseUrl") === consent.baseUrl
  );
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
    return { ok: false, reason: "the session state is missing" };
  }
  if (!Array.isArray(snapshot.systemPrompt) || snapshot.systemPrompt.length !== 0) {
    return { ok: false, reason: "the system prompt is not explicitly empty" };
  }
  if (!Array.isArray(snapshot.dumpTools) || snapshot.dumpTools.length !== 0) {
    return { ok: false, reason: "the tool surface is not explicitly empty" };
  }
  if (snapshot.messageCount !== 0) {
    return { ok: false, reason: "the session history is not empty" };
  }
  const model = object(snapshot.model);
  if (model === null) {
    return { ok: false, reason: "the session model is missing" };
  }
  if (!destinationMatches(model, consent)) {
    return { ok: false, reason: "the session destination differs from the consent" };
  }
  const response = object(availableModels);
  const models = response?.models;
  if (!Array.isArray(models) || models.length !== 1) {
    return { ok: false, reason: "the model list does not hold the pinned model alone" };
  }
  const only = object(models[0]);
  if (only === null || !destinationMatches(only, consent)) {
    return { ok: false, reason: "the available model differs from the consent" };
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
    throw new HostRefusal(decision.reason);
  }
  assertPromptMessage(message);
  write(`${JSON.stringify({ id, type: "prompt", message })}\n`);
  return decision.value;
}
