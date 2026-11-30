// Behaviour tests for the builder and drift check (spec §2). Each test drives the real CLI
// against throwaway git checkouts, so nothing here needs the pinned sibling repositories.
import assert from 'node:assert/strict';
import { execFileSync, spawnSync } from 'node:child_process';
import {
  appendFileSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  readdirSync,
  rmSync,
  writeFileSync,
} from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';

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

/** A checkout with 81 tracked specs documents. */
function fixtureSource(root) {
  const dir = join(root, 'mindcore');
  mkdirSync(join(dir, '.agents', 'specs'), { recursive: true });
  for (let i = 0; i < REAL; i += 1) {
    writeFileSync(join(dir, '.agents', 'specs', `doc-${String(i).padStart(3, '0')}.md`), `# doc ${i}\n\nbody ${i}\n`);
  }
  git(dir, 'init', '-q');
  git(dir, 'config', 'user.name', 'corpus test');
  git(dir, 'config', 'user.email', 'corpus@example.invalid');
  git(dir, 'config', 'commit.gpgsign', 'false');
  git(dir, 'remote', 'add', 'origin', 'https://github.com/42ch-dev/mindcore.git');
  return { dir, commit: commit(dir, 'fixture') };
}

const run = (args) => {
  const result = spawnSync(process.execPath, [BUILDER, ...args], { encoding: 'utf8' });
  return { code: result.status, out: result.stdout, err: result.stderr };
};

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
