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
  // `--allow-empty`: a fixture repository that carries no document at all still needs one commit
  // for its pin to name.
  git(cwd, 'commit', '-q', '--allow-empty', '-m', message);
  return git(cwd, 'rev-parse', 'HEAD');
};

/** A git checkout of `repo` holding `documents` (`path` → text). */
function fixtureRepo(root, repo, documents) {
  const dir = join(root, repo);
  mkdirSync(dir, { recursive: true });
  for (const [path, text] of Object.entries(documents)) {
    mkdirSync(dirname(join(dir, path)), { recursive: true });
    writeFileSync(join(dir, path), text);
  }
  git(dir, 'init', '-q');
  git(dir, 'config', 'user.name', 'corpus test');
  git(dir, 'config', 'user.email', 'corpus@example.invalid');
  git(dir, 'config', 'commit.gpgsign', 'false');
  git(dir, 'remote', 'add', 'origin', `https://github.com/42ch-dev/${repo}.git`);
  return { dir, commit: commit(dir, 'fixture') };
}

/** A checkout with 81 tracked specs documents; `name` renames them for the encoding cases. */
function fixtureSource(root, name = (i) => `doc-${String(i).padStart(3, '0')}.md`) {
  const documents = {};
  for (let i = 0; i < REAL; i += 1) documents[`.agents/specs/${name(i)}`] = `# doc ${i}\n\nbody ${i}\n`;
  return fixtureRepo(root, 'mindcore', documents);
}

// A build reads all three pinned repositories, because a document's ref is decided by collisions
// across the pinned set. nexus and spoke stay empty, so bucket-100 still selects mindcore's 81.
const fixtureSources = (root, name) => ({
  mindcore: fixtureSource(root, name),
  nexus: fixtureRepo(root, 'nexus', {}),
  spoke: fixtureRepo(root, 'spoke', {}),
});

/** `--source`/`--commit` for every fixture checkout: the pins are the fixtures' own commits. */
const sourceArgs = (sources) =>
  Object.entries(sources).flatMap(([repo, { dir, commit: hash }]) => [
    '--source',
    `${repo}=${dir}`,
    '--commit',
    `${repo}=${hash}`,
  ]);

/** `--source` only: `--check` reads the commits its manifest records. */
const checkSourceArgs = (sources) =>
  Object.entries(sources).flatMap(([repo, { dir }]) => ['--source', `${repo}=${dir}`]);

const build = (sources, out) => run(['--bucket', 'bucket-100', ...sourceArgs(sources), '--out', out]);

// §2: a colliding (collection, entry_id) carries its repo prefix, so a document keeps one ref in
// every bucket. These are the two collision branches and the pair that still collides once
// prefixed.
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

// PR-88 thread: a ref belongs to the pinned source set, not to a bucket. Deciding it from one
// bucket's documents gives the same document two refs, so disambiguate must run over every pinned
// source before a bucket selects its share.
test('disambiguate gives a cross-repo pair one ref whichever bucket selects it', () => {
  const pinned = [
    { repo: 'mindcore', collection: 'specs', entry_id: 'overview' },
    { repo: 'nexus', collection: 'specs', entry_id: 'overview' },
  ];
  disambiguate(pinned);
  assert.deepEqual(
    pinned.map((doc) => `${doc.collection}/${doc.entry_id}`),
    ['specs/mindcore/overview', 'specs/nexus/overview'],
  );
  // bucket-100 selects only mindcore's share, and the ref it carries is the one decided above.
  assert.equal(pinned.find((doc) => doc.repo === 'mindcore').entry_id, 'mindcore/overview');
});

// The same divergence through the real CLI: nexus contributes no document to bucket-100, yet its
// `overview` document decides mindcore's ref there. A bucket-local collision set would have left
// `specs/overview` in bucket-100 and `specs/mindcore/overview` in bucket-1k.
test('a build gives a non-selected repository a say in the bucket refs', (t) => {
  const root = sandbox(t);
  const sources = fixtureSources(root, (i) => (i === 0 ? 'overview.md' : `doc-${String(i).padStart(3, '0')}.md`));
  sources.nexus = fixtureRepo(join(root, 'nexus-fixture'), 'nexus', {
    '.agents/specs/overview.md': '# nexus overview\n\nbody\n',
  });

  const out = join(root, 'out');
  const built = build(sources, out);
  assert.equal(built.code, 0, built.out + built.err);

  const manifest = JSON.parse(readFileSync(join(out, 'bucket-100', 'manifest.json'), 'utf8'));
  const refs = manifest.documents.map((doc) => `${doc.document_ref.collection}/${doc.document_ref.entry_id}`);
  assert.ok(refs.includes('specs/mindcore/overview'), refs.join(' '));
  assert.ok(!refs.includes('specs/overview'));
  assert.ok(!refs.some((ref) => ref.startsWith('specs/nexus/')), 'nexus is not in bucket-100');
});

