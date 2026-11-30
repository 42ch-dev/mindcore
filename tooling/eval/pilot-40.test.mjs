// The pilot question set is the only tracked data fixture of the eval corpus, so CI must read it:
// this test builds a bucket-1k manifest from the fixture's own answer refs and runs the real
// validator over the real file. It covers §4 framing, the §4 schema, the bucket binding and both
// G7 rules. It cannot prove ANSWER_NOT_IN_BUCKET against the pinned bucket; that stays a
// whole-bucket check (spec §2).
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';

import { refKey, serializeManifest } from './manifest.mjs';

const HERE = dirname(fileURLToPath(import.meta.url));
const VALIDATOR = join(HERE, 'validate-questions.mjs');
const PILOT = join(HERE, 'fixtures', 'pilot-40.jsonl');

const DIGEST = 'a'.repeat(64);
const COMMIT = 'b'.repeat(40);
const REPOS = ['mindcore', 'nexus', 'spoke'];

const readPilot = () =>
  readFileSync(PILOT, 'utf8')
    .split('\n')
    .filter((line) => line !== '')
    .map((line) => JSON.parse(line));

// One real document per answered ref, which is exactly what the pilot's answers need. §4 allows up
// to three answers per question and G7 constrains only the primary one, so an alternate answer may
// repeat a document the file already answered; the manifest counts a ref once, so refs are
// de-duplicated before one entry each is emitted.
const manifestOf = (questions) => {
  const refs = new Map(questions.flatMap((q) => q.answer_documents).map((ref) => [refKey(ref), ref]));
  const documents = [...refs.values()].map((ref) => ({
    document_ref: { collection: ref.collection, entry_id: ref.entry_id },
    kind: 'real',
    repo: 'mindcore',
    path: `.agents/${ref.collection}/${ref.entry_id}.md`,
    digest: DIGEST,
    derived_from: [],
  }));
  return {
    bucket: 'bucket-1k',
    sources: REPOS.map((repo) => ({ repo, remote: `https://example.invalid/${repo}.git`, commit: COMMIT })),
    counts: { real: documents.length, derived: 0, total: documents.length },
    documents,
  };
};

/** Write a bucket whose manifest is built from `questions`, and validate `questionFile`. */
const validate = (root, questions, questionFile) => {
  const bucket = join(root, 'bucket-1k');
  mkdirSync(bucket, { recursive: true });
  writeFileSync(join(bucket, 'manifest.json'), serializeManifest(manifestOf(questions)));
  return spawnSync(process.execPath, [VALIDATOR, '--questions', questionFile, '--bucket', bucket], {
    encoding: 'utf8',
  });
};

const sandbox = (t) => {
  const root = mkdtempSync(join(tmpdir(), 'pilot-40-test-'));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  return root;
};

test('the pilot set validates against a manifest built from its own refs', (t) => {
  const root = sandbox(t);
  const questions = readPilot();

  const result = validate(root, questions, PILOT);
  assert.equal(result.status, 0, result.stdout + result.stderr);
  assert.match(result.stdout, new RegExp(`ok: ${questions.length} questions against bucket-1k`));
});

// F-010: an alternate answer naming an already-answered document is legal, so the synthetic
// manifest has to count that ref once instead of emitting a duplicate entry the parser refuses.
test('a repeated alternate answer ref keeps the pilot manifest valid', (t) => {
  const root = sandbox(t);
  const questions = readPilot();
  const [first] = questions;
  first.answer_documents = [first.answer_documents[0], first.answer_documents[0]];
  // §4 caps answer_documents at three, and answer_sections stays as the fixture wrote it.
  const questionFile = join(root, 'pilot-with-duplicate.jsonl');
  writeFileSync(questionFile, `${questions.map((q) => JSON.stringify(q)).join('\n')}\n`);

  const result = validate(root, questions, questionFile);
  assert.equal(result.status, 0, result.stdout + result.stderr);
  assert.match(result.stdout, new RegExp(`ok: ${questions.length} questions against bucket-1k`));
});
