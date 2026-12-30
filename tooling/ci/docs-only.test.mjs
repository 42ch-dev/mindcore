// The classifier is driven through the real script against throwaway Git
// repositories: real commits, real merge bases, real renames.
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import test from 'node:test';

const HERE = dirname(fileURLToPath(import.meta.url));
const SCRIPT = join(HERE, 'docs-only.mjs');
const GATE = join(HERE, 'docs-only-gate.sh');
// The trusted classifier a fixture repository commits at its base.
const CLASSIFIER = readFileSync(SCRIPT, 'utf8');

// No dependence on the developer's global or system Git config.
const GIT_ENV = {
  GIT_CONFIG_GLOBAL: '/dev/null',
  GIT_CONFIG_SYSTEM: '/dev/null',
  GIT_CONFIG_NOSYSTEM: '1',
  GIT_AUTHOR_NAME: 'test',
  GIT_AUTHOR_EMAIL: 'test@example.invalid',
  GIT_COMMITTER_NAME: 'test',
  GIT_COMMITTER_EMAIL: 'test@example.invalid',
};

function sandbox() {
  const root = mkdtempSync(join(tmpdir(), 'docs-only-'));
  const env = { ...process.env, ...GIT_ENV };
  const git = (...args) => {
    const result = spawnSync('git', args, { cwd: root, encoding: 'utf8', env });
    assert.equal(result.status, 0, `git ${args.join(' ')}: ${result.stderr}`);
    return result.stdout.trim();
  };
  git('init', '--quiet', '--initial-branch', 'main');
  git('config', 'commit.gpgsign', 'false');
  git('config', 'tag.gpgsign', 'false');
  const write = (path, body = 'body\n') => {
    const absolute = join(root, path);
    mkdirSync(dirname(absolute), { recursive: true });
    writeFileSync(absolute, body);
  };
  const commit = (message) => {
    git('add', '--all');
    git('commit', '--quiet', '-m', message);
    return git('rev-parse', 'HEAD');
  };
  const run = (args, extraEnv = {}) =>
    spawnSync(process.execPath, [SCRIPT, ...args], {
      cwd: root,
      encoding: 'utf8',
      env: { ...env, ...extraEnv },
    });
  const runGate = (args, extraEnv = {}) =>
    spawnSync('bash', [GATE, ...args], {
      cwd: root,
      encoding: 'utf8',
      env: { ...env, ...extraEnv },
    });
  return { root, git, write, commit, run, runGate };
}

// Every case starts from a commit holding code, so only the reviewed change is
// under test.
function withCode(t) {
  const s = sandbox();
  t.after(() => rmSync(s.root, { recursive: true, force: true }));
  s.write('crates/lib.rs', 'pub fn a() {}\n');
  const base = s.commit('base');
  return { ...s, base };
}

test('a change confined to documentation is true', (t) => {
  const s = withCode(t);
  s.write('README.md');
  s.write('README.zh-CN.md');
  s.write('docs/guide.md');
  s.write('.agents/specs/thing.md');
  s.write('LICENSE', 'license\n');
  s.write('llms.txt', '# docs\n');
  s.write('docs/assets/architecture.archify.json', '{}\n');
  s.write('docs/assets/architecture.svg', '<svg/>\n');
  s.write('docs/assets/hero-en-light.svg', '<svg/>\n');
  s.write('docs/assets/hero-en-dark.svg', '<svg/>\n');
  s.write('docs/assets/hero-zh-light.svg', '<svg/>\n');
  s.write('docs/assets/hero-zh-dark.svg', '<svg/>\n');
  s.write('docs/assets/mind-concept.png', 'png\n');
  s.write('docs/.gitkeep', '');
  s.write('.agents/specs/.gitkeep', '');
  const head = s.commit('docs');

  const result = s.run([s.base, head]);
  assert.equal(result.status, 0, result.stderr);
  assert.equal(result.stdout, 'true\n');
});