const run = (args) => {
  const result = spawnSync(process.execPath, [BUILDER, ...args], { encoding: 'utf8' });
  return { code: result.status, out: result.stdout, err: result.stderr };
};

const check = (sources, bucketDir) => run(['--check', bucketDir, ...checkSourceArgs(sources)]);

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

test('a clean rebuild reproduces every byte of the bucket', (t) => {
  const root = sandbox(t);
  const sources = fixtureSources(root);

  const first = build(sources, join(root, 'a'));
  assert.equal(first.code, 0, first.err);
  const second = build(sources, join(root, 'b'));
  assert.equal(second.code, 0, second.err);

  const a = readTree(join(root, 'a', 'bucket-100'));
  const b = readTree(join(root, 'b', 'bucket-100'));
  assert.deepEqual([...a.keys()].sort(), [...b.keys()].sort());
  for (const [name, bytes] of a) assert.deepEqual(bytes, b.get(name), `${name} differs between builds`);
  assert.equal(a.size, REAL + 19 + 1, 'real + derived + manifest files');

  assert.equal(check(sources, join(root, 'a', 'bucket-100')).code, 0);
});

// PR-88 thread: the builder read each source at its checkout HEAD, so a merged head that touched
// the counted trees broke a rebuild. The pin decides the bytes: a checkout that moved on still
// builds the same bucket, and the manifest records the pin rather than the new HEAD.
test('a checkout whose HEAD moved on still builds its pinned commit', (t) => {
  const root = sandbox(t);
  const sources = fixtureSources(root);
  const out = join(root, 'out');
  assert.equal(build(sources, out).code, 0);

  writeFileSync(join(sources.mindcore.dir, '.agents', 'specs', 'doc-000.md'), '# moved on\n\nbody\n');
  commit(sources.mindcore.dir, 'drift');

  const rebuilt = build(sources, out);
  assert.equal(rebuilt.code, 0, rebuilt.err);
  const manifest = JSON.parse(readFileSync(join(out, 'bucket-100', 'manifest.json'), 'utf8'));
  const pin = manifest.sources.find((source) => source.repo === 'mindcore').commit;
  assert.equal(pin, sources.mindcore.commit);
  assert.equal(readFileSync(join(out, 'bucket-100', 'specs', 'doc-000.md'), 'utf8'), '# doc 0\n\nbody 0\n');
  assert.equal(check(sources, join(out, 'bucket-100')).code, 0);
});

// PR-88 thread: a pin the checkout does not contain is exit 2, never a silent fallback to HEAD.
test('a pin the checkout does not contain exits 2', (t) => {
  const root = sandbox(t);
  const sources = fixtureSources(root);
  const checked = run([
    '--bucket',
    'bucket-100',
    ...sourceArgs({ ...sources, mindcore: { ...sources.mindcore, commit: 'c'.repeat(40) } }),
    '--out',
    join(root, 'out'),
  ]);
  assert.equal(checked.code, 2, checked.out + checked.err);
  assert.match(checked.err, /mindcore: .* does not contain pinned commit c{40}/);
  // The build path accepts `--commit`, so its remediation names the override.
  assert.match(checked.err, /fetch it or pass --commit mindcore=<40 hex>/);
});

// The default pins are the contract's; a checkout lacking one refuses rather than reading HEAD.
test('without --commit the builder reads the contract pin, not HEAD', (t) => {
  const root = sandbox(t);
  const sources = fixtureSources(root);
  const checked = run([
    '--bucket',
    'bucket-100',
    '--source',
    `mindcore=${sources.mindcore.dir}`,
    '--source',
    `nexus=${sources.nexus.dir}`,
    '--source',
    `spoke=${sources.spoke.dir}`,
    '--out',
    join(root, 'out'),
  ]);
  assert.equal(checked.code, 2, checked.out + checked.err);
  assert.match(checked.err, /mindcore: .* does not contain pinned commit 80a8ee3/);
});

