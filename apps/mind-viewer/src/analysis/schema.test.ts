// The host's own reply check against the schemas the library sends: the closed
// shape each role must answer, and a vocabulary the host refuses to guess at.
import { expect, test } from "nsh/test";

import { schemaSatisfied } from "./schema";

/** `ingest::perspective::access_schema()`: the access leg's closed reply. */
const ACCESS_SCHEMA = {
  type: "object",
  properties: {
    access: {
      type: "string",
      enum: ["experienced", "learned", "receipt", "own_record", "none"],
    },
    anchors: { type: "array", maxItems: 8, items: { type: "string", minLength: 1 } },
    date_quote: { type: ["string", "null"], minLength: 1, maxLength: 240 },
  },
  required: ["access", "anchors", "date_quote"],
  additionalProperties: false,
};

/** `ingest::methodology::reviewer_schema()`: one decision per claim, closed. */
const REVIEWER_SCHEMA = {
  type: "object",
  properties: {
    decisions: {
      type: "array",
      items: {
        type: "object",
        properties: {
          index: { type: "integer", minimum: 0 },
          action: { type: "string", enum: ["accept", "reject", "revise"] },
          reason: { type: "string", minLength: 1 },
          kind: { type: ["string", "null"], minLength: 1 },
          content: {
            type: ["object", "null"],
            properties: { text: { type: "string", minLength: 1 } },
            required: ["text"],
            additionalProperties: false,
          },
        },
        required: ["index", "action", "reason", "kind", "content"],
        additionalProperties: false,
      },
    },
  },
  required: ["decisions"],
  additionalProperties: false,
};

test("an access reply is accepted exactly as its schema describes it", () => {
  expect(
    schemaSatisfied({ access: "none", anchors: [], date_quote: null }, ACCESS_SCHEMA),
  ).toBeNull();
  expect(
    schemaSatisfied({ access: "receipt", anchors: ["D4.4"], date_quote: "10 月 22 日" }, ACCESS_SCHEMA),
  ).toBeNull();
  // A null date quote carries no length, so its minimum is not applied to it.
  expect(
    schemaSatisfied({ access: "learned", anchors: ["D3.1"], date_quote: null }, ACCESS_SCHEMA),
  ).toBeNull();
});

test("an access reply outside the closed shape is refused", () => {
  expect(
    schemaSatisfied({ access: "mentioned", anchors: [], date_quote: null }, ACCESS_SCHEMA),
  ).not.toBeNull();
  expect(schemaSatisfied({ access: "none", anchors: [] }, ACCESS_SCHEMA)).not.toBeNull();
  expect(
    schemaSatisfied(
      { access: "none", anchors: [], date_quote: null, receipt: "D1" },
      ACCESS_SCHEMA,
    ),
  ).not.toBeNull();
  expect(
    schemaSatisfied({ access: "receipt", anchors: [""], date_quote: null }, ACCESS_SCHEMA),
  ).not.toBeNull();
  expect(
    schemaSatisfied({ access: "receipt", anchors: ["x"], date_quote: "字".repeat(241) }, ACCESS_SCHEMA),
  ).not.toBeNull();
  expect(
    schemaSatisfied(
      { access: "receipt", anchors: ["x"], date_quote: "字".repeat(240) },
      ACCESS_SCHEMA,
    ),
  ).toBeNull();
});

test("a required nullable integer applies its minimum only to numbers", () => {
  const schema = {
    type: "object",
    properties: { index: { type: ["integer", "null"], minimum: 0 } },
    required: ["index"],
    additionalProperties: false,
  };
  expect(schemaSatisfied({ index: null }, schema)).toBeNull();
  expect(schemaSatisfied({ index: 0 }, schema)).toBeNull();
  expect(schemaSatisfied({ index: -1 }, schema)).not.toBeNull();
  expect(schemaSatisfied({ index: "0" }, schema)).not.toBeNull();
  expect(schemaSatisfied({ index: 0.5 }, schema)).not.toBeNull();
  expect(schemaSatisfied({}, schema)).not.toBeNull();
  expect(schemaSatisfied({ index: null, extra: true }, schema)).not.toBeNull();
});

test("an unreadable minimum is refused even for a null reply", () => {
  const schema = { type: ["integer", "null"], minimum: "0" };
  expect(schemaSatisfied(null, schema)).not.toBeNull();
  expect(schemaSatisfied(0, schema)).not.toBeNull();
});

test("a reviewer decision matches the closed nullable enum shape", () => {
  expect(
    schemaSatisfied(
      {
        decisions: [
          { index: 0, action: "accept", reason: "quote holds", kind: null, content: null },
          { index: 1, action: "reject", reason: "no receipt", kind: null, content: null },
          {
            index: 2,
            action: "revise",
            reason: "shorter",
            kind: "fact",
            content: { text: "rewritten" },
          },
          {
            index: 3,
            action: "revise",
            reason: "shorter",
            kind: null,
            content: { text: "rewritten" },
          },
        ],
      },
      REVIEWER_SCHEMA,
    ),
  ).toBeNull();
  // Omitted required members and wrong content shapes are refused.
  expect(
    schemaSatisfied(
      { decisions: [{ index: 0, action: "accept", reason: "quote holds" }] },
      REVIEWER_SCHEMA,
    ),
  ).not.toBeNull();
  expect(
    schemaSatisfied(
      { decisions: [{ index: 0, action: "revise", reason: "shorter", kind: null, content: null }] },
      REVIEWER_SCHEMA,
    ),
  ).toBeNull();
  expect(
    schemaSatisfied(
      { decisions: [{ index: 0, action: "accept", reason: "x", kind: null, content: "x" }] },
      REVIEWER_SCHEMA,
    ),
  ).not.toBeNull();
  // An action outside the vocabulary, a negative index and an extra member are all refused.
  expect(
    schemaSatisfied(
      { decisions: [{ index: 0, action: "ignore", reason: "x", kind: null, content: null }] },
      REVIEWER_SCHEMA,
    ),
  ).not.toBeNull();
  expect(
    schemaSatisfied(
      { decisions: [{ index: -1, action: "accept", reason: "x", kind: null, content: null }] },
      REVIEWER_SCHEMA,
    ),
  ).not.toBeNull();
  expect(
    schemaSatisfied(
      {
        decisions: [
          { index: 0, action: "accept", reason: "x", kind: null, content: null, quote: "D1" },
        ],
      },
      REVIEWER_SCHEMA,
    ),
  ).not.toBeNull();
  expect(schemaSatisfied({ decisions: "none" }, REVIEWER_SCHEMA)).not.toBeNull();
});

