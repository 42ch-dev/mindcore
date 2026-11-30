#!/usr/bin/env node
// Validates one JSON Lines question file against one bucket manifest (contract:
// .agents/specs/testing/eval-contract.md §4, §5).
//
// Truth about what exists and what is derived is the manifest, read through manifest.mjs.
// No retrieval happens here and no bucket .md file is read: answer_sections' verbatim-heading
// rule (§4 G5) and the other generation constraints are human-audit duties, not checks below.

import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

import { ManifestError, readManifest, refKey, refLabel } from "./manifest.mjs";

const USAGE = `usage:
  node tooling/eval/validate-questions.mjs --questions <file.jsonl> --bucket <bucket-dir>

Exits 0 when every question passes, 1 with one stderr line per violation (every violation is
reported, the run does not stop at the first), and 2 for a usage error or an unreadable
questions file or manifest.`;

class Exit extends Error {
  constructor(code, message) {
    super(message);
    this.code = code;
  }
}

function parseArgs(argv) {
  const args = {};
  for (let i = 0; i < argv.length; i += 1) {
    const flag = argv[i];
    if (flag !== "--questions" && flag !== "--bucket") {
      throw new Exit(2, `unknown argument ${flag}\n${USAGE}`);
    }
    if (i + 1 >= argv.length) throw new Exit(2, `${flag} needs a value\n${USAGE}`);
    args[flag.slice(2)] = argv[i + 1];
    i += 1;
  }
  if (args.questions === undefined || args.bucket === undefined) {
    throw new Exit(2, `pass --questions <file.jsonl> and --bucket <bucket-dir>\n${USAGE}`);
  }
  return args;
}

const ID = /^q-\d{4}$/;

// A real ISO-8601 UTC instant: the digit shape alone is not enough, the calendar fields must
// resolve (2026-99-99T99:99:99Z matches the shape but is no instant). The round-trip prefix
// also rejects any date a parser would roll over.
const isIsoUtc = (value) => {
  if (!/^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(\.\d+)?Z$/.test(value)) return false;
  const instant = new Date(value);
  return !Number.isNaN(instant.getTime()) && instant.toISOString().slice(0, 19) === value.slice(0, 19);
};

// §4 G7 normalization: NFKC, lowercased, whitespace collapsed to one space, punctuation removed.
const normalizeQuestion = (text) =>
  text.normalize("NFKC").toLowerCase().replace(/\s+/g, " ").replace(/\p{P}/gu, "");

const show = (value) => JSON.stringify(value) ?? String(value);
const isObject = (value) => typeof value === "object" && value !== null && !Array.isArray(value);
const nonEmptyString = (value) => typeof value === "string" && value !== "";
const isRef = (ref) =>
  isObject(ref) && Object.keys(ref).length === 2 && nonEmptyString(ref.collection) && nonEmptyString(ref.entry_id);

/**
 * §4 schema for one parsed line. Returns the broken rules as messages plus the values the
 * cross-line and manifest checks may consume (null when their field broke the schema).
 */
function schemaViolations(q, manifest) {
  const violations = [];

  if (q.schema_version !== 1) {
    violations.push(`schema_version is ${show(q.schema_version)}, expected 1`);
  }
  if (typeof q.id !== "string" || !ID.test(q.id)) {
    violations.push(`id is ${show(q.id)}, expected a "q-NNNN" string`);
  }
  if (q.bucket !== manifest.bucket) {
    violations.push(`bucket is ${show(q.bucket)}, this manifest is ${manifest.bucket}`);
  }
  if (typeof q.question !== "string" || q.question.trim().length < 1 || q.question.trim().length > 500) {
    violations.push(`question is ${show(q.question)}, expected a string of 1 to 500 trimmed characters`);
  }

  let answers = null;
  if (!Array.isArray(q.answer_documents)) {
    violations.push("answer_documents is not an array of 1 to 3 document_ref items");
  } else {
    // An invalid length is one violation; it does not suppress the per-item and primary checks.
    answers = q.answer_documents;
    if (answers.length < 1 || answers.length > 3) {
      violations.push("answer_documents is not an array of 1 to 3 document_ref items");
    }
    answers.forEach((ref, i) => {
      if (!isRef(ref)) violations.push(`answer_documents[${i}] is not exactly {collection, entry_id}`);
    });
  }
  if (
    !Array.isArray(q.answer_sections) ||
    q.answer_sections.length < 1 ||
    q.answer_sections.length > 3 ||
    !q.answer_sections.every(nonEmptyString)
  ) {
    violations.push("answer_sections is not an array of 1 to 3 heading strings");
  }

  if (typeof q.accepted_task !== "boolean") violations.push(`accepted_task is ${show(q.accepted_task)}, expected a boolean`);
  if (q.origin !== "seed-derived" && q.origin !== "real-export") {
    violations.push(`origin is ${show(q.origin)}, expected seed-derived or real-export`);
  }
  if (!nonEmptyString(q.generated_by)) violations.push(`generated_by is ${show(q.generated_by)}, expected a non-empty string`);
  if (typeof q.audited !== "boolean") violations.push(`audited is ${show(q.audited)}, expected a boolean`);
  if (q.audited === true) {
    const audit = q.audit;
    if (
      !isObject(audit) ||
      Object.keys(audit).length !== 2 ||
      !nonEmptyString(audit.reviewer) ||
      typeof audit.reviewed_at !== "string" ||
      !isIsoUtc(audit.reviewed_at)
    ) {
      violations.push("audit is not {reviewer, reviewed_at: ISO-8601 UTC} while audited is true");
    }
  } else if (q.audit !== undefined) {
    violations.push(`audit is present while audited is ${show(q.audited)}, expected only with audited true`);
  }
  if (!nonEmptyString(q.provenance)) violations.push(`provenance is ${show(q.provenance)}, expected a non-empty string`);

  return { violations, answers };
}