test('--check exits 1 and names the field when the manifest repo is wrong', (t) => {
  const root = sandbox(t);
  const sources = fixtureSources(root);
  const out = join(root, 'out');
  assert.equal(build(sources, out).code, 0);

  const bucketDir = join(out, 'bucket-100');
  const manifestFile = join(bucketDir, 'manifest.json');
  const manifest = JSON.parse(readFileSync(manifestFile, 'utf8'));
  // nexus is a declared source, so a mindcore document that names it keeps the manifest parseable
  // and reaches the provenance comparison.
  const real = manifest.documents.find((doc) => doc.kind === 'real');
  real.repo = 'nexus';
  writeFileSync(manifestFile, `${JSON.stringify(manifest, null, 2)}\n`);

  const checked = check(sources, bucketDir);
  assert.equal(checked.code, 1, checked.out + checked.err);
  assert.match(checked.err, /repo is "mindcore", the manifest says "nexus"/);
});

// Both buckets are built from the whole pinned source set, so a manifest that names a subset is
// not a bucket the builder would ever write.
test('--check exits 1 when the manifest source set is not the pinned one', (t) => {
  const root = sandbox(t);
  const sources = fixtureSources(root);
  const out = join(root, 'out');
  assert.equal(build(sources, out).code, 0);

  const bucketDir = join(out, 'bucket-100');
  const manifestFile = join(bucketDir, 'manifest.json');
  const manifest = JSON.parse(readFileSync(manifestFile, 'utf8'));
  manifest.sources = manifest.sources.filter((source) => source.repo === 'mindcore');
  writeFileSync(manifestFile, `${JSON.stringify(manifest, null, 2)}\n`);

  const checked = check(sources, bucketDir);
  assert.equal(checked.code, 1, checked.out + checked.err);
  assert.match(checked.err, /sources are mindcore, the pinned source set is mindcore, nexus, spoke/);
});

test('--check exits 1 and names the field when the manifest path is wrong', (t) => {
  const root = sandbox(t);
  const sources = fixtureSources(root);
  const out = join(root, 'out');
  assert.equal(build(sources, out).code, 0);

  const bucketDir = join(out, 'bucket-100');
  const manifestFile = join(bucketDir, 'manifest.json');
  const manifest = JSON.parse(readFileSync(manifestFile, 'utf8'));
  const real = manifest.documents.find((doc) => doc.kind === 'real');
  real.path = '.agents/specs/nowhere.md';
  writeFileSync(manifestFile, `${JSON.stringify(manifest, null, 2)}\n`);

  const checked = check(sources, bucketDir);
  assert.equal(checked.code, 1, checked.out + checked.err);
  assert.match(checked.err, /path is "\.agents\/specs\/doc-000\.md", the manifest says "\.agents\/specs\/nowhere\.md"/);
});

test('--check exits 1 when a bucket file drifts by one byte', (t) => {
  const root = sandbox(t);
  const sources = fixtureSources(root);
  const out = join(root, 'out');
  assert.equal(build(sources, out).code, 0);

  const bucketDir = join(out, 'bucket-100');
  const file = join(bucketDir, 'specs', 'doc-000.md');
  appendFileSync(file, '\n');

  const checked = check(sources, bucketDir);
  assert.equal(checked.code, 1, checked.out + checked.err);
  assert.match(checked.err, /specs\/doc-000: bucket file differs from its manifest digest/);
});

test('--check exits 2 when a source is not a checkout', (t) => {
  const root = sandbox(t);
  const sources = fixtureSources(root);
  const out = join(root, 'out');
  assert.equal(build(sources, out).code, 0);

  const checked = check({ ...sources, mindcore: { ...sources.mindcore, dir: join(root, 'missing') } }, join(out, 'bucket-100'));
  assert.equal(checked.code, 2, checked.out + checked.err);
  assert.match(checked.err, /source mindcore is not a git checkout/);
});

test('--check exits 2 when the checkout lacks the commit its manifest records', (t) => {
  const root = sandbox(t);
  const sources = fixtureSources(root);
  const out = join(root, 'out');
  assert.equal(build(sources, out).code, 0);

  // A different checkout of the same repo that does not contain the recorded commit.
  const elsewhere = fixtureRepo(join(root, 'elsewhere'), 'mindcore', {});
  const checked = check({ ...sources, mindcore: elsewhere }, join(out, 'bucket-100'));
  assert.equal(checked.code, 2, checked.out + checked.err);
  assert.match(checked.err, /mindcore: .* does not contain pinned commit [0-9a-f]{40}/);
});

