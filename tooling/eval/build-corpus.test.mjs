// Behaviour tests for the builder and drift check (spec §2). Each test drives the real CLI
// against throwaway git checkouts, so nothing here needs the pinned sibling repositories.
import assert from 'node:assert/strict';
import { execFileSync, spawnSync } from 'node:child_process';
import {
  appendFileSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  readdirSync,
  rmSync,
  symlinkSync,
  unlinkSync,
  writeFileSync,
} from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';

import { disambiguate, toPosix } from './build-corpus.mjs';

const BUILDER = join(dirname(fileURLToPath(import.meta.url)), 'build-corpus.mjs');

// The builder fixes its two bucket sizes, so a fixture source carries exactly 81 tracked
// markdown files below `.agents/specs`.
const REAL = 81;

const git = (cwd, ...args) => execFileSync('git', args, { cwd, encoding: 'utf8' }).trim();

const commit = (cwd, message) => {
  git(cwd, 'add', '-A');
  git(cwd, 'commit', '-q', '-m', message);
  return git(cwd, 'rev-parse', 'HEAD');
};

/** A checkout with 81 tracked specs documents; `name` renames them for the encoding cases. */
function fixtureSource(root, name = (i) => `doc-${String(i).padStart(3, '0')}.md`) {
  const dir = join(root, 'mindcore');
  mkdirSync(join(dir, '.agents', 'specs'), { recursive: true });
  for (let i = 0; i < REAL; i += 1) {
    writeFileSync(join(dir, '.agents', 'specs', name(i)), `# doc ${i}\n\nbody ${i}\n`);
  }
  git(dir, 'init', '-q');
  git(dir, 'config', 'user.name', 'corpus test');
  git(dir, 'config', 'user.email', 'corpus@example.invalid');
  git(dir, 'config', 'commit.gpgsign', 'false');
  git(dir, 'remote', 'add', 'origin', 'https://github.com/42ch-dev/mindcore.git');
  return { dir, commit: commit(dir, 'fixture') };
}

// §2: a colliding (collection, entry_id) carries its repo prefix, so a document keeps one ref in
// every bucket. These are the three branches: the fixed index files, any further collision, and a
// pair that still collides once prefixed.
test('disambiguate prefixes a corpus index file with its repo', () => {
  const documents = [
    { repo: 'mindcore', collection: 'specs', entry_id: 'README' },
    { repo: 'mindcore', collection: 'specs', entry_id: 'architecture/facade' },
  ];
  disambiguate(documents);
  assert.deepEqual(
    documents.map((doc) => `${doc.collection}/${doc.entry_id}`),
    ['specs/mindcore/README', 'specs/architecture/facade'],
  );
});

test('disambiguate prefixes both sides of a collision that is not an index file', () => {
  const documents = [
    { repo: 'mindcore', collection: 'docs', entry_id: 'specs/cli/overview' },
    { repo: 'spoke', collection: 'docs', entry_id: 'specs/cli/overview' },
    { repo: 'mindcore', collection: 'specs', entry_id: 'unique' },
  ];
  disambiguate(documents);
  assert.deepEqual(
    documents.map((doc) => `${doc.collection}/${doc.entry_id}`),
    ['docs/mindcore/specs/cli/overview', 'docs/spoke/specs/cli/overview', 'specs/unique'],
  );
});

test('disambiguate throws when prefixing still collides', () => {
  // The index file takes its repo prefix; a second document that was already named
  // `nexus/README` is not prefixed, because its own key occurs once.
  const documents = [
    { repo: 'nexus', collection: 'specs', entry_id: 'README' },
    { repo: 'nexus', collection: 'specs', entry_id: 'nexus/README' },
  ];
  assert.throws(() => disambiguate(documents), /specs\/nexus\/README collides with another document/);
});

const run = (args) => {
  const result = spawnSync(process.execPath, [BUILDER, ...args], { encoding: 'utf8' });
  return { code: result.status, out: result.stdout, err: result.stderr };
};

