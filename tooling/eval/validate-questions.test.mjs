// Behaviour tests for the question validator (spec §4, §5). Each case drives the real CLI
// against a throwaway bucket manifest, so nothing here needs a built corpus.
import assert from 'node:assert/strict';
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { spawnSync } from 'node:child_process';
import test from 'node:test';
import { fileURLToPath } from 'node:url';

import { serializeManifest } from './manifest.mjs';

const VALIDATOR = join(dirname(fileURLToPath(import.meta.url)), 'validate-questions.mjs');

const DIGEST = 'a'.repeat(64);
const COMMIT = 'b'.repeat(40);

const realDoc = (collection, entryId, repo = 'mindcore') => ({
  document_ref: { collection, entry_id: entryId },
  kind: 'real',
  repo,
  path: collection === 'docs' ? `docs/${entryId}.md` : `.agents/${collection}/${entryId}.md`,
  digest: DIGEST,
  derived_from: [],
});

const derivedDoc = (entryId, from) => ({
  document_ref: { collection: 'derived', entry_id: entryId },
  kind: 'derived',
  repo: null,
  path: `derived/${entryId}.md`,
  digest: DIGEST,
  derived_from: from,
});

/** A bucket with three real documents and one derived, so every answer rule has a target. */
const sandbox = (t) => {
  const root = mkdtempSync(join(tmpdir(), 'validator-test-'));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  const documents = [
    realDoc('specs', 'doc-000'),
    realDoc('specs', 'doc-001'),
    realDoc('knowledge', 'doc-002'),
    derivedDoc('d-0001', [
      { collection: 'specs', entry_id: 'doc-000' },
      { collection: 'knowledge', entry_id: 'doc-002' },
    ]),
  ];
  const bucket = join(root, 'bucket-100');
  mkdirSync(bucket, { recursive: true });
  writeFileSync(
    join(bucket, 'manifest.json'),
    serializeManifest({
      bucket: 'bucket-100',
      sources: [{ repo: 'mindcore', remote: 'https://github.com/42ch-dev/mindcore.git', commit: COMMIT }],
      counts: { real: 3, derived: 1, total: 4 },
      documents,
    }),
  );
  return { root, bucket };
};

const question = (overrides = {}) => ({
  schema_version: 1,
  id: 'q-0001',
  bucket: 'bucket-100',
  question: 'How does the write gate refuse a dependency that moved after staging?',
  answer_documents: [{ collection: 'specs', entry_id: 'doc-000' }],
  answer_sections: ['DEPENDENCY_MOVED'],
  accepted_task: true,
  origin: 'seed-derived',
  generated_by: 'validator-test',
  audited: false,
  provenance: 'seed=specs/doc-000; batch=validator-test',
  ...overrides,
});

const jsonl = (...questions) => `${questions.map((q) => JSON.stringify(q)).join('\n')}\n`;

const run = (args) => {
  const result = spawnSync(process.execPath, [VALIDATOR, ...args], { encoding: 'utf8' });
  return { code: result.status, out: result.stdout, err: result.stderr };
};

const validate = (t, ...questions) => {
  const { root, bucket } = sandbox(t);
  const file = join(root, 'questions.jsonl');
  writeFileSync(file, jsonl(...questions));
  return run(['--questions', file, '--bucket', bucket]);
};

test('a valid file exits 0', (t) => {
  const checked = validate(
    t,
    question(),
    question({ id: 'q-0002', answer_documents: [{ collection: 'specs', entry_id: 'doc-001' }], question: 'What does the second document say?' }),
  );
  assert.equal(checked.code, 0, checked.err);
  assert.match(checked.out, /ok: 2 questions against bucket-100/);
});

test('a bucket mismatch is SCHEMA_INVALID and exits 1', (t) => {
  const checked = validate(t, question({ bucket: 'bucket-1k' }));
  assert.equal(checked.code, 1, checked.out);
  assert.match(checked.err, /questions\.jsonl:1: SCHEMA_INVALID: bucket is "bucket-1k", this manifest is bucket-100/);
});

test('a repeated id is DUPLICATE_ID and exits 1', (t) => {
  const checked = validate(
    t,
    question({ id: 'q-0007', answer_documents: [{ collection: 'specs', entry_id: 'doc-001' }], question: 'First question?' }),
    question({ id: 'q-0007', answer_documents: [{ collection: 'knowledge', entry_id: 'doc-002' }], question: 'Second question?' }),
  );
  assert.equal(checked.code, 1, checked.out);
  assert.match(checked.err, /questions\.jsonl:2: DUPLICATE_ID: q-0007 already used on line 1/);
  assert.equal(checked.err.split('\n').filter((l) => l.includes('DUPLICATE_ID')).length, 1);
});