test('a change with documentation and code is false', (t) => {
  const s = withCode(t);
  s.write('README.md');
  s.write('crates/lib.rs', 'pub fn b() {}\n');
  const head = s.commit('docs and code');

  const result = s.run([s.base, head]);
  assert.equal(result.status, 0, result.stderr);
  assert.equal(result.stdout, 'false\n');
});

// An allowlisted suffix is not enough: an executable, workflow, script or data
// file below a documentation tree is code.
for (const path of [
  'docs/run.sh',
  'docs/ci.yml',
  'docs/tool.mjs',
  '.agents/specs/x.rs',
  'docs/data.json',
  '.gitkeep',
  // Markdown is documentation only under the documentation trees; a fixture,
  // tooling or workflow path is source or test input.
  'crates/mindcore-runtime/tests/fixtures/answer.md',
  'tooling/guide.md',
  '.github/x.md',
  'CONTRIBUTING.md',
  // A root-README pattern must not reach a nested path that starts with README.
  'README-fixtures/input.md',
  // Only the exact allowlisted assets are documentation: no wildcard under
  // docs/assets/, and no other root file.
  'docs/assets/other.png',
  'docs/assets/run.sh',
  'docs/assets/mind-concept.png.bak',
  'foo.txt',
]) {
  test(`a non-documentation file keeps the change non-doc: ${path}`, (t) => {
    const s = withCode(t);
    s.write('README.md');
    s.write(path, path.endsWith('.gitkeep') ? '' : 'x\n');
    const head = s.commit('non-doc');

    const result = s.run([s.base, head]);
    assert.equal(result.status, 0, result.stderr);
    assert.equal(result.stdout, 'false\n');
  });
}

test('a source renamed into a documentation path is false', (t) => {
  const s = withCode(t);
  s.write('docs/.gitkeep', '');
  s.git('mv', 'crates/lib.rs', 'docs/lib.md');
  const head = s.commit('rename into docs');

  const result = s.run([s.base, head]);
  assert.equal(result.status, 0, result.stderr);
  assert.equal(result.stdout, 'false\n');
});

test('a documentation file renamed into a source path is false', (t) => {
  const s = withCode(t);
  s.write('docs/guide.md');
  s.git('add', '--all');
  s.git('commit', '--quiet', '-m', 'docs');
  const base = s.git('rev-parse', 'HEAD');
  s.git('mv', 'docs/guide.md', 'crates/guide.rs');
  const head = s.commit('rename into source');

  const result = s.run([base, head]);
  assert.equal(result.status, 0, result.stderr);
  assert.equal(result.stdout, 'false\n');
});

test('a documentation file renamed within documentation is true', (t) => {
  const s = withCode(t);
  s.write('docs/guide.md');
  s.git('add', '--all');
  s.git('commit', '--quiet', '-m', 'docs');
  const base = s.git('rev-parse', 'HEAD');
  s.git('mv', 'docs/guide.md', 'docs/handbook.md');
  const head = s.commit('rename in docs');

  const result = s.run([base, head]);
  assert.equal(result.status, 0, result.stderr);
  assert.equal(result.stdout, 'true\n');
});

test('an empty change is false', (t) => {
  const s = withCode(t);

  const result = s.run([s.base, s.base]);
  assert.equal(result.status, 0, result.stderr);
  assert.equal(result.stdout, 'false\n');
});

test('an unknown SHA fails without a classification', (t) => {
  const s = withCode(t);

  const result = s.run([s.base, '0'.repeat(40)]);
  assert.notEqual(result.status, 0);
  assert.equal(result.stdout, '');
});

test('a merge base ignores what only the base side changed', (t) => {
  const s = withCode(t);
  s.git('checkout', '--quiet', '-b', 'feature');
  s.write('docs/feature.md');
  const feature = s.commit('feature docs');
  s.git('checkout', '--quiet', 'main');
  s.write('crates/other.rs', 'pub fn c() {}\n');
  s.write('README.md');
  const baseTip = s.commit('base code and docs');

  const result = s.run([baseTip, feature]);
  assert.equal(result.status, 0, result.stderr);
  assert.equal(result.stdout, 'true\n');
});