// PR-88 thread: `--check` splits on-disk paths it built with `join` while the manifest stores
// POSIX paths, so the conversion has to happen before any split — on a host whose `sep` is `\`
// the unnormalized form reads as one component and reports drift on a clean bucket.
test('toPosix converts a joined path to the manifest form before it is split', () => {
  const bucketDir = join(tmpdir(), 'bucket-100');
  const joined = join(bucketDir, 'derived', 'd-0001.md').slice(bucketDir.length + 1);
  const rel = toPosix(joined);

  assert.equal(rel, 'derived/d-0001.md');
  assert.equal(rel.split('/')[0], 'derived');
  assert.equal(rel.slice(rel.indexOf('/') + 1, -3), 'd-0001');

  // The separator-dependent failure this thread reported, replayed: a backslash-joined path read
  // without conversion is one component, so the clean bucket would count every document as real
  // and name a ref that is not in the manifest.
  const naive = 'derived\\d-0001.md';
  assert.equal(naive.split('/')[0], 'derived\\d-0001.md');
  assert.equal(naive.indexOf('/'), -1);
  // Idempotent: an already-POSIX path passes through unchanged.
  assert.equal(toPosix(rel), rel);
});

const readTree = (root) => {
  const files = new Map();
  const walk = (dir) => {
    for (const entry of readdirSync(dir, { withFileTypes: true })) {
      const path = join(dir, entry.name);
      if (entry.isDirectory()) walk(path);
      else files.set(path.slice(root.length + 1), readFileSync(path));
    }
  };
  walk(root);
  return files;
};

const sandbox = (t) => {
  const root = mkdtempSync(join(tmpdir(), 'corpus-test-'));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  return root;
};

const build = (root, source, out) =>
  run(['--bucket', 'bucket-100', '--source', `mindcore=${source.dir}`, '--out', out]);

test('a clean rebuild reproduces every byte of the bucket', (t) => {
  const root = sandbox(t);
  const source = fixtureSource(root);

  const first = build(root, source, join(root, 'a'));
  assert.equal(first.code, 0, first.err);
  const second = build(root, source, join(root, 'b'));
  assert.equal(second.code, 0, second.err);

  const a = readTree(join(root, 'a', 'bucket-100'));
  const b = readTree(join(root, 'b', 'bucket-100'));
  assert.deepEqual([...a.keys()].sort(), [...b.keys()].sort());
  for (const [name, bytes] of a) assert.deepEqual(bytes, b.get(name), `${name} differs between builds`);
  assert.equal(a.size, REAL + 19 + 1, 'real + derived + manifest files');

  assert.equal(run(['--check', join(root, 'a', 'bucket-100'), '--source', `mindcore=${source.dir}`]).code, 0);
});

test('--check exits 1 and names the field when the manifest repo is wrong', (t) => {
  const root = sandbox(t);
  const source = fixtureSource(root);
  const out = join(root, 'out');
  assert.equal(build(root, source, out).code, 0);

  const bucketDir = join(out, 'bucket-100');
  const manifestFile = join(bucketDir, 'manifest.json');
  const manifest = JSON.parse(readFileSync(manifestFile, 'utf8'));
  // A second listed source keeps the manifest shape valid, so the bad repo reaches the
  // provenance comparison instead of failing manifest parsing.
  manifest.sources.push({ repo: 'nexus', remote: 'https://github.com/42ch-dev/nexus.git', commit: source.commit });
  const real = manifest.documents.find((doc) => doc.kind === 'real');
  real.repo = 'nexus';
  writeFileSync(manifestFile, `${JSON.stringify(manifest, null, 2)}\n`);

  const checked = run([
    '--check',
    bucketDir,
    '--source',
    `mindcore=${source.dir}`,
    '--source',
    `nexus=${source.dir}`,
  ]);
  assert.equal(checked.code, 1, checked.out + checked.err);
  assert.match(checked.err, /bucket-100: sources are mindcore, nexus, the bucket is built from mindcore/);
  assert.match(checked.err, /repo is "mindcore", the manifest says "nexus"/);
});

test('--check exits 1 and names the field when the manifest path is wrong', (t) => {
  const root = sandbox(t);
  const source = fixtureSource(root);
  const out = join(root, 'out');
  assert.equal(build(root, source, out).code, 0);

  const bucketDir = join(out, 'bucket-100');
  const manifestFile = join(bucketDir, 'manifest.json');
  const manifest = JSON.parse(readFileSync(manifestFile, 'utf8'));
  const real = manifest.documents.find((doc) => doc.kind === 'real');
  real.path = '.agents/specs/nowhere.md';
  writeFileSync(manifestFile, `${JSON.stringify(manifest, null, 2)}\n`);

  const checked = run(['--check', bucketDir, '--source', `mindcore=${source.dir}`]);
  assert.equal(checked.code, 1, checked.out + checked.err);
  assert.match(checked.err, /path is "\.agents\/specs\/doc-000\.md", the manifest says "\.agents\/specs\/nowhere\.md"/);
});

