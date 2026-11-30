// Contract tests for the manifest module and the two pure rules the builder owns
// (spec §2 manifest shape, §3 derivation). Fixtures are inline so the tests need no source
// checkout and no network.
import assert from 'node:assert/strict';
import { mkdtempSync, rmSync, symlinkSync, unlinkSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';

import { derivationPool, deriveDocument, splitBlocks } from './build-corpus.mjs';
import {
  ManifestError,
  parseManifest,
  readManifest,
  refKey,
  refLabel,
  serializeManifest,
} from './manifest.mjs';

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

const manifestOf = (documents, overrides = {}) => {
  const real = documents.filter((doc) => doc.kind === 'real').length;
  return {
    bucket: 'bucket-100',
    sources: [{ repo: 'mindcore', remote: 'https://github.com/42ch-dev/mindcore.git', commit: COMMIT }],
    counts: { real, derived: documents.length - real, total: documents.length },
    documents,
    ...overrides,
  };
};

// The contract exposes identity and lookup by the two fields, never a key spelling: this test
// asserts how two refs compare, so an equivalent internal encoding keeps passing.
test('a document_ref is identified by exactly its two fields', () => {
  const ref = { collection: 'specs', entry_id: 'architecture/facade' };
  assert.equal(refKey(ref), refKey({ collection: 'specs', entry_id: 'architecture/facade' }));
  assert.notEqual(refKey(ref), refKey({ collection: 'docs', entry_id: 'architecture/facade' }));
  // Both fields must matter: shifting text across the separator is a different document.
  assert.notEqual(
    refKey({ collection: 'specs', entry_id: 'a/b' }),
    refKey({ collection: 'specs/a', entry_id: 'b' }),
  );
  assert.equal(refLabel(ref), 'specs/architecture/facade');
});

test('serialize fixes key order, sorts documents and sources, and ends with one LF', () => {
  const text = serializeManifest(
    manifestOf(
      [
        derivedDoc('d-0001', [
          { collection: 'knowledge', entry_id: 'b' },
          { collection: 'specs', entry_id: 'a' },
        ]),
        realDoc('specs', 'a'),
        realDoc('knowledge', 'b'),
      ],
      {
        sources: [
          { repo: 'spoke', remote: 'https://example.invalid/spoke.git', commit: COMMIT },
          { repo: 'mindcore', remote: 'https://example.invalid/mindcore.git', commit: COMMIT },
        ],
      },
    ),
  );

  assert.ok(text.endsWith('}\n') && !text.endsWith('\n\n'));
  assert.deepEqual(Object.keys(JSON.parse(text)), [
    'schema_version',
    'bucket',
    'digest_algorithm',
    'sources',
    'counts',
    'documents',
  ]);
  assert.deepEqual(
    JSON.parse(text).documents.map((doc) => `${doc.document_ref.collection}/${doc.document_ref.entry_id}`),
    ['derived/d-0001', 'knowledge/b', 'specs/a'],
  );
  assert.deepEqual(
    JSON.parse(text).sources.map((source) => source.repo),
    ['mindcore', 'spoke'],
  );
});

test('a well-formed manifest round-trips through serialize and parse', () => {
  const documents = [realDoc('specs', 'a'), realDoc('knowledge', 'b'), derivedDoc('d-0001', [
    { collection: 'knowledge', entry_id: 'b' },
    { collection: 'specs', entry_id: 'a' },
  ])];
  const parsed = parseManifest(serializeManifest(manifestOf(documents)));

  assert.equal(parsed.bucket, 'bucket-100');
  assert.deepEqual(parsed.counts, { real: 2, derived: 1, total: 3 });
  assert.equal(parsed.documents.length, 3);
  assert.equal(parsed.index.get(refKey({ collection: 'derived', entry_id: 'd-0001' })).kind, 'derived');
});

test('parse rejects a manifest that breaks the §2 shape', () => {
  const cases = [
    ['not JSON', '{'],
    ['wrong schema_version', manifestOf([realDoc('specs', 'a')], { schema_version: 2 })],
    ['unknown bucket', manifestOf([realDoc('specs', 'a')], { bucket: 'bucket-10k' })],
    ['counts disagree with documents', manifestOf([realDoc('specs', 'a')], { counts: { real: 2, derived: 0, total: 2 } })],
    ['a commit that is not 40 hex', manifestOf([realDoc('specs', 'a')], { sources: [{ repo: 'mindcore', remote: 'r', commit: 'abc' }] })],
    ['a duplicate document_ref', manifestOf([realDoc('specs', 'a'), realDoc('specs', 'a')])],
    ['a real document with derived_from', manifestOf([{ ...realDoc('specs', 'a'), derived_from: [{ collection: 'specs', entry_id: 'b' }] }])],
    // D21: `derived` is a reserved collection, so a row marked real cannot live in it. Without
    // this the validator would accept a derived document as a real answer.
    ['a real document in the derived collection', manifestOf([realDoc('specs', 'a'), realDoc('derived', 'd-0001')])],
    ['a derived document with one source', manifestOf([realDoc('specs', 'a'), realDoc('specs', 'b'), derivedDoc('d-0001', [{ collection: 'specs', entry_id: 'a' }])])],
    ['a derived document sourced from a non-real ref', manifestOf([realDoc('specs', 'a'), derivedDoc('d-0001', [{ collection: 'specs', entry_id: 'a' }, { collection: 'specs', entry_id: 'missing' }])])],
    ['a derived path that is not derived/<id>.md', manifestOf([realDoc('specs', 'a'), realDoc('specs', 'b'), { ...derivedDoc('d-0001', [{ collection: 'specs', entry_id: 'a' }, { collection: 'specs', entry_id: 'b' }]), path: 'x.md' }])],
    ['an entry_id that is not d-NNNN', manifestOf([realDoc('specs', 'a'), realDoc('specs', 'b'), derivedDoc('1', [{ collection: 'specs', entry_id: 'a' }, { collection: 'specs', entry_id: 'b' }])])],
  ];
  for (const [name, input] of cases) {
    const text = typeof input === 'string' ? input : JSON.stringify(input);
    assert.throws(() => parseManifest(text, 'fixture'), ManifestError, name);
  }
});

test('readManifest names a missing manifest instead of throwing a raw fs error', () => {
  const dir = mkdtempSync(join(tmpdir(), 'eval-manifest-'));
  try {
    assert.throws(() => readManifest(dir), /not found/);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

// PR-88 thread: where `O_NOFOLLOW` is absent (Windows), `O_RDONLY | undefined` is plain
// `O_RDONLY`, so the open follows the link and fstat only ever sees the target. The refusal must
// therefore also run through lstat, which is why passing 0 as the flag still refuses. The
// constants object is frozen, so the unavailable case is the explicit 0 a host without it passes.
test('readManifest refuses a linked manifest even when O_NOFOLLOW is 0', () => {
  const dir = mkdtempSync(join(tmpdir(), 'eval-manifest-'));
  try {
    const target = join(dir, 'away.json');
    const text = serializeManifest(manifestOf([realDoc('specs', 'a')]));
    writeFileSync(target, text);
    symlinkSync(target, join(dir, 'manifest.json'));

    assert.throws(
      () => readManifest(dir, 0),
      (error) =>
        error instanceof ManifestError && /is a symbolic link, not a bucket file/.test(error.message),
    );
    // The same refusal with the host's own flag: the guard is the lstat, not the constant.
    assert.throws(() => readManifest(dir), /is a symbolic link, not a bucket file/);
    // A regular manifest in the same shape still reads.
    unlinkSync(join(dir, 'manifest.json'));
    writeFileSync(join(dir, 'manifest.json'), text);
    assert.equal(readManifest(dir, 0).documents.length, 1);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test('splitBlocks separates on blank lines and keeps heading blocks intact', () => {
  assert.deepEqual(splitBlocks('one\n\n# two\nbody\n\n\nthree\n'), ['one', '# two\nbody', 'three']);
  assert.deepEqual(splitBlocks('only\n'), ['only']);
});

// QC2 F-009: the eligible pool is a property of the bucket, so a build computes it once and every
// derived document selects from it. `deriveDocument` therefore takes the pool, never the raw real
// list, and cannot re-split the corpus per document.
test('derivationPool keeps block-carrying documents and is computed once per build', () => {
  const real = [
    { collection: 'specs', entry_id: 'empty', text: '' },
    { collection: 'specs', entry_id: 'blank', text: ' \n\t\n' },
    { collection: 'specs', entry_id: 'a', text: 'a one\n\na two' },
  ];
  const pool = derivationPool(real);
  assert.deepEqual(
    pool.map((doc) => doc.entry_id),
    ['a'],
  );
  // A document with text but no blank line still carries one block and stays eligible.
  assert.equal(derivationPool([{ collection: 'specs', entry_id: 'single', text: 'only' }]).length, 1);
  // The pool is what `deriveDocument` consumes; a one-candidate pool is the m < 2 refusal.
  assert.throws(() => deriveDocument('bucket-100', 1, pool), /needs at least two real documents/);
});

// §3 step 2 / N5, focused: `R` excludes zero-block documents, so a selection that would land on
// one under the unfiltered pool must land on a real contributor instead. With five documents the
// old arithmetic picks `empty` at n=2 and n=4, which is why those two numbers are pinned here.
test('deriveDocument never selects a zero-block document as R[i] or R[j]', () => {
  const real = [
    { collection: 'specs', entry_id: 'empty', text: '' },
    { collection: 'specs', entry_id: 'blank', text: ' \n\t\n' },
    { collection: 'specs', entry_id: 'a', text: 'a one\n\na two' },
    { collection: 'specs', entry_id: 'b', text: 'b one\n\nb two' },
    { collection: 'specs', entry_id: 'c', text: 'c one\n\nc two' },
  ];
  for (let n = 1; n <= 8; n += 1) {
    const derived = deriveDocument('bucket-100', n, derivationPool(real));
    const from = derived.derived_from.map((ref) => ref.entry_id);
    assert.equal(from.length, 2, `d-${n} did not name two sources`);
    for (const id of ['empty', 'blank']) {
      assert.ok(!from.includes(id), `d-${n} used the zero-block document ${id}`);
    }
    // Both contributions are present: the template never ends in two newlines.
    const text = derived.bytes.toString('utf8');
    assert.ok(text.endsWith('\n') && !text.endsWith('\n\n'), `d-${n} has an empty contribution`);
  }
});

// §3 promises: a derived document never equals a real one, is never a whole real document, and
// is the same bytes for the same bucket, number and real set.
test('deriveDocument is deterministic and takes at most half of each source', () => {
  const real = ['a', 'b', 'c'].map((id) => ({
    collection: 'specs',
    entry_id: id,
    text: ['first', 'second', 'third', 'fourth'].map((line) => `${id} ${line}`).join('\n\n'),
  }));
  const once = deriveDocument('bucket-100', 1, derivationPool(real));
  const twice = deriveDocument('bucket-100', 1, derivationPool(real));

  assert.deepEqual(once.document_ref, { collection: 'derived', entry_id: 'd-0001' });
  assert.equal(once.kind, 'derived');
  assert.equal(once.repo, null);
  assert.equal(once.path, 'derived/d-0001.md');
  assert.deepEqual(once.bytes, twice.bytes);
  assert.equal(once.digest, twice.digest);
  assert.notEqual(once.digest, deriveDocument('bucket-1k', 1, derivationPool(real)).digest);

  const [i, j] = once.derived_from;
  assert.notEqual(refKey(i), refKey(j));
  const text = once.bytes.toString('utf8');
  assert.match(text, /^<!-- derived d-0001 from specs\/[abc] \+ specs\/[abc] -->\n\n/);
  assert.ok(text.endsWith('\n') && !text.endsWith('\n\n'));
  for (const id of ['a', 'b', 'c']) {
    assert.ok(!text.includes(['first', 'second', 'third', 'fourth'].map((line) => `${id} ${line}`).join('\n\n')));
  }
});

// §3 "No whole real document": a one-block source contributes its single block, which is a
// whole document on its own, so the guarantee does not rest on taking a part — it rests on the
// second contribution always following it. Every derived document of such a pool is asserted
// to differ from every real document's bytes.
test('a one-block source contributes its block and the result is never a real document', () => {
  const oneBlock = { collection: 'specs', entry_id: 'single', text: '# single\nbody only' };
  const multi = {
    collection: 'specs',
    entry_id: 'multi',
    text: ['m one', 'm two', 'm three', 'm four'].join('\n\n'),
  };
  assert.equal(splitBlocks(oneBlock.text).length, 1);
  const pool = derivationPool([oneBlock, multi]);
  assert.equal(pool.length, 2);

  let contributed = false;
  for (let n = 1; n <= 8; n += 1) {
    const text = deriveDocument('bucket-100', n, pool).bytes.toString('utf8');
    if (text.includes(oneBlock.text)) contributed = true;
    for (const doc of pool) assert.notEqual(text, doc.text, `d-${n} equals a real document`);
  }
  assert.ok(contributed, 'no derived document carried the one-block source at all');
});