test('names with spaces and newlines parse from the NUL-delimited list', (t) => {
  const s = withCode(t);
  s.write('docs/name with space.md');
  s.write('docs/line\nbreak.md');
  const head = s.commit('odd names');

  const result = s.run([s.base, head]);
  assert.equal(result.status, 0, result.stderr);
  assert.equal(result.stdout, 'true\n');
});

test('a Git that prints a documentation path then fails never yields true', (t) => {
  const s = withCode(t);
  s.write('docs/guide.md');
  const head = s.commit('docs');
  const mergeBase = s.git('merge-base', s.base, head);

  const fake = join(s.root, 'fake-bin');
  mkdirSync(fake);
  const script = `#!/bin/sh
case "$1" in
  merge-base) printf '%s\\n' '${mergeBase}'; exit 0 ;;
  diff) printf 'docs/guide.md\\0'; exit 1 ;;
esac
exit 1
`;
  writeFileSync(join(fake, 'git'), script, { mode: 0o755 });

  const result = s.run([s.base, head], { PATH: fake });
  assert.notEqual(result.status, 0);
  assert.equal(result.stdout, '');
  // The merge base succeeded; the failure is the diff that printed a
  // documentation path first.
  assert.match(result.stderr, /git diff .* failed/);
});

test('a missing Git fails without a classification', (t) => {
  const s = withCode(t);
  const empty = join(s.root, 'empty-bin');
  mkdirSync(empty);

  const result = s.run([s.base, s.base], { PATH: empty });
  assert.notEqual(result.status, 0);
  assert.equal(result.stdout, '');
});

test('no arguments is a usage error, not a classification', (t) => {
  const s = sandbox();
  t.after(() => rmSync(s.root, { recursive: true, force: true }));

  const result = s.run([]);
  assert.notEqual(result.status, 0);
  assert.equal(result.stdout, '');
  assert.match(result.stderr, /usage/);
});

// The gate is the trusted side of the judgement: it must run the classifier the
// base commit carries, because a pull request may rewrite the classifier.

function withTrustedBase(t) {
  const s = withCode(t);
  s.write('tooling/ci/docs-only.mjs', CLASSIFIER);
  return { ...s, base: s.commit('base carries the classifier') };
}

test('the gate reports a pure-documentation change as true', (t) => {
  const s = withTrustedBase(t);
  s.write('README.md');
  s.write('docs/assets/architecture.svg', '<svg/>\n');
  const head = s.commit('docs');

  const result = s.runGate([s.base, head]);
  assert.equal(result.status, 0, result.stderr);
  assert.equal(result.stdout, 'true\n');
});

test('the gate runs the base classifier even when the head rewrites it', (t) => {
  const s = withTrustedBase(t);
  // A head classifier that always claims "pure docs", plus a real code change:
  // executing the head's copy would print true.
  s.write('tooling/ci/docs-only.mjs', '#!/usr/bin/env node\nconsole.log("true");\n');
  s.write('crates/lib.rs', 'pub fn b() {}\n');
  const head = s.commit('head rewrites the classifier and adds code');

  const result = s.runGate([s.base, head]);
  assert.equal(result.status, 0, result.stderr);
  assert.equal(result.stdout, 'false\n');
});

test('a base without the classifier fails closed', (t) => {
  const s = withCode(t);
  s.write('README.md');
  const head = s.commit('docs');

  const result = s.runGate([s.base, head]);
  assert.notEqual(result.status, 0);
  assert.equal(result.stdout, '');
  assert.match(result.stderr, /has no tooling\/ci\/docs-only\.mjs/);
});

test('a failing base classifier never yields true', (t) => {
  const s = withCode(t);
  s.write('tooling/ci/docs-only.mjs', '#!/usr/bin/env node\nprocess.exit(1);\n');
  const base = s.commit('base classifier fails');
  s.write('README.md');
  const head = s.commit('docs');

  const result = s.runGate([base, head]);
  assert.notEqual(result.status, 0);
  assert.equal(result.stdout, '');
  assert.match(result.stderr, /exited 1/);
});