test('--check exits 1 when a bucket file drifts by one byte', (t) => {
  const root = sandbox(t);
  const source = fixtureSource(root);
  const out = join(root, 'out');
  assert.equal(build(root, source, out).code, 0);

  const bucketDir = join(out, 'bucket-100');
  const file = join(bucketDir, 'specs', 'doc-000.md');
  appendFileSync(file, '\n');

  const checked = run(['--check', bucketDir, '--source', `mindcore=${source.dir}`]);
  assert.equal(checked.code, 1, checked.out + checked.err);
  assert.match(checked.err, /specs\/doc-000: bucket file differs from its manifest digest/);
});

test('--check exits 2 when a source is not a checkout', (t) => {
  const root = sandbox(t);
  const source = fixtureSource(root);
  const out = join(root, 'out');
  assert.equal(build(root, source, out).code, 0);

  const checked = run([
    '--check',
    join(out, 'bucket-100'),
    '--source',
    `mindcore=${join(root, 'missing')}`,
  ]);
  assert.equal(checked.code, 2, checked.out + checked.err);
  assert.match(checked.err, /source mindcore is not a git checkout/);
});

test('--check exits 2 when a source HEAD is not the recorded commit', (t) => {
  const root = sandbox(t);
  const source = fixtureSource(root);
  const out = join(root, 'out');
  assert.equal(build(root, source, out).code, 0);

  writeFileSync(join(source.dir, '.agents', 'specs', 'doc-000.md'), '# moved on\n');
  commit(source.dir, 'drift');

  const checked = run(['--check', join(out, 'bucket-100'), '--source', `mindcore=${source.dir}`]);
  assert.equal(checked.code, 2, checked.out + checked.err);
  assert.match(checked.err, /mindcore: HEAD is [0-9a-f]{40}, the manifest records [0-9a-f]{40}/);
});

test('a usage error exits 2', () => {
  const unknown = run(['--nope']);
  assert.equal(unknown.code, 2);
  assert.match(unknown.err, /unknown argument --nope/);

  const neither = run([]);
  assert.equal(neither.code, 2);
  assert.match(neither.err, /pass --bucket <bucket> or --check <bucket-dir>/);

  const both = run(['--check', '/tmp/x', '--bucket', 'bucket-100']);
  assert.equal(both.code, 2);
  assert.match(both.err, /--check takes a bucket directory, sources and nothing else/);
});

// §3 step 2 / N5: a zero-block document stays a real document of its bucket but is never a
// derivation source, because a contributor with no block would break the "second contribution is
// always present" promise. One of the 81 fixture documents is whitespace only, so every derived
// document of the bucket has to avoid it.
test('a zero-block real document stays in the bucket and is never a derivation source', (t) => {
  const root = sandbox(t);
  const source = fixtureSource(root);
  writeFileSync(join(source.dir, '.agents', 'specs', 'doc-000.md'), ' \n\t\n');
  commit(source.dir, 'zero-block document');

  const out = join(root, 'out');
  const built = build(root, source, out);
  assert.equal(built.code, 0, built.out + built.err);

  const bucketDir = join(out, 'bucket-100');
  const manifest = JSON.parse(readFileSync(join(bucketDir, 'manifest.json'), 'utf8'));
  const empty = manifest.documents.find((doc) => doc.document_ref.entry_id === 'doc-000');
  // Still a real document of the bucket, with its own bytes and digest.
  assert.equal(empty.kind, 'real');
  assert.equal(readFileSync(join(bucketDir, 'specs', 'doc-000.md'), 'utf8'), ' \n\t\n');
  // Never a source of any derived document.
  for (const doc of manifest.documents.filter((d) => d.kind === 'derived')) {
    assert.ok(
      !doc.derived_from.some((ref) => ref.entry_id === 'doc-000'),
      `${doc.document_ref.entry_id} used the zero-block document`,
    );
  }
  // Both contributions are present in each derived file, so none ends in two newlines.
  for (const doc of manifest.documents.filter((d) => d.kind === 'derived')) {
    const text = readFileSync(join(bucketDir, 'derived', `${doc.document_ref.entry_id}.md`), 'utf8');
    assert.ok(!text.endsWith('\n\n'), `${doc.document_ref.entry_id} has an empty contribution`);
  }
});