test("a nullable object member applies its required list only to an object", () => {
  const content = {
    type: ["object", "null"],
    properties: { text: { type: "string", minLength: 1 } },
    required: ["text"],
    additionalProperties: false,
  };
  expect(schemaSatisfied(null, content)).toBeNull();
  expect(schemaSatisfied({ text: "x" }, content)).toBeNull();
  expect(schemaSatisfied({}, content)).not.toBeNull();
  expect(schemaSatisfied({ text: "" }, content)).not.toBeNull();
  expect(schemaSatisfied("x", content)).not.toBeNull();
  // A non-nullable object schema still refuses null.
  expect(schemaSatisfied(null, { ...content, type: "object" })).not.toBeNull();
});

test("omitted additionalProperties allows extras while explicit constraints still apply", () => {
  const schema = { type: "object", properties: { a: { type: "string" } } };
  expect(schemaSatisfied({ a: "x", extra: { nested: true } }, schema)).toBeNull();
  expect(schemaSatisfied({ a: 1 }, schema)).not.toBeNull();
  expect(
    schemaSatisfied({ a: "x", extra: 1 }, { ...schema, additionalProperties: false }),
  ).not.toBeNull();
  expect(
    schemaSatisfied({ a: "x", extra: 1 }, { ...schema, additionalProperties: true }),
  ).toBeNull();
  expect(
    schemaSatisfied(
      { a: "x", extra: 1 },
      { ...schema, additionalProperties: { type: "string" } },
    ),
  ).not.toBeNull();
  expect(
    schemaSatisfied(
      { a: "x", extra: "ok" },
      { ...schema, additionalProperties: { type: "string" } },
    ),
  ).toBeNull();
});

test("additionalProperties is enforced when properties is omitted", () => {
  const closed = { type: "object", additionalProperties: false };
  expect(schemaSatisfied({}, closed)).toBeNull();
  expect(schemaSatisfied({ extra: 1 }, closed)).not.toBeNull();

  const shaped = { type: "object", additionalProperties: { type: "string" } };
  expect(schemaSatisfied({ extra: "ok" }, shaped)).toBeNull();
  expect(schemaSatisfied({ extra: 1 }, shaped)).not.toBeNull();

  const open = { type: "object" };
  expect(schemaSatisfied({ extra: { nested: true } }, open)).toBeNull();
  expect(schemaSatisfied({ extra: 1 }, { type: "object", additionalProperties: true })).toBeNull();
});

test("additionalProperties without properties keeps own-property checks", () => {
  const closed = { type: "object", additionalProperties: false };
  for (const key of ["__proto__", "constructor", "toString"]) {
    expect(schemaSatisfied({ [key]: "own" }, closed)).not.toBeNull();
  }
  expect(schemaSatisfied(Object.create({ extra: "inherited" }), closed)).toBeNull();
});

test("prototype-chain members neither declare properties nor satisfy required", () => {
  const schema = {
    type: "object",
    properties: { value: { type: "string" } },
    required: ["value"],
    additionalProperties: false,
  };
  for (const key of ["__proto__", "constructor", "toString"]) {
    expect(schemaSatisfied({}, { ...schema, required: [key] })).not.toBeNull();
    expect(schemaSatisfied({ [key]: "ok" }, schema)).not.toBeNull();
  }
  expect(schemaSatisfied(Object.create({ value: "inherited" }), schema)).not.toBeNull();
  expect(schemaSatisfied({ value: "own" }, schema)).toBeNull();
});

test("a schema member this host does not check is refused, never skipped", () => {
  expect(schemaSatisfied({ any: 1 }, { type: "object", patternProperties: {} })).not.toBeNull();
  expect(schemaSatisfied("x", { type: "string", format: "date" })).not.toBeNull();
  expect(schemaSatisfied({ a: 1 }, { type: "object", properties: { a: true } })).not.toBeNull();
  expect(schemaSatisfied(null, null)).not.toBeNull();
});

test("a schema may explicitly declare prototype-chain property names", () => {
  for (const key of ["__proto__", "constructor", "toString"]) {
    const schema = {
      type: "object",
      properties: { [key]: { type: "string" } },
      required: [key],
      additionalProperties: false,
    };
    expect(schemaSatisfied({ [key]: "own" }, schema)).toBeNull();
    expect(schemaSatisfied({}, schema)).not.toBeNull();
    expect(schemaSatisfied({ [key]: 1 }, schema)).not.toBeNull();
  }
});