test('a base classifier printing anything but true or false fails closed', (t) => {
  const s = withCode(t);
  s.write('tooling/ci/docs-only.mjs', '#!/usr/bin/env node\nconsole.log("maybe");\n');
  const base = s.commit('base classifier is not a classifier');
  s.write('README.md');
  const head = s.commit('docs');

  const result = s.runGate([base, head]);
  assert.notEqual(result.status, 0);
  assert.equal(result.stdout, '');
  assert.match(result.stderr, /unexpected result/);
});

test('a head commit the clone does not have fails closed', (t) => {
  const s = withTrustedBase(t);

  const result = s.runGate([s.base, '0'.repeat(40)]);
  assert.notEqual(result.status, 0);
  assert.equal(result.stdout, '');
  assert.match(result.stderr, /head commit .* is not in this clone/);
});

// Rollout fallback: while the base commit has no gate script, the docs-only
// job's workflow definition carries the same judgement itself. Both workflows
// embed the program; they must stay byte-identical and the shared text is run
// against real Git once, rather than once per copy.
const FALLBACK_START = '# >>> docs-only fallback';
const FALLBACK_END = '# <<< docs-only fallback';

function embeddedFallback(workflow) {
  const lines = readFileSync(join(HERE, '..', '..', '.github', 'workflows', workflow), 'utf8').split('\n');
  const start = lines.findIndex((line) => line.trim() === FALLBACK_START);
  assert.notEqual(start, -1, `${workflow}: fallback start marker missing`);
  const end = lines.findIndex((line, index) => index > start && line.trim() === FALLBACK_END);
  assert.notEqual(end, -1, `${workflow}: fallback end marker missing`);
  return `${lines.slice(start, end + 1).join('\n')}\n`;
}

test('the embedded workflow fallbacks are byte-identical', () => {
  // One program, two workflows: a divergence would make the two jobs judge the
  // same change differently, so equality is the property under test.
  assert.equal(embeddedFallback('ci.yml'), embeddedFallback('codeql.yml'));
});

test('the embedded fallback classifies with the same allowlist', (t) => {
  const s = sandbox();
  t.after(() => rmSync(s.root, { recursive: true, force: true }));
  const dir = mkdtempSync(join(tmpdir(), 'docs-only-fallback-'));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  const program = join(dir, 'fallback.sh');
  writeFileSync(program, embeddedFallback('ci.yml'));

  // The rollout state: code at the base, no gate script in it.
  s.write('crates/lib.rs', 'pub fn a() {}\n');
  const base = s.commit('base without the gate');

  const runFallback = (head, extraEnv = {}) =>
    // Absolute: the missing-Git case empties PATH, and bash must still start.
    spawnSync('/bin/bash', [program], {
      cwd: s.root,
      encoding: 'utf8',
      env: { ...process.env, ...GIT_ENV, BASE_SHA: base, HEAD_SHA: head, ...extraEnv },
    });
  const scenario = (files) => {
    // Each scenario is a commit on the same base, so its diff is only its files.
    s.git('checkout', '--quiet', '--force', base);
    for (const [path, body] of Object.entries(files)) s.write(path, body ?? 'body\n');
    return s.commit('scenario');
  };

  let result = runFallback(scenario({ 'README.md': undefined }));
  assert.equal(result.status, 0, result.stderr);
  assert.equal(result.stdout, 'true\n');

  // The root-README branch still accepts the other root README variants.
  result = runFallback(scenario({ 'README.zh-CN.md': undefined }));
  assert.equal(result.status, 0, result.stderr);
  assert.equal(result.stdout, 'true\n');

  result = runFallback(scenario({ 'README.md': undefined, 'crates/lib.rs': 'pub fn b() {}\n' }));
  assert.equal(result.status, 0, result.stderr);
  assert.equal(result.stdout, 'false\n');

  // The allowlist is the classifier's: a script below docs/ is code, a
  // .gitkeep below docs/ is documentation.
  result = runFallback(scenario({ 'docs/tool.mjs': undefined }));
  assert.equal(result.status, 0, result.stderr);
  assert.equal(result.stdout, 'false\n');

  result = runFallback(scenario({ 'docs/.gitkeep': '' }));
  assert.equal(result.status, 0, result.stderr);
  assert.equal(result.stdout, 'true\n');

  // Markdown outside the documentation trees is not documentation, so a head
  // that only edits a fixture, tooling or workflow Markdown file runs the jobs.
  // `README-fixtures/input.md` covers the root-README pattern reaching a nested
  // path, which a bare `README*.md` case pattern would accept.
  for (const path of [
    'crates/mindcore-runtime/tests/fixtures/answer.md',
    'tooling/guide.md',
    '.github/x.md',
    'README-fixtures/input.md',
  ]) {
    result = runFallback(scenario({ [path]: undefined }));
    assert.equal(result.status, 0, result.stderr);
    assert.equal(result.stdout, 'false\n');
  }

  // The root llms.txt and the reviewed visual assets are accepted by exact
  // path, while any other file under docs/assets/ or at the root is not.
  for (const path of [
    'llms.txt',
    'docs/assets/hero-en-light.svg',
    'docs/assets/hero-zh-dark.svg',
    'docs/assets/mind-concept.png',
  ]) {
    result = runFallback(scenario({ [path]: undefined }));
    assert.equal(result.status, 0, result.stderr);
    assert.equal(result.stdout, 'true\n');
  }

  for (const path of ['docs/assets/other.png', 'docs/assets/run.sh', 'foo.txt']) {
    result = runFallback(scenario({ [path]: undefined }));
    assert.equal(result.status, 0, result.stderr);
    assert.equal(result.stdout, 'false\n');
  }

  // A Git failure must not produce a verdict at all.
  result = runFallback('0'.repeat(40));
  assert.notEqual(result.status, 0);
  assert.equal(result.stdout, '');

  const empty = join(s.root, 'empty-bin');
  mkdirSync(empty);
  result = runFallback(s.git('rev-parse', 'HEAD'), { PATH: empty });
  assert.notEqual(result.status, 0);
  assert.equal(result.stdout, '');
});