/** All violations of one line (already-parsed object) in §5 code/message shape. */
function checkQuestion(q, manifest, lineNo, seen) {
  const violations = [];
  const report = (code, message) => violations.push({ code, message });

  const { violations: schema, answers } = schemaViolations(q, manifest);
  for (const message of schema) report("SCHEMA_INVALID", message);

  if (typeof q.id === "string") {
    const first = seen.ids.get(q.id);
    if (first !== undefined) report("DUPLICATE_ID", `${q.id} already used on line ${first}`);
    else seen.ids.set(q.id, lineNo);
  }

  if (answers !== null) {
    answers.forEach((ref, i) => {
      if (!isRef(ref)) return;
      const doc = manifest.index.get(refKey(ref));
      if (doc === undefined) report("ANSWER_NOT_IN_BUCKET", `${refLabel(ref)} is not in the manifest`);
      else if (doc.kind === "derived") report("ANSWER_IS_DERIVED", `${refLabel(ref)} is a derived document`);
    });
    // G7: a document is the primary answer of at most one question in the file.
    if (isRef(answers[0])) {
      const key = refKey(answers[0]);
      const first = seen.primaries.get(key);
      if (first !== undefined) {
        report("DUPLICATE_QUESTION", `${refLabel(answers[0])} is already the primary answer on line ${first}`);
      } else {
        seen.primaries.set(key, lineNo);
      }
    }
  }

  if (typeof q.question === "string") {
    const key = normalizeQuestion(q.question);
    const first = seen.texts.get(key);
    if (first !== undefined) report("DUPLICATE_QUESTION", `normalized question text repeats line ${first}`);
    else seen.texts.set(key, lineNo);
  }

  return violations;
}

/** Violations of one raw line; a non-object line yields one SCHEMA_INVALID and skips the rest. */
function checkLine(line, manifest, lineNo, seen) {
  // §4 requires LF line ends. JSON.parse tolerates a trailing CR, so it is refused here rather
  // than silently accepted as whitespace.
  if (line.endsWith("\r")) return [{ code: "SCHEMA_INVALID", message: "line ends with CR; the file must use LF line ends" }];
  if (line.trim() === "") return [{ code: "SCHEMA_INVALID", message: "line is blank" }];
  let q;
  try {
    q = JSON.parse(line);
  } catch (error) {
    return [{ code: "SCHEMA_INVALID", message: `line is not valid JSON (${error.message})` }];
  }
  if (!isObject(q)) return [{ code: "SCHEMA_INVALID", message: "line is not a JSON object" }];
  return checkQuestion(q, manifest, lineNo, seen);
}

// `main` is importable so tests can drive the CLI without spawning; see build-corpus.mjs.
export function main(argv) {
  const args = parseArgs(argv);
  const questionsFile = resolve(args.questions);
  const bucketDir = resolve(args.bucket);

  let manifest;
  try {
    manifest = readManifest(bucketDir);
  } catch (error) {
    if (error instanceof ManifestError) throw new Exit(2, error.message);
    throw error;
  }
  let text;
  try {
    // §4: the file is UTF-8. A non-fatal decode would replace a malformed byte with U+FFFD and
    // let it through as a question string, so the decode itself has to fail. `ignoreBOM` stays off
    // so a leading UTF-8 BOM is stripped rather than left in the first line and blamed on JSON.
    text = new TextDecoder("utf-8", { fatal: true }).decode(readFileSync(questionsFile));
  } catch (error) {
    if (error instanceof TypeError) throw new Exit(2, `${questionsFile}: is not valid UTF-8`);
    throw new Exit(2, `${questionsFile}: ${error.code === "ENOENT" ? "not found" : error.message}`);
  }

  // §4 framing: one JSON object per line, no blank line, exactly one trailing newline; an empty
  // file is not a question set.
  const lines = text.split("\n");
  const terminated = lines.at(-1) === "";
  if (terminated) lines.pop();

  const seen = { ids: new Map(), texts: new Map(), primaries: new Map() };
  let bad = false;
  const report = (lineNo, code, message) => {
    bad = true;
    console.error(`${args.questions}:${lineNo}: ${code}: ${message}`);
  };
  if (lines.length === 0) report(0, "SCHEMA_INVALID", "the file is empty");
  else {
    if (!terminated) report(lines.length, "SCHEMA_INVALID", "the file does not end with one newline");
    lines.forEach((line, i) => {
      for (const { code, message } of checkLine(line, manifest, i + 1, seen)) report(i + 1, code, message);
    });
  }
  if (bad) return 1;
  console.log(`ok: ${lines.length} questions against ${manifest.bucket}`);
  return 0;
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  try {
    process.exitCode = main(process.argv.slice(2));
  } catch (error) {
    console.error(`error: ${error.message}`);
    process.exitCode = error instanceof Exit ? error.code : 2;
  }
}
