// Derives `viewer-baseline.json` from the accepted baseline fixture `fixtures/viewer-baseline`:
// the views, the pinned document texts with their spans and access decisions, the items, the
// judgments and the scripted cases, and nothing the consumer test does not read.
// Run from this directory: `node generate-viewer-baseline.mjs`.
import { createHash } from "node:crypto";
import { readFileSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const source = join(here, "..", "viewer-baseline");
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

const baseline = {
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

writeFileSync(join(here, "viewer-baseline.json"), `${JSON.stringify(baseline, null, 2)}\n`);
console.log(
  `viewer-baseline.json: ${baseline.views.length} views, ${documents.length} documents, ` +
    `${baseline.items.length} items, ${baseline.judgments.length} judgments, ` +
    `${baseline.cases.length} cases`,
);