// Lane flags: the same base-trusted classifier also emits the CI lane verdicts
// on top of `is-docs-only`. Every flag is fail-closed on an empty change.
function parseLanes(stdout) {
  const lanes = {};
  for (const line of stdout.trim().split('\n')) {
    const [key, value] = line.split('=');
    lanes[key] = value;
  }
  return lanes;
}

function lanesFor(t, files, { sameCommit = false } = {}) {
  const s = withCode(t);
  if (sameCommit) return s.run(['--lanes', s.base, s.base]);
  for (const path of files) s.write(path, path.endsWith('.rs') ? 'pub fn changed() {}\n' : 'body\n');
  const head = s.commit('scenario');
  return s.run(['--lanes', s.base, head]);
}

test('--lanes reports every lane false for a pure-documentation change', (t) => {
  const result = lanesFor(t, ['README.md', 'docs/guide.md']);
  assert.equal(result.status, 0, result.stderr);
  assert.deepEqual(parseLanes(result.stdout), {
    'is-docs-only': 'true',
    'run-lint': 'false',
    'run-tests': 'false',
    'run-nshm': 'false',
    'run-windows': 'false',
    'run-sqlx-check': 'false',
  });
});

test('--lanes skips the Rust lanes for a workflow/tooling-only change', (t) => {
  for (const files of [['tooling/ci/tool.mjs'], ['.github/workflows/release.yml']]) {
    const result = lanesFor(t, files);
    assert.equal(result.status, 0, result.stderr);
    assert.deepEqual(parseLanes(result.stdout), {
      'is-docs-only': 'false',
      'run-lint': 'false',
      'run-tests': 'false',
      'run-nshm': 'false',
      'run-windows': 'false',
      'run-sqlx-check': 'false',
    });
  }
});

test('--lanes runs nshm and windows when ci.yml changes', (t) => {
  const result = lanesFor(t, ['.github/workflows/ci.yml']);
  assert.equal(result.status, 0, result.stderr);
  const lanes = parseLanes(result.stdout);
  assert.equal(lanes['run-lint'], 'false');
  assert.equal(lanes['run-tests'], 'false');
  assert.equal(lanes['run-nshm'], 'true');
  assert.equal(lanes['run-windows'], 'true');
  assert.equal(lanes['run-sqlx-check'], 'false');
});

