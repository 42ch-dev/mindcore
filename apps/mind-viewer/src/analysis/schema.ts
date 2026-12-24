// The reply check the host owes the library: one parsed value against the
// closed schema the library sent with the request. The library validates the
// same reply against the pinned bytes itself; this is the host's own refusal to
// hand over a value the schema does not describe.
//
// The vocabulary is closed on purpose. A schema member this host does not know
// is refused, never skipped, so a library that grows a constraint cannot have
// its reply accepted by a check that silently ignored it.

const KEYWORDS: Record<string, true> = {
  type: true,
  properties: true,
  required: true,
  additionalProperties: true,
  enum: true,
  const: true,
  minLength: true,
  maxLength: true,
  minItems: true,
  maxItems: true,
  items: true,
  oneOf: true,
  minimum: true,
  description: true,
};

/** A JSON type name as the schemas spell it. */
type JsonType = "null" | "boolean" | "number" | "integer" | "string" | "array" | "object";

function object(value: unknown): Record<string, unknown> | null {
  return value !== null && typeof value === "object" && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : null;
}

/** The value's JSON type, with `integer` kept apart from `number`. */
function jsonType(value: unknown): JsonType {
  if (value === null) {
    return "null";
  }
  if (Array.isArray(value)) {
    return "array";
  }
  switch (typeof value) {
    case "boolean":
      return "boolean";
    case "string":
      return "string";
    case "number":
      return Number.isInteger(value) ? "integer" : "number";
    case "object":
      return "object";
    default:
      return "null";
  }
}

function acceptsType(value: unknown, wanted: string): boolean {
  const actual = jsonType(value);
  if (wanted === "number") {
    return actual === "number" || actual === "integer";
  }
  return actual === wanted;
}

function lengthOf(value: unknown): number | null {
  if (typeof value === "string") {
    // JSON Schema counts characters, not bytes.
    return [...value].length;
  }
  if (Array.isArray(value)) {
    return value.length;
  }
  return null;
}

/**
 * Checks one value against one closed schema.
 *
 * Answers `null` when the value satisfies the schema, or a short English reason
 * when it does not; the reason is a host detail, never shown to a user.
 */
export function schemaSatisfied(value: unknown, schema: unknown): string | null {
  const rule = object(schema);
  if (rule === null) {
    return "the reply schema is not an object";
  }
  for (const key of Object.keys(rule)) {
    if (KEYWORDS[key] !== true) {
      return `the reply schema member \`${key}\` is not checked by this host`;
    }
  }

  if ("const" in rule && JSON.stringify(value) !== JSON.stringify(rule.const)) {
    return "the reply is not the schema's constant";
  }
  const allowed = rule.enum;
  if (allowed !== undefined) {
    if (
      !Array.isArray(allowed) ||
      !allowed.some((entry) => JSON.stringify(value) === JSON.stringify(entry))
    ) {
      return "the reply is not one of the schema's values";
    }
  }

  const type = rule.type;
  if (type !== undefined) {
    let accepted = false;
    for (const entry of Array.isArray(type) ? type : [type]) {
      if (typeof entry !== "string") {
        return "the reply schema's type is unreadable";
      }
      accepted = accepted || acceptsType(value, entry);
    }
    if (!accepted) {
      return "the reply has another type than the schema's";
    }
  }

  const minimum = rule.minimum;
  if (minimum !== undefined) {
    if (typeof minimum !== "number") {
      return "the reply schema's bound is unreadable";
    }
    if (typeof value === "number" && value < minimum) {
      return "the reply is below the schema's minimum";
    }
  }

  for (const key of ["minLength", "maxLength", "minItems", "maxItems"]) {
    const bound = rule[key];
    if (bound === undefined) {
      continue;
    }
    if (typeof bound !== "number") {
      return "the reply schema's bound is unreadable";
    }
    const length = lengthOf(value);
    if (length === null) {
      continue;
    }
    const isMinimum = key === "minLength" || key === "minItems";
    if (isMinimum ? length < bound : length > bound) {
      return isMinimum
        ? "the reply is shorter than the schema allows"
        : "the reply is longer than the schema allows";
    }
  }

  if (rule.oneOf !== undefined) {
    if (!Array.isArray(rule.oneOf)) {
      return "the reply schema's alternatives are unreadable";
    }
    const matching = rule.oneOf.filter(
      (alternative) => schemaSatisfied(value, alternative) === null,
    );
    if (matching.length !== 1) {
      return "the reply fits more or fewer of the schema's alternatives than one";
    }
  }

  const members = object(value);
  const properties = rule.properties;
  if (members !== null && (properties !== undefined || rule.additionalProperties !== undefined)) {
    const declared = properties === undefined ? {} : object(properties);
    if (declared === null) {
      return "the reply schema's properties are unreadable";
    }
    for (const [key, member] of Object.entries(members)) {
      const property = Object.hasOwn(declared, key) ? declared[key] : undefined;
      if (property === undefined) {
        const extra = rule.additionalProperties;
        if (extra === false) {
          return "the reply carries a member the schema does not declare";
        }
        if (extra !== true && extra !== undefined) {
          const problem = schemaSatisfied(member, extra);
          if (problem !== null) {
            return problem;
          }
        }
        continue;
      }
      const problem = schemaSatisfied(member, property);
      if (problem !== null) {
        return problem;
      }
    }
    for (const [key, property] of Object.entries(declared)) {
      if (!Object.hasOwn(members, key)) {
        const required = rule.required;
        if (Array.isArray(required) && required.includes(key)) {
          return "the reply is missing a member the schema requires";
        }
        continue;
      }
      const problem = schemaSatisfied(members[key], property);
      if (problem !== null) {
        return problem;
      }
    }
  }

  const required = rule.required;
  if (required !== undefined) {
    if (!Array.isArray(required) || required.some((key) => typeof key !== "string")) {
      return "the reply schema's required members are unreadable";
    }
    if (members === null) {
      // A nullable schema's object members apply only to an object value.
      const types = Array.isArray(type) ? type : [type];
      if (!types.includes("null")) {
        return "the reply is not an object";
      }
    } else {
      for (const key of required) {
        if (!Object.hasOwn(members, key)) {
          return "the reply is missing a member the schema requires";
        }
      }
    }
  }

  const items = rule.items;
  if (items !== undefined && Array.isArray(value)) {
    for (const entry of value) {
      const problem = schemaSatisfied(entry, items);
      if (problem !== null) {
        return problem;
      }
    }
  }

  return null;
}