// QC3-03/B6: `ls-tree --name-only` renders paths in Git's display format, so a non-ASCII name
// arrives C-quoted and fails `.endsWith(".md")` before the count guard sees it. The fixture sets
// quotePath explicitly so the case holds whatever the ambient Git config says.
test('a non-ASCII path is enumerated and built under quotePath', (t) => {
  const root = sandbox(t);
  const source = fixtureSource(root, (i) => `doc-${String(i).padStart(3, '0')}-日本.md`);
  git(source.dir, 'config', 'core.quotePath', 'true');

  const out = join(root, 'out');
  const built = build(root, source, out);
  assert.equal(built.code, 0, built.out + built.err);
  // Every one of the 81 real documents carries the suffix, so a dropped path would have broken
  // the count guard instead of passing silently.
  assert.ok(existsSync(join(out, 'bucket-100', 'specs', 'doc-000-日本.md')));
});

test('a tracked symbolic link is refused instead of copied', (t) => {
  const root = sandbox(t);
  const source = fixtureSource(root);
  const target = join(root, 'outside.md');
  writeFileSync(target, '# outside the source\n');
  const document = join(source.dir, '.agents', 'specs', 'doc-000.md');
  unlinkSync(document);
  symlinkSync(target, document);
  commit(source.dir, 'symlinked document');

  const built = build(root, source, join(root, 'out'));
  assert.equal(built.code, 2, built.out + built.err);
  assert.match(built.err, /\.agents\/specs\/doc-000\.md is a tracked symbolic link/);
});

// QC3 B4: `--check` certifies one complete bucket. A self-consistent partial manifest is legal for
// the schema validator but is not a bucket of the declared profile, so it must not pass.
test('--check exits 1 when the manifest counts are not the bucket profile', (t) => {
  const root = sandbox(t);
  const source = fixtureSource(root);
  const out = join(root, 'out');
  assert.equal(build(root, source, out).code, 0);

  const bucketDir = join(out, 'bucket-100');
  const manifestFile = join(bucketDir, 'manifest.json');
  const manifest = JSON.parse(readFileSync(manifestFile, 'utf8'));
  // Drop one real document and keep the counts consistent with the shortened list, which is
  // exactly the small self-consistent manifest the count guard alone would have certified.
  manifest.documents = manifest.documents.filter((doc) => doc.document_ref.entry_id !== 'doc-000');
  manifest.counts = { real: REAL - 1, derived: 19, total: REAL - 1 + 19 };
  writeFileSync(manifestFile, `${JSON.stringify(manifest, null, 2)}\n`);

  const checked = run(['--check', bucketDir, '--source', `mindcore=${source.dir}`]);
  assert.equal(checked.code, 1, checked.out + checked.err);
  assert.match(checked.err, /bucket-100: counts \{real: 80, derived: 19, total: 99\} are not the declared/);
  assert.match(checked.err, /\{real: 81, derived: 19, total: 100\}/);
});

// QC3 B4: the counts belong to the tree, so `--check` recounts the bucket files instead of trusting
// the manifest's own arithmetic.
test('--check exits 1 when the bucket contents disagree with the manifest counts', (t) => {
  const root = sandbox(t);
  const source = fixtureSource(root);
  const out = join(root, 'out');
  assert.equal(build(root, source, out).code, 0);

  const bucketDir = join(out, 'bucket-100');
  unlinkSync(join(bucketDir, 'derived', 'd-0019.md'));

  const checked = run(['--check', bucketDir, '--source', `mindcore=${source.dir}`]);
  assert.equal(checked.code, 1, checked.out + checked.err);
  assert.match(checked.err, /bucket-100: the bucket holds 81 real \+ 18 derived files, the manifest counts 81 real \+ 19 derived/);
});

// QC3 B5: the manifest is a bucket-owned file like every document, on both access paths.
test('a build refuses to write through a linked manifest', (t) => {
  const root = sandbox(t);
  const source = fixtureSource(root);
  const out = join(root, 'out');
  const bucketDir = join(out, 'bucket-100');
  mkdirSync(bucketDir, { recursive: true });
  const target = join(root, 'elsewhere.json');
  writeFileSync(target, '{}\n');
  symlinkSync(target, join(bucketDir, 'manifest.json'));

  const built = build(root, source, out);
  assert.equal(built.code, 2, built.out + built.err);
  assert.match(built.err, /manifest\.json is a symbolic link; refusing to write outside the bucket/);
  // The link target is still the caller's own file, untouched by the refused build.
  assert.equal(readFileSync(target, 'utf8'), '{}\n');
});

