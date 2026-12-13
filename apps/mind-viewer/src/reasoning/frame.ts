// One role call as a single JSON document. The host encodes it once, after
// escaping `@` inside JSON strings, so omp's mention and command paths never
// see a literal mention or a leading slash.
export type RoleFrame = Record<string, unknown>;

export interface RoleFrameRequest {
  /** The library's methodology text; it travels inside the frame, not as a system prompt. */
  systemPrompt: string;
  /** The library's output schema, carried as `output_schema`. */
  outputSchema: unknown;
  /** The library's payload as an ordinary JSON object string. */
  payload: string;
}

function object(value: unknown): Record<string, unknown> | null {
  return value !== null && typeof value === "object" && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : null;
}

/** Builds `{ instructions, output_schema, ...payload }` from one RoleRequest. */
export function buildFrame(request: RoleFrameRequest): RoleFrame {
  const payload = object(JSON.parse(request.payload));
  if (payload === null) {
    throw new Error("the role payload is not a JSON object");
  }
  return {
    instructions: request.systemPrompt,
    output_schema: request.outputSchema,
    ...payload,
  };
}

/**
 * Writes `@` as `\u0040` inside JSON strings only. The result is still one
 * JSON document that decodes to the input, so an `@` in the frame cannot
 * become a mention while a `\@` in the source stays that text.
 */
export function escapeAt(json: string): string {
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
      if (char === '"') {
        inString = true;
      }
      out += char;
    }
  }
  return out;
}

/** Refuses anything omp could read as a mention or a command. */
export function assertPromptMessage(message: string, frame?: RoleFrame): void {
  if (!message.startsWith("{")) {
    throw new Error("the prompt is not one JSON document");
  }
  if (message.includes("@")) {
    throw new Error("the prompt still holds a literal @");
  }
  const parsed: unknown = JSON.parse(message);
  if (frame !== undefined && JSON.stringify(parsed) !== JSON.stringify(frame)) {
    throw new Error("the prompt does not decode to the frame");
  }
}

/** Encodes one frame for the stdin prompt field and proves the round trip. */
export function encodeFrame(frame: RoleFrame): string {
  const message = escapeAt(JSON.stringify(frame));
  assertPromptMessage(message, frame);
  return message;
}