test('an answer outside the bucket is ANSWER_NOT_IN_BUCKET and exits 1', (t) => {
  const checked = validate(t, question({ answer_documents: [{ collection: 'specs', entry_id: 'doc-999' }] }));
  assert.equal(checked.code, 1, checked.out);
  assert.match(checked.err, /questions\.jsonl:1: ANSWER_NOT_IN_BUCKET: specs\/doc-999 is not in the manifest/);
});

test('an answer on a derived document is ANSWER_IS_DERIVED and exits 1', (t) => {
  const checked = validate(t, question({ answer_documents: [{ collection: 'derived', entry_id: 'd-0001' }] }));
  assert.equal(checked.code, 1, checked.out);
  assert.match(checked.err, /questions\.jsonl:1: ANSWER_IS_DERIVED: derived\/d-0001 is a derived document/);
  assert.equal(checked.err.includes('ANSWER_NOT_IN_BUCKET'), false);
});

test('repeated normalized question text is DUPLICATE_QUESTION and exits 1', (t) => {
  // Same text up to case, punctuation and whitespace: G7 normalization catches it.
  const checked = validate(
    t,
    question({ question: 'How does the write gate refuse a dependency?' }),
    question({ id: 'q-0002', answer_documents: [{ collection: 'specs', entry_id: 'doc-001' }], question: 'how does The write gate refuse a dependency?!' }),
  );
  assert.equal(checked.code, 1, checked.out);
  assert.match(checked.err, /questions\.jsonl:2: DUPLICATE_QUESTION: normalized question text repeats line 1/);
});

test('a repeated primary answer is DUPLICATE_QUESTION and exits 1', (t) => {
  const checked = validate(
    t,
    question(),
    question({ id: 'q-0002', question: 'A different question about the same document?' }),
  );
  assert.equal(checked.code, 1, checked.out);
  assert.match(checked.err, /questions\.jsonl:2: DUPLICATE_QUESTION: specs\/doc-000 is already the primary answer on line 1/);
});

test('every violation in the file is reported, not only the first', (t) => {
  const checked = validate(
    t,
    question({ schema_version: 2 }),
    question({ id: 'q-0002', answer_documents: [{ collection: 'specs', entry_id: 'nowhere' }], question: 'Where is doc-999?' }),
    question({ id: 'q-0003', answer_documents: [{ collection: 'knowledge', entry_id: 'doc-002' }], question: 'Third?' }),
    question({ id: 'q-0003', answer_documents: [{ collection: 'knowledge', entry_id: 'doc-002' }], question: 'Fourth?' }),
  );
  assert.equal(checked.code, 1, checked.out);
  assert.match(checked.err, /:1: SCHEMA_INVALID: schema_version is 2, expected 1/);
  assert.match(checked.err, /:2: ANSWER_NOT_IN_BUCKET: specs\/nowhere is not in the manifest/);
  assert.match(checked.err, /:4: DUPLICATE_ID: q-0003 already used on line 3/);
  assert.match(checked.err, /:4: DUPLICATE_QUESTION: knowledge\/doc-002 is already the primary answer on line 3/);
});

test('an invalid answer_documents length still checks every item and the primary answer', (t) => {
  const checked = validate(
    t,
    question({ question: 'First question?' }),
    question({
      id: 'q-0002',
      question: 'Second question?',
      answer_documents: [
        { collection: 'specs', entry_id: 'doc-000' }, // repeats line 1's primary answer
        { collection: 'derived', entry_id: 'd-0001' }, // a derived document
        { collection: 'specs', entry_id: 'doc-999' }, // absent from the bucket
        { collection: 'specs' }, // not exactly {collection, entry_id}
      ],
    }),
  );
  assert.equal(checked.code, 1, checked.out);
  assert.match(checked.err, /:2: SCHEMA_INVALID: answer_documents is not an array of 1 to 3 document_ref items/);
  assert.match(checked.err, /:2: SCHEMA_INVALID: answer_documents\[3\] is not exactly \{collection, entry_id\}/);
  assert.match(checked.err, /:2: DUPLICATE_QUESTION: specs\/doc-000 is already the primary answer on line 1/);
  assert.match(checked.err, /:2: ANSWER_IS_DERIVED: derived\/d-0001 is a derived document/);
  assert.match(checked.err, /:2: ANSWER_NOT_IN_BUCKET: specs\/doc-999 is not in the manifest/);
});