test('--check refuses an explicit --commit instead of guessing', (t) => {
  const root = sandbox(t);
  const sources = fixtureSources(root);
  const out = join(root, 'out');
  assert.equal(build(sources, out).code, 0);

  const checked = run([
    '--check',
    join(out, 'bucket-100'),
    '--source',
    `mindcore=${sources.mindcore.dir}`,
    '--commit',
    `mindcore=${sources.mindcore.commit}`,
  ]);
  assert.equal(checked.code, 2, checked.out + checked.err);
  assert.match(checked.err, /--check reads the commits in the bucket's manifest/);
});

// PR-88 thread: `--check` refuses `--commit`, so a missing recorded commit may only be remedied
// by fetching it. Telling the user to pass a flag the same path rejects is a contradiction.
test('--check names no --commit remediation for a missing recorded commit', (t) => {
  const root = sandbox(t);
  const sources = fixtureSources(root);
  const out = join(root, 'out');
  assert.equal(build(sources, out).code, 0);

  const elsewhere = fixtureRepo(join(root, 'elsewhere'), 'mindcore', {});
  const checked = check({ ...sources, mindcore: elsewhere }, join(out, 'bucket-100'));
  assert.equal(checked.code, 2, checked.out + checked.err);
  assert.match(checked.err, /does not contain pinned commit [0-9a-f]{40}; fetch it\n/);
  assert.doesNotMatch(checked.err, /--commit/);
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

  const unknownRepo = run(['--bucket', 'bucket-100', '--commit', 'other='.concat('a'.repeat(40))]);
  assert.equal(unknownRepo.code, 2);
  assert.match(unknownRepo.err, /unknown repository other/);
});

// §3 step 2 / N5: a zero-block document stays a real document of its bucket but is never a
// derivation source, because a contributor with no block would break the "second contribution is
// always present" promise. One of the 81 fixture documents is whitespace only, so every derived
// document of the bucket has to avoid it.
test('a zero-block real document stays in the bucket and is never a derivation source', (t) => {
  const root = sandbox(t);
  const sources = fixtureSources(root);
  writeFileSync(join(sources.mindcore.dir, '.agents', 'specs', 'doc-000.md'), ' \n\t\n');
  sources.mindcore.commit = commit(sources.mindcore.dir, 'zero-block document');

  const out = join(root, 'out');
  const built = build(sources, out);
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
  const sources = fixtureSources(root, (i) => `doc-${String(i).padStart(3, '0')}-日本.md`);
  git(sources.mindcore.dir, 'config', 'core.quotePath', 'true');

  const out = join(root, 'out');
  const built = build(sources, out);
  assert.equal(built.code, 0, built.out + built.err);
  // Every one of the 81 real documents carries the suffix, so a dropped path would have broken
  // the count guard instead of passing silently.
  assert.ok(existsSync(join(out, 'bucket-100', 'specs', 'doc-000-日本.md')));
});

test('a tracked symbolic link is refused instead of copied', (t) => {
  const root = sandbox(t);
  const sources = fixtureSources(root);
  const target = join(root, 'outside.md');
  writeFileSync(target, '# outside the source\n');
  const document = join(sources.mindcore.dir, '.agents', 'specs', 'doc-000.md');
  unlinkSync(document);
  symlinkSync(target, document);
  sources.mindcore.commit = commit(sources.mindcore.dir, 'symlinked document');

  const built = build(sources, join(root, 'out'));
  assert.equal(built.code, 2, built.out + built.err);
  assert.match(built.err, /\.agents\/specs\/doc-000\.md is a tracked symbolic link/);
});

// PR-88 thread: only a document the bucket selects can be copied, so a link under a pinned
// repository or collection the bucket never reads must not abort the build or the check. It also
// stays out of the collision set, so it cannot decide another document's ref.
test('a tracked symbolic link outside the bucket selection is skipped', (t) => {
  const root = sandbox(t);
  const sources = fixtureSources(root, (i) => (i === 0 ? 'overview.md' : `doc-${String(i).padStart(3, '0')}.md`));
  const target = join(root, 'outside.md');
  writeFileSync(target, '# outside the source\n');

  // nexus is not in bucket-100, and mindcore's docs/ is not one of its collections.
  sources.nexus = fixtureRepo(join(root, 'nexus-fixture'), 'nexus', {});
  mkdirSync(join(sources.nexus.dir, '.agents', 'specs'), { recursive: true });
  symlinkSync(target, join(sources.nexus.dir, '.agents', 'specs', 'overview.md'));
  sources.nexus.commit = commit(sources.nexus.dir, 'symlinked document');
  mkdirSync(join(sources.mindcore.dir, 'docs'), { recursive: true });
  symlinkSync(target, join(sources.mindcore.dir, 'docs', 'guide.md'));
  sources.mindcore.commit = commit(sources.mindcore.dir, 'symlinked docs document');

  const out = join(root, 'out');
  const built = build(sources, out);
  assert.equal(built.code, 0, built.out + built.err);

  const bucketDir = join(out, 'bucket-100');
  const manifest = JSON.parse(readFileSync(join(bucketDir, 'manifest.json'), 'utf8'));
  // Neither link was copied, and the nexus link never entered the collision set: mindcore's own
  // overview keeps the unprefixed ref.
  assert.ok(!existsSync(join(bucketDir, 'docs')), 'a non-selected collection was copied');
  const refs = manifest.documents.map((doc) => `${doc.document_ref.collection}/${doc.document_ref.entry_id}`);
  assert.ok(refs.includes('specs/overview'), refs.join(' '));
  assert.ok(!refs.some((ref) => ref.startsWith('docs/')));

  assert.equal(check(sources, bucketDir).code, 0);
});

// QC3 B4: `--check` certifies one complete bucket. A self-consistent partial manifest is legal for
// the schema validator but is not a bucket of the declared profile, so it must not pass.
test('--check exits 1 when the manifest counts are not the bucket profile', (t) => {
  const root = sandbox(t);
  const sources = fixtureSources(root);
  const out = join(root, 'out');
  assert.equal(build(sources, out).code, 0);

  const bucketDir = join(out, 'bucket-100');
  const manifestFile = join(bucketDir, 'manifest.json');
  const manifest = JSON.parse(readFileSync(manifestFile, 'utf8'));
  // Drop one real document and keep the counts consistent with the shortened list, which is
  // exactly the small self-consistent manifest the count guard alone would have certified.
  manifest.documents = manifest.documents.filter((doc) => doc.document_ref.entry_id !== 'doc-000');
  manifest.counts = { real: REAL - 1, derived: 19, total: REAL - 1 + 19 };
  writeFileSync(manifestFile, `${JSON.stringify(manifest, null, 2)}\n`);

  const checked = check(sources, bucketDir);
  assert.equal(checked.code, 1, checked.out + checked.err);
  assert.match(checked.err, /bucket-100: counts \{real: 80, derived: 19, total: 99\} are not the declared/);
  assert.match(checked.err, /\{real: 81, derived: 19, total: 100\}/);
});

// QC3 B4: the counts belong to the tree, so `--check` recounts the bucket files instead of trusting
// the manifest's own arithmetic.
test('--check exits 1 when the bucket contents disagree with the manifest counts', (t) => {
  const root = sandbox(t);
  const sources = fixtureSources(root);
  const out = join(root, 'out');
  assert.equal(build(sources, out).code, 0);

  const bucketDir = join(out, 'bucket-100');
  unlinkSync(join(bucketDir, 'derived', 'd-0019.md'));

  const checked = check(sources, bucketDir);
  assert.equal(checked.code, 1, checked.out + checked.err);
  assert.match(checked.err, /bucket-100: the bucket holds 81 real \+ 18 derived files, the manifest counts 81 real \+ 19 derived/);
});

// QC3 B5: the manifest is a bucket-owned file like every document, on both access paths.
test('a build refuses to write through a linked manifest', (t) => {
  const root = sandbox(t);
  const sources = fixtureSources(root);
  const out = join(root, 'out');
  const bucketDir = join(out, 'bucket-100');
  mkdirSync(bucketDir, { recursive: true });
  const target = join(root, 'elsewhere.json');
  writeFileSync(target, '{}\n');
  symlinkSync(target, join(bucketDir, 'manifest.json'));

  const built = build(sources, out);
  assert.equal(built.code, 2, built.out + built.err);
  assert.match(built.err, /manifest\.json is a symbolic link; refusing to write outside the bucket/);
  // The link target is still the caller's own file, untouched by the refused build.
  assert.equal(readFileSync(target, 'utf8'), '{}\n');
});

test('--check refuses a linked manifest instead of reading through it', (t) => {
  const root = sandbox(t);
  const sources = fixtureSources(root);
  const out = join(root, 'out');
  assert.equal(build(sources, out).code, 0);

  const bucketDir = join(out, 'bucket-100');
  const manifestFile = join(bucketDir, 'manifest.json');
  const away = join(root, 'away.json');
  writeFileSync(away, readFileSync(manifestFile));
  unlinkSync(manifestFile);
  symlinkSync(away, manifestFile);

  const checked = check(sources, bucketDir);
  assert.equal(checked.code, 2, checked.out + checked.err);
  assert.match(checked.err, /manifest\.json: is a symbolic link, not a bucket file/);
});

test('--check refuses a linked bucket entry and does not hash through it', (t) => {
  const root = sandbox(t);
  const sources = fixtureSources(root);
  const out = join(root, 'out');
  assert.equal(build(sources, out).code, 0);

  const bucketDir = join(out, 'bucket-100');
  const file = join(bucketDir, 'specs', 'doc-000.md');
  const away = join(root, 'away.md');
  writeFileSync(away, readFileSync(file));
  unlinkSync(file);
  symlinkSync(away, file);

  const checked = check(sources, bucketDir);
  assert.equal(checked.code, 1, checked.out + checked.err);
  assert.match(checked.err, /specs\/doc-000: specs\/doc-000\.md is a symbolic link, not a bucket document/);
});

// BUG-01: the bucket is a rebuild target, so a stale document of a previous build must not
// survive one. A rebuild of the same pinned set into the same `--out` has to pass `--check`
// again instead of reporting the builder's own leftovers as drift.
test('a rebuild into the same output directory clears the previous build and passes --check', (t) => {
  const root = sandbox(t);
  const sources = fixtureSources(root);
  const out = join(root, 'out');
  assert.equal(build(sources, out).code, 0);

  // A document the next build will not produce, standing in for a pinned-set change (a renamed
  // spec, a dropped page) that leaves a file behind in an output directory reused as-is.
  writeFileSync(join(out, 'bucket-100', 'specs', 'stale-document.md'), '# stale\n\nbody\n');
  writeFileSync(join(out, 'bucket-100', 'derived', 'd-9999.md'), '<!-- stale derived -->\n\nbody\n');

  const checked = check(sources, join(out, 'bucket-100'));
  assert.equal(checked.code, 1, checked.out + checked.err);
  assert.match(checked.err, /specs\/stale-document\.md: bucket file is not in the manifest/);

  const rebuilt = build(sources, out);
  assert.equal(rebuilt.code, 0, rebuilt.out + rebuilt.err);
  assert.ok(!existsSync(join(out, 'bucket-100', 'specs', 'stale-document.md')), 'stale real document survived');
  assert.ok(!existsSync(join(out, 'bucket-100', 'derived', 'd-9999.md')), 'stale derived document survived');

  const after = check(sources, join(out, 'bucket-100'));
  assert.equal(after.code, 0, after.out + after.err);
  assert.match(after.out, /ok: bucket-100 100 documents/);
});

// BUG-01 / D22: clearing a bucket must never follow a link out of it.
test('a rebuild refuses a linked collection directory instead of clearing through it', (t) => {
  const root = sandbox(t);
  const sources = fixtureSources(root);
  const out = join(root, 'out');
  assert.equal(build(sources, out).code, 0);

  const bucketDir = join(out, 'bucket-100');
  const specs = join(bucketDir, 'specs');
  const away = join(root, 'away-specs');
  rmSync(specs, { recursive: true, force: true });
  mkdirSync(away);
  writeFileSync(join(away, 'keep.md'), '# keep\n\nbody\n');
  symlinkSync(away, specs);

  const rebuilt = build(sources, out);
  assert.equal(rebuilt.code, 2, rebuilt.out + rebuilt.err);
  assert.match(rebuilt.err, /specs is a symbolic link; refusing to write outside the bucket/);
  assert.equal(readFileSync(join(away, 'keep.md'), 'utf8'), '# keep\n\nbody\n');
});
