// Shared prompt-frame helpers for the loopback fixture and its staged runners.
// The kernel's serde_json build preserves object insertion order: payload keys
// first, then instructions and output_schema.
export interface RoleRequest {
  systemPrompt: string;
  outputSchema: unknown;
  payload: string;
}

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
      if (char === '"') inString = true;
      out += char;
    }
  }
  return out;
}

export function roleFrame(request: RoleRequest): string {
  const payload = JSON.parse(request.payload) as Record<string, unknown>;
  return escapeAt(JSON.stringify({
    ...payload,
    instructions: request.systemPrompt,
    output_schema: request.outputSchema,
  }));
}