test('audit.reviewed_at must be a real ISO-8601 UTC instant, not just the digit shape', (t) => {
  const badShape = validate(t, question({ audited: true, audit: { reviewer: 'alice', reviewed_at: '2026-99-99T99:99:99Z' } }));
  assert.equal(badShape.code, 1, badShape.out);
  assert.match(badShape.err, /:1: SCHEMA_INVALID: audit is not \{reviewer, reviewed_at: ISO-8601 UTC\} while audited is true/);

  const badCalendar = validate(t, question({ id: 'q-0002', audited: true, audit: { reviewer: 'alice', reviewed_at: '2026-02-30T00:00:00Z' } }));
  assert.equal(badCalendar.code, 1, badCalendar.out);

  const realInstant = validate(t, question({ audited: true, audit: { reviewer: 'alice', reviewed_at: '2026-06-15T12:34:56.500Z' } }));
  assert.equal(realInstant.code, 0, realInstant.err);
});

test('JSONL framing violations are rejected', (t) => {
  const { root, bucket } = sandbox(t);
  const file = join(root, 'questions.jsonl');
  const write = (text) => {
    writeFileSync(file, text);
    return run(['--questions', file, '--bucket', bucket]);
  };

  const noFinalLf = write(JSON.stringify(question()));
  assert.equal(noFinalLf.code, 1, noFinalLf.out);
  assert.match(noFinalLf.err, /:1: SCHEMA_INVALID: the file does not end with one newline/);

  const empty = write('');
  assert.equal(empty.code, 1, empty.out);
  assert.match(empty.err, /:0: SCHEMA_INVALID: the file is empty/);

  const blankLine = write(`${jsonl(question())}\n${jsonl(question({ id: 'q-0002', answer_documents: [{ collection: 'specs', entry_id: 'doc-001' }], question: 'Another question?' }))}`);
  assert.equal(blankLine.code, 1, blankLine.out);
  assert.match(blankLine.err, /:2: SCHEMA_INVALID: line is blank/);
});

// QC3-05/N4: §4 requires UTF-8 with LF line ends. JSON.parse tolerates a trailing CR, and a
// non-fatal decode would absorb a malformed byte as U+FFFD, so both must be refused explicitly.
test('CRLF line ends are rejected', (t) => {
  const { root, bucket } = sandbox(t);
  const file = join(root, 'questions.jsonl');
  writeFileSync(file, jsonl(question()).replaceAll('\n', '\r\n'));

  const checked = run(['--questions', file, '--bucket', bucket]);
  assert.equal(checked.code, 1, checked.out);
  assert.match(checked.err, /questions\.jsonl:1: SCHEMA_INVALID: line ends with CR; the file must use LF line ends/);
});

// PR-88 thread: a UTF-8 BOM is legal in the byte stream but is not part of the first JSON object.
// With `ignoreBOM: true` the decoder kept U+FEFF, JSON.parse refused the line and the failure was
// reported as SCHEMA_INVALID against perfectly good questions.
test('a BOM-prefixed UTF-8 question file validates', (t) => {
  const { root, bucket } = sandbox(t);
  const file = join(root, 'questions.jsonl');
  writeFileSync(file, Buffer.concat([Buffer.from([0xef, 0xbb, 0xbf]), Buffer.from(jsonl(question()), 'utf8')]));

  const checked = run(['--questions', file, '--bucket', bucket]);
  assert.equal(checked.code, 0, checked.out + checked.err);
  assert.match(checked.out, /ok: 1 questions against bucket-100/);
});

test('a question file that is not valid UTF-8 exits 2', (t) => {
  const { root, bucket } = sandbox(t);
  const file = join(root, 'questions.jsonl');
  // 0x80 is a lone continuation byte: no UTF-8 sequence can contain it, so a lenient decode
  // would have replaced it with U+FFFD and let the line through.
  const bytes = Buffer.from(jsonl(question()), 'utf8');
  const at = bytes.indexOf('How does');
  bytes[at] = 0x80;
  writeFileSync(file, bytes);

  const checked = run(['--questions', file, '--bucket', bucket]);
  assert.equal(checked.code, 2, checked.out);
  assert.match(checked.err, /questions\.jsonl: is not valid UTF-8/);
});

test('usage and IO errors exit 2', (t) => {
  const { root, bucket } = sandbox(t);
  assert.equal(run([]).code, 2);
  assert.match(run([]).err, /pass --questions <file\.jsonl> and --bucket <bucket-dir>/);
  assert.equal(run(['--nope']).code, 2);
  assert.match(run(['--nope']).err, /unknown argument --nope/);
  assert.equal(run(['--questions', join(root, 'missing.jsonl'), '--bucket', bucket]).code, 2);
  assert.match(run(['--questions', join(root, 'missing.jsonl'), '--bucket', bucket]).err, /not found/);
  assert.equal(run(['--questions', join(root, 'q.jsonl'), '--bucket', root]).code, 2);
  assert.match(run(['--questions', join(root, 'q.jsonl'), '--bucket', root]).err, /manifest\.json: not found/);
});