test('--lanes runs only the affected native lanes per trigger set', (t) => {
  const cli = parseLanes(lanesFor(t, ['crates/mindcore-cli/src/lib.rs']).stdout);
  assert.equal(cli['run-lint'], 'true');
  assert.equal(cli['run-tests'], 'true');
  assert.equal(cli['run-nshm'], 'false');
  assert.equal(cli['run-windows'], 'true');
  assert.equal(cli['run-sqlx-check'], 'true');

  const runtime = parseLanes(lanesFor(t, ['crates/mindcore-runtime/src/lib.rs']).stdout);
  assert.equal(runtime['run-nshm'], 'true');
  assert.equal(runtime['run-windows'], 'false');
  assert.equal(runtime['run-sqlx-check'], 'true');

  const fixture = parseLanes(lanesFor(t, ['fixtures/native-shell-consumer/nsh.json']).stdout);
  assert.equal(fixture['run-nshm'], 'true');
  assert.equal(fixture['run-windows'], 'false');
  assert.equal(fixture['run-sqlx-check'], 'false');

  const migration = parseLanes(lanesFor(t, ['crates/mindcore-sqlite/migrations/0001.sql']).stdout);
  assert.equal(migration['run-nshm'], 'true');
  assert.equal(migration['run-windows'], 'true');
  assert.equal(migration['run-sqlx-check'], 'true');

  const cargo = parseLanes(lanesFor(t, ['Cargo.toml']).stdout);
  assert.equal(cargo['run-nshm'], 'true');
  assert.equal(cargo['run-windows'], 'true');
  assert.equal(cargo['run-sqlx-check'], 'true');

  const nonDocs = parseLanes(lanesFor(t, ['docs/tool.mjs']).stdout);
  assert.equal(nonDocs['is-docs-only'], 'false');
  assert.equal(nonDocs['run-lint'], 'true');
  assert.equal(nonDocs['run-tests'], 'true');
  assert.equal(nonDocs['run-nshm'], 'false');
  assert.equal(nonDocs['run-windows'], 'false');
  assert.equal(nonDocs['run-sqlx-check'], 'false');
});

test('--lanes fails closed on an empty change', (t) => {
  const result = lanesFor(t, [], { sameCommit: true });
  assert.equal(result.status, 0, result.stderr);
  assert.deepEqual(parseLanes(result.stdout), {
    'is-docs-only': 'false',
    'run-lint': 'true',
    'run-tests': 'true',
    'run-nshm': 'true',
    'run-windows': 'true',
    'run-sqlx-check': 'true',
  });
});

test('the gate --lanes mode runs the base classifier and validates six flags', (t) => {
  const s = withTrustedBase(t);
  s.write('tooling/ci/tool.mjs');
  const head = s.commit('tooling change');
  const result = s.runGate(['--lanes', s.base, head]);
  assert.equal(result.status, 0, result.stderr);
  const lanes = parseLanes(result.stdout);
  assert.equal(Object.keys(lanes).length, 6);
  assert.equal(lanes['run-lint'], 'false');

  // A base without the classifier fails closed and prints nothing.
  const missing = withCode(t);
  missing.write('README.md');
  const missingHead = missing.commit('docs');
  const failed = missing.runGate(['--lanes', missing.base, missingHead]);
  assert.notEqual(failed.status, 0);
  assert.equal(failed.stdout, '');
});

test('the gate --lanes mode rejects a malformed classifier answer', (t) => {
  const s = withCode(t);
  s.write('tooling/ci/docs-only.mjs', '#!/usr/bin/env node\nconsole.log("is-docs-only=true");\n');
  const base = s.commit('base classifier prints one flag');
  s.write('README.md');
  const head = s.commit('docs');
  const result = s.runGate(['--lanes', base, head]);
  assert.notEqual(result.status, 0);
  assert.equal(result.stdout, '');
  assert.match(result.stderr, /unexpected lane result/);
});
