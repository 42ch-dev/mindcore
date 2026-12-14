// Derives `viewer-baseline.json` from the accepted baseline fixture `fixtures/viewer-baseline`:
// the views, the pinned document texts with their spans and access decisions, the items, the
// judgments, and the annotation's scripted cases verbatim. Every document is checked against the
// byte count and digest the annotation pins, so an edited or re-pinned source cannot reach the
// consumer oracle silently.
// Run from this directory: `node generate-viewer-baseline.mjs`. `tooling/ci/viewer-oracle.test.mjs`
// imports `deriveViewerBaseline` and proves the committed artifact still equals a fresh
// derivation, so the oracle cannot go stale behind canonical edits.
import { createHash } from "node:crypto";
import { readFileSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));

/** The case kinds and outcomes the consumer's `BaselineCase` type knows; anything else is drift. */
const CASE_KINDS = new Set(["claim", "judgment", "documents", "access"]);
const CASE_OUTCOMES = new Set(["accept", "refuse", "unchanged"]);

/** The artifact `source` derives, before it is serialized. */
export function deriveViewerBaseline(source) {
  const annotation = JSON.parse(readFileSync(join(source, "annotation.json"), "utf8"));

  const documents = annotation.documents.map((document) => {
    const bytes = readFileSync(join(source, document.file));
    if (bytes.length !== document.bytes) {
      throw new Error(`${document.file} holds ${bytes.length} bytes, the annotation pins ${document.bytes}`);
    }
    const digest = createHash("sha256").update(bytes).digest("hex");
    if (digest !== document.sha256) {
      throw new Error(`${document.file} has SHA-256 ${digest}, the annotation pins ${document.sha256}`);
    }
    return {
      id: document.id,
      batch: document.batch,
      path: document.path,
      bytes: document.bytes,
      text: bytes.toString("utf8"),
      spans: document.spans,
      access: document.access,
    };
  });

  // The consumer's `BaselineCase` describes this shape; an unread kind or outcome would reach it
  // through an unchecked cast and assert nothing.
  for (const scripted of annotation.cases) {
    if (!CASE_KINDS.has(scripted.kind)) {
      throw new Error(`case ${scripted.id} holds the unknown kind ${scripted.kind}`);
    }
    if (!CASE_OUTCOMES.has(scripted.expect)) {
      throw new Error(`case ${scripted.id} holds the unknown outcome ${scripted.expect}`);
    }
  }

  return {
    views: annotation.views.map(({ id, name, tags, description, aliases }) => ({
      id,
      name,
      tags,
      description,
      aliases,
    })),
    documents,
    items: annotation.items,
    judgments: annotation.judgments,
    cases: annotation.cases,
  };
}

/** The exact bytes `generate-viewer-baseline.mjs` writes. */
export function serializeViewerBaseline(baseline) {
  return `${JSON.stringify(baseline, null, 2)}\n`;
}

/** The fixture directory this module derives from, for callers that do not name one. */
export function defaultViewerBaselineSource() {
  return join(here, "..", "viewer-baseline");
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const baseline = deriveViewerBaseline(defaultViewerBaselineSource());
  writeFileSync(join(here, "viewer-baseline.json"), serializeViewerBaseline(baseline));
  console.log(
    `viewer-baseline.json: ${baseline.views.length} views, ${baseline.documents.length} documents, ` +
      `${baseline.items.length} items, ${baseline.judgments.length} judgments, ` +
      `${baseline.cases.length} cases`,
  );
}