test('--check refuses a linked manifest instead of reading through it', (t) => {
  const root = sandbox(t);
  const source = fixtureSource(root);
  const out = join(root, 'out');
  assert.equal(build(root, source, out).code, 0);

  const bucketDir = join(out, 'bucket-100');
  const manifestFile = join(bucketDir, 'manifest.json');
  const away = join(root, 'away.json');
  writeFileSync(away, readFileSync(manifestFile));
  unlinkSync(manifestFile);
  symlinkSync(away, manifestFile);

  const checked = run(['--check', bucketDir, '--source', `mindcore=${source.dir}`]);
  assert.equal(checked.code, 2, checked.out + checked.err);
  assert.match(checked.err, /manifest\.json: is a symbolic link, not a bucket file/);
});

test('--check refuses a linked bucket entry and does not hash through it', (t) => {
  const root = sandbox(t);
  const source = fixtureSource(root);
  const out = join(root, 'out');
  assert.equal(build(root, source, out).code, 0);

  const bucketDir = join(out, 'bucket-100');
  const file = join(bucketDir, 'specs', 'doc-000.md');
  const away = join(root, 'away.md');
  writeFileSync(away, readFileSync(file));
  unlinkSync(file);
  symlinkSync(away, file);

  const checked = run(['--check', bucketDir, '--source', `mindcore=${source.dir}`]);
  assert.equal(checked.code, 1, checked.out + checked.err);
  assert.match(checked.err, /specs\/doc-000: specs\/doc-000\.md is a symbolic link, not a bucket document/);
});

// BUG-01: the bucket is a rebuild target, so a stale document of a previous build must not
// survive one. A rebuild of the same pinned set into the same `--out` has to pass `--check`
// again instead of reporting the builder's own leftovers as drift.
test('a rebuild into the same output directory clears the previous build and passes --check', (t) => {
  const root = sandbox(t);
  const source = fixtureSource(root);
  const out = join(root, 'out');
  assert.equal(build(root, source, out).code, 0);

  // A document the next build will not produce, standing in for a pinned-set change (a renamed
  // spec, a dropped page) that leaves a file behind in an output directory reused as-is.
  writeFileSync(join(out, 'bucket-100', 'specs', 'stale-document.md'), '# stale\n\nbody\n');
  writeFileSync(join(out, 'bucket-100', 'derived', 'd-9999.md'), '<!-- stale derived -->\n\nbody\n');

  const checked = run(['--check', join(out, 'bucket-100'), '--source', `mindcore=${source.dir}`]);
  assert.equal(checked.code, 1, checked.out + checked.err);
  assert.match(checked.err, /specs\/stale-document\.md: bucket file is not in the manifest/);

  const rebuilt = build(root, source, out);
  assert.equal(rebuilt.code, 0, rebuilt.out + rebuilt.err);
  assert.ok(!existsSync(join(out, 'bucket-100', 'specs', 'stale-document.md')), 'stale real document survived');
  assert.ok(!existsSync(join(out, 'bucket-100', 'derived', 'd-9999.md')), 'stale derived document survived');

  const after = run(['--check', join(out, 'bucket-100'), '--source', `mindcore=${source.dir}`]);
  assert.equal(after.code, 0, after.out + after.err);
  assert.match(after.out, /ok: bucket-100 100 documents/);
});

// BUG-01 / D22: clearing a bucket must never follow a link out of it.
test('a rebuild refuses a linked collection directory instead of clearing through it', (t) => {
  const root = sandbox(t);
  const source = fixtureSource(root);
  const out = join(root, 'out');
  assert.equal(build(root, source, out).code, 0);

  const bucketDir = join(out, 'bucket-100');
  const specs = join(bucketDir, 'specs');
  const away = join(root, 'away-specs');
  rmSync(specs, { recursive: true, force: true });
  mkdirSync(away);
  writeFileSync(join(away, 'keep.md'), '# keep\n\nbody\n');
  symlinkSync(away, specs);

  const rebuilt = build(root, source, out);
  assert.equal(rebuilt.code, 2, rebuilt.out + rebuilt.err);
  assert.match(rebuilt.err, /specs is a symbolic link; refusing to write outside the bucket/);
  assert.equal(readFileSync(join(away, 'keep.md'), 'utf8'), '# keep\n\nbody\n');
});
