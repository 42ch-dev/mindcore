import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { cpSync, existsSync, mkdtempSync, mkdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import test, { after } from 'node:test';
import { fileURLToPath } from 'node:url';

import { baselineTag } from '../git/baseline.mjs';
import {
  checkManifests,
  isSemver,
  main,
  parseToml,
  publishesToCratesIo,
  PUBLISHABLE,
  selectSemverCrates,
  semverSkipReason,
} from './check.mjs';

const HERE = dirname(fileURLToPath(import.meta.url));

const workspace = (root, version = '0.2.0', extra = '') =>
  writeFileSync(
    join(root, 'Cargo.toml'),
    `[workspace]\n[workspace.package]\nversion = "${version}"\n${extra}`,
  );

const crateToml = (
  root,
  name,
  { publish = 'true', deps = '', devDeps = '', features = '', extra = '' } = {},
) => {
  const dir = join(root, 'crates', name);
  mkdirSync(dir, { recursive: true });
  const body = [
    `[package]\nname = "${name}"\nversion.workspace = true\npublish = ${publish}\n`,
    features && `[features]\n${features}\n`,
    `[dependencies]\n${deps}\n`,
    devDeps && `[dev-dependencies]\n${devDeps}\n`,
    extra,
  ]
    .filter(Boolean)
    .join('');
  writeFileSync(join(dir, 'Cargo.toml'), body);
};

// The internal edges the public crates ship: each entry lists the crates
// below it in publish order, and each pin carries the workspace version.
const PUBLIC_DEPS = {
  'mindcore-base': [],
  'mindcore-spi': ['mindcore-base'],
  'mindcore-embed': ['mindcore-spi'],
  'mindcore-judge': ['mindcore-spi'],
  'mindcore-sqlite': ['mindcore-base', 'mindcore-spi'],
  'mindcore-runtime': ['mindcore-base', 'mindcore-spi', 'mindcore-sqlite'],
  'mindcore-nshm': ['mindcore-base', 'mindcore-runtime'],
  'mindcore-embed-nshm': ['mindcore-spi', 'mindcore-embed', 'mindcore-nshm'],
  'mindcore-cli': ['mindcore-base', 'mindcore-runtime'],
};

// `publish = false`: never packaged for the registry, so the rules above do not
// reach them.
const PRIVATE_CRATES = ['mindcore-daemon', 'mindcore-reference', 'mindcore-consumer-tests'];

// The default HEAD version is a patch bump over the v0.1.0 baseline the API
// diff fixtures tag, so Strategy B runs the API diff instead of skipping it.
const cleanFixture = (root, version = '0.1.1') => {
  workspace(root, version);
  for (const name of PUBLISHABLE) {
    const deps = PUBLIC_DEPS[name]
      .map((dep) => `${dep} = { path = "../${dep}", version = "${version}" }\n`)
      .join('');
    crateToml(root, name, { deps });
  }
  for (const name of PRIVATE_CRATES) {
    crateToml(root, name, {
      publish: 'false',
      deps: 'mindcore-base = { path = "../mindcore-base" }\n',
    });
  }
};

const fixture = (fn) => {
  const root = mkdtempSync(join(tmpdir(), 'semver-check-'));
  scratch.push(root);
  fn(root);
  return root;
};

// Scratch dirs from fixture()/gitRepo() are removed even when a test fails.
const scratch = [];
after(() => {
  for (const dir of scratch.splice(0)) rmSync(dir, { recursive: true, force: true });
});

test('publishes the public crates in dependency order with mindcore-cli last', () => {
  assert.deepEqual(PUBLISHABLE, [
    'mindcore-base',
    'mindcore-spi',
    'mindcore-embed',
    'mindcore-judge',
    'mindcore-sqlite',
    'mindcore-runtime',
    'mindcore-nshm',
    'mindcore-embed-nshm',
    'mindcore-cli',
  ]);
});

test('isSemver accepts release, pre-release and build forms', () => {
  assert.ok(isSemver('0.1.0'));
  assert.ok(isSemver('1.2.3-rc.1'));
  assert.ok(isSemver('1.2.3+sha.abc'));
  assert.ok(!isSemver('0.1'));
  assert.ok(!isSemver('v1.2.3'));
  assert.ok(!isSemver('1.2.3-'));
  assert.ok(!isSemver('01.2.3'));
  assert.ok(!isSemver('1.2.3-01'));
});

test('accepts an unset publish and every value that still targets crates.io', () => {
  assert.ok(publishesToCratesIo(undefined), 'an unset publish means the default registry');
  for (const publish of ['true', '"crates-io"', '["crates-io"]', '[ "crates-io" ]']) {
    const root = fixture(cleanFixture);
    crateToml(root, 'mindcore-base', { publish });
    assert.deepEqual(checkManifests(root), [], `publish = ${publish} must be accepted`);
  }
});

test('rejects a publishable crate that lists another registry', () => {
  for (const publish of ['["other-registry"]', '["crates-io", "other-registry"]']) {
    const root = fixture(cleanFixture);
    crateToml(root, 'mindcore-base', { publish });
    assert.ok(
      checkManifests(root).some(
        (e) => e.includes('mindcore-base') && e.includes('other-registry'),
      ),
      `publish = ${publish} must be rejected`,
    );
  }
});

test('rejects each public crate that still has publish = false', () => {
  for (const name of PUBLISHABLE) {
    const root = fixture(cleanFixture);
    crateToml(root, name, { publish: 'false' });
    assert.ok(
      checkManifests(root).some((e) => e.includes(name) && e.includes('publish = false')),
      `${name} must be publishable`,
    );
  }
});

test('rejects an internal path dependency without version', () => {
  const root = fixture(cleanFixture);
  crateToml(root, 'mindcore-sqlite', {
    deps: 'mindcore-base = { path = "../mindcore-base" }\n',
  });
  assert.ok(
    checkManifests(root).some(
      (e) => e.includes('mindcore-sqlite') && e.includes('mindcore-base') && e.includes('version'),
    ),
  );
});

test('rejects a quoted dependency key without version', () => {
  const root = fixture(cleanFixture);
  crateToml(root, 'mindcore-sqlite', {
    deps: '"mindcore-base" = { path = "../mindcore-base" }\n',
  });
  assert.ok(
    checkManifests(root).some(
      (e) => e.includes('mindcore-sqlite') && e.includes('mindcore-base') && e.includes('version'),
    ),
  );
});

test('rejects a path dependency in [build-dependencies] without version', () => {
  const root = fixture(cleanFixture);
  crateToml(root, 'mindcore-base', {
    extra: '\n[build-dependencies]\ncodegen = { path = "../codegen" }\n',
  });
  assert.ok(
    checkManifests(root).some(
      (e) =>
        e.includes('mindcore-base') &&
        e.includes('build-dependencies') &&
        e.includes('codegen') &&
        e.includes('version'),
    ),
  );
});

test('checks target-specific dependency tables', () => {
  const root = fixture(cleanFixture);
  crateToml(root, 'mindcore-base', {
    extra: `\n[target.'cfg(unix)'.dependencies]\nfoo = { path = "../foo" }\n`,
  });
  assert.ok(
    checkManifests(root).some(
      (e) =>
        e.includes('mindcore-base') &&
        e.includes(`[target.'cfg(unix)'.dependencies]`) &&
        e.includes('foo') &&
        e.includes('version'),
    ),
  );
});

test('checks target-specific build-dependency tables', () => {
  const root = fixture(cleanFixture);
  crateToml(root, 'mindcore-base', {
    extra: `\n[target.'cfg(unix)'.build-dependencies]\nfoo = { path = "../foo" }\n`,
  });
  assert.ok(
    checkManifests(root).some(
      (e) =>
        e.includes('mindcore-base') &&
        e.includes(`[target.'cfg(unix)'.build-dependencies]`) &&
        e.includes('foo') &&
        e.includes('version'),
    ),
  );
});

test('resolves a workspace-inherited dependency against the root entry', () => {
  const root = fixture((r) => {
    workspace(r, '0.2.0', '\n[workspace.dependencies]\nfoo = { path = "crates/foo" }\n');
    for (const name of PUBLISHABLE) crateToml(r, name);
    crateToml(r, 'mindcore-base', { deps: 'foo = { workspace = true }\n' });
  });
  assert.ok(
    checkManifests(root).some(
      (e) => e.includes('mindcore-base') && e.includes('foo') && e.includes('version'),
    ),
  );
});

test('resolves a quoted key in [workspace.dependencies]', () => {
  // A quoted key is legal TOML; parseToml must unquote it to match the
  // member's `workspace = true` reference.
  const root = fixture((r) => {
    workspace(r, '0.2.0', '\n[workspace.dependencies]\n"foo" = { path = "crates/foo" }\n');
    for (const name of PUBLISHABLE) crateToml(r, name);
    crateToml(r, 'mindcore-base', { deps: 'foo = { workspace = true }\n' });
  });
  assert.ok(
    checkManifests(root).some(
      (e) => e.includes('mindcore-base') && e.includes('foo') && e.includes('version'),
    ),
  );
});

test('accepts a workspace-inherited dependency whose root entry pins a version', () => {
  const root = fixture((r) => {
    workspace(
      r,
      '0.2.0',
      '\n[workspace.dependencies]\nfoo = { path = "crates/foo", version = "0.2.0" }\n',
    );
    for (const name of PUBLISHABLE) crateToml(r, name);
    crateToml(r, 'mindcore-base', { deps: 'foo = { workspace = true }\n' });
  });
  assert.deepEqual(checkManifests(root), []);
});

test('leaves path-only dev-dependencies alone', () => {
  // cargo drops versionless dev-deps from the packaged manifest instead of
  // failing, so a version there would flag a legal tree.
  const root = fixture(cleanFixture);
  crateToml(root, 'mindcore-base', {
    extra: `\n[dev-dependencies]\nfoo = { path = "../foo" }\n\n[target.'cfg(unix)'.dev-dependencies]\nfoo = { path = "../foo" }\n`,
  });
  assert.deepEqual(checkManifests(root), []);
});

test('parseToml descends dotted headers into nested tables', () => {
  const toml = parseToml(`[target.'cfg(unix)'.dependencies]\nfoo = { path = "../foo" }\n`);
  // Quoted TOML keys are the same keys unquoted, so the parser drops the quotes.
  assert.deepEqual(toml.target['cfg(unix)'].dependencies.foo, '{ path = "../foo" }');
});

test('rejects the test-scoring feature on mindcore-spi', () => {
  const root = fixture(cleanFixture);
  crateToml(root, 'mindcore-spi', {
    deps: 'mindcore-base = { path = "../mindcore-base", version = "0.2.0" }\n',
    features: 'test-scoring = []\n',
  });
  assert.ok(
    checkManifests(root).some((e) => e.includes('mindcore-spi') && e.includes('test-scoring')),
  );
});

test('rejects a non-SemVer workspace version', () => {
  const root = fixture((r) => {
    workspace(r, '0.2');
    for (const name of PUBLISHABLE) crateToml(r, name);
  });
  assert.ok(checkManifests(root).some((e) => e.includes('SemVer')));
});

test('accepts a clean publishable workspace', () => {
  const root = fixture(cleanFixture);
  assert.deepEqual(checkManifests(root), []);
});

test('leaves a private crate unchecked, including its versionless path dependencies', () => {
  const root = fixture(cleanFixture);
  crateToml(root, 'mindcore-reference', {
    publish: 'false',
    deps: 'mindcore-spi = { path = "../mindcore-spi" }\n',
    extra: '\n[build-dependencies]\ncodegen = { path = "../codegen" }\n',
  });
  assert.deepEqual(checkManifests(root), []);
});

test('main skips the API diff when the fixture dir has no v* tag', () => {
  const root = fixture(cleanFixture);
  assert.equal(main(root), 0);
});

test('the API diff blocks off a tag commit only with --blocking', () => {
  gitRepo(({ root, git, commit }) => {
    cleanFixture(root);
    mkdirSync(join(root, 'tooling', 'semver'), { recursive: true });
    mkdirSync(join(root, 'tooling', 'git'), { recursive: true });
    cpSync(join(HERE, 'check.mjs'), join(root, 'tooling', 'semver', 'check.mjs'));
    cpSync(join(HERE, '..', 'git', 'baseline.mjs'), join(root, 'tooling', 'git', 'baseline.mjs'));

    // A fake cargo: the tool probe passes; the diff exits 100, a completed
    // check with violations.
    const bin = join(root, 'bin');
    mkdirSync(bin);
    writeFileSync(
      join(bin, 'cargo'),
      '#!/bin/sh\n[ "$1" = semver-checks ] && [ "$2" = --version ] && exit 0\nexit 100\n',
      { mode: 0o755 },
    );

    git('add', '--all');
    git('commit', '--quiet', '-m', 'release 0.1.0');
    git('tag', 'v0.1.0');
    commit('breaking change');

    const run = (...args) =>
      spawnSync(process.execPath, ['tooling/semver/check.mjs', ...args], {
        cwd: root,
        encoding: 'utf8',
        env: { ...process.env, PATH: `${bin}:${process.env.PATH}` },
      });

    // Off a tag commit the break is only a warning: the release PR's version
    // bump makes it releasable.
    assert.equal(run().status, 0);
    // The release workflow checks before tagging, so there it must fail.
    assert.equal(run('--blocking').status, 1);
  });
});

test('the API diff blocks on a release tag commit without --blocking', () => {
  gitRepo(({ root, git }) => {
    cleanFixture(root, '0.2.1');
    mkdirSync(join(root, 'tooling', 'semver'), { recursive: true });
    mkdirSync(join(root, 'tooling', 'git'), { recursive: true });
    cpSync(join(HERE, 'check.mjs'), join(root, 'tooling', 'semver', 'check.mjs'));
    cpSync(join(HERE, '..', 'git', 'baseline.mjs'), join(root, 'tooling', 'git', 'baseline.mjs'));

    // Same fake cargo: the tool probe passes, every diff exits 100.
    const bin = join(root, 'bin');
    mkdirSync(bin);
    writeFileSync(
      join(bin, 'cargo'),
      '#!/bin/sh\n[ "$1" = semver-checks ] && [ "$2" = --version ] && exit 0\nexit 100\n',
      { mode: 0o755 },
    );

    git('add', '--all');
    git('commit', '--quiet', '-m', 'release 0.2.0');
    git('tag', 'v0.2.0');
    git('commit', '--quiet', '--allow-empty', '-m', 'release 0.2.1');
    git('tag', 'v0.2.1');

    // HEAD is exactly v0.2.1: that tag is the release, so a break fails even
    // without --blocking. The baseline is the previous stable v0.2.0 and the
    // current version is a patch bump, so Strategy B runs the diff.
    const run = spawnSync(process.execPath, ['tooling/semver/check.mjs'], {
      cwd: root,
      encoding: 'utf8',
      env: { ...process.env, PATH: `${bin}:${process.env.PATH}` },
    });
    assert.equal(run.status, 1, run.stderr);
  });
});

test('--static checks the manifests and never runs the API diff', () => {
  gitRepo(({ root, git, commit }) => {
    cleanFixture(root);
    mkdirSync(join(root, 'tooling', 'semver'), { recursive: true });
    mkdirSync(join(root, 'tooling', 'git'), { recursive: true });
    cpSync(join(HERE, 'check.mjs'), join(root, 'tooling', 'semver', 'check.mjs'));
    cpSync(join(HERE, '..', 'git', 'baseline.mjs'), join(root, 'tooling', 'git', 'baseline.mjs'));

    // A baseline tag exists, so the default run would diff; this fake cargo
    // records every invocation so the test can prove none happened.
    const bin = join(root, 'bin');
    mkdirSync(bin);
    const log = join(root, 'cargo-args.log');
    writeFileSync(
      join(bin, 'cargo'),
      `#!/bin/sh\necho "$@" >> "${log}"\nexit 100\n`,
      { mode: 0o755 },
    );

    git('add', '--all');
    git('commit', '--quiet', '-m', 'release 0.1.0');
    git('tag', 'v0.1.0');
    commit('breaking change');

    const run = (...args) =>
      spawnSync(process.execPath, ['tooling/semver/check.mjs', ...args], {
        cwd: root,
        encoding: 'utf8',
        env: { ...process.env, PATH: `${bin}:${process.env.PATH}` },
      });

    assert.equal(run('--static').status, 0, run('--static').stderr);
    assert.equal(existsSync(log), false, 'the API diff must not run under --static');

    // A static violation still fails: --static drops the diff, not the rules.
    crateToml(root, 'mindcore-base', { publish: 'false' });
    assert.equal(run('--static').status, 1);

    // --blocking exists to make the diff decide the exit status, so pairing it
    // with --static is refused instead of quietly weakening the release gate.
    const both = run('--static', '--blocking');
    assert.equal(both.status, 1);
    assert.ok(both.stderr.includes('mutually exclusive'), both.stderr);
  });
});

test('a tool failure in the API diff fails even when non-blocking', () => {
  gitRepo(({ root, git, commit }) => {
    cleanFixture(root);
    mkdirSync(join(root, 'tooling', 'semver'), { recursive: true });
    mkdirSync(join(root, 'tooling', 'git'), { recursive: true });
    cpSync(join(HERE, 'check.mjs'), join(root, 'tooling', 'semver', 'check.mjs'));
    cpSync(join(HERE, '..', 'git', 'baseline.mjs'), join(root, 'tooling', 'git', 'baseline.mjs'));

    // The tool probe passes, then every diff exits 101 with a diagnostic that
    // matches none of the old text patterns — no diff ever ran, so
    // non-blocking must not wave it through as a warning.
    const bin = join(root, 'bin');
    mkdirSync(bin);
    writeFileSync(
      join(bin, 'cargo'),
      '#!/bin/sh\n[ "$1" = semver-checks ] && [ "$2" = --version ] && exit 0\necho "error: invalid lint table" >&2\nexit 101\n',
      { mode: 0o755 },
    );

    git('add', '--all');
    git('commit', '--quiet', '-m', 'release 0.1.0');
    git('tag', 'v0.1.0');
    commit('breaking change');

    const run = (...args) =>
      spawnSync(process.execPath, ['tooling/semver/check.mjs', ...args], {
        cwd: root,
        encoding: 'utf8',
        env: { ...process.env, PATH: `${bin}:${process.env.PATH}` },
      });

    assert.equal(run().status, 1);
    assert.equal(run('--blocking').status, 1);
  });
});


test('diffs the crates the baseline tag shipped and skips the names it did not publish', () => {
  gitRepo(({ root, git, commit }) => {
    // v0.1.0 shipped base, spi and sqlite, kept runtime private, and did not
    // have nshm at all: neither owes a compatible API. The runtime manifest
    // exercises the `publish = false` baseline branch; nshm the absent one.
    workspace(root);
    for (const name of ['mindcore-base', 'mindcore-spi', 'mindcore-sqlite']) {
      const deps = PUBLIC_DEPS[name]
        .map((dep) => `${dep} = { path = "../${dep}", version = "0.2.0" }\n`)
        .join('');
      crateToml(root, name, { deps });
    }
    crateToml(root, 'mindcore-runtime', { publish: 'false', deps: '' });
    mkdirSync(join(root, 'tooling', 'semver'), { recursive: true });
    mkdirSync(join(root, 'tooling', 'git'), { recursive: true });
    cpSync(join(HERE, 'check.mjs'), join(root, 'tooling', 'semver', 'check.mjs'));
    cpSync(join(HERE, '..', 'git', 'baseline.mjs'), join(root, 'tooling', 'git', 'baseline.mjs'));
    git('add', '--all');
    git('commit', '--quiet', '-m', 'release 0.1.0');
    git('tag', 'v0.1.0');
    // This head makes every public crate publishable.
    cleanFixture(root);
    commit('publish the runtime closure');

    const bin = join(root, 'bin');
    mkdirSync(bin);
    const log = join(root, 'cargo-args.log');
    writeFileSync(
      join(bin, 'cargo'),
      `#!/bin/sh\n[ "$1" = semver-checks ] && [ "$2" = --version ] && exit 0\necho "$@" >> "${log}"\nexit 100\n`,
      { mode: 0o755 },
    );

    const run = spawnSync(process.execPath, ['tooling/semver/check.mjs'], {
      cwd: root,
      encoding: 'utf8',
      env: { ...process.env, PATH: `${bin}:${process.env.PATH}` },
    });
    assert.equal(run.status, 0, run.stderr);

    const diffs = readFileSync(log, 'utf8');
    for (const name of ['mindcore-base', 'mindcore-spi', 'mindcore-sqlite']) {
      assert.ok(diffs.includes(`-p ${name}`), `${name} shipped at v0.1.0 and must be diffed`);
    }
    for (const name of ['mindcore-embed', 'mindcore-judge', 'mindcore-runtime', 'mindcore-nshm', 'mindcore-embed-nshm', 'mindcore-cli']) {
      assert.ok(!diffs.includes(`-p ${name}`), `${name} was not published at v0.1.0`);
      assert.ok(run.stdout.includes(`${name} was not published at v0.1.0`), run.stdout);
    }
  });
});

test('fails closed when the baseline manifest cannot be read', () => {
  gitRepo(({ root, git, commit }) => {
    cleanFixture(root);
    mkdirSync(join(root, 'tooling', 'semver'), { recursive: true });
    mkdirSync(join(root, 'tooling', 'git'), { recursive: true });
    cpSync(join(HERE, 'check.mjs'), join(root, 'tooling', 'semver', 'check.mjs'));
    cpSync(join(HERE, '..', 'git', 'baseline.mjs'), join(root, 'tooling', 'git', 'baseline.mjs'));
    git('add', '--all');
    git('commit', '--quiet', '-m', 'release 0.1.0');
    git('tag', 'v0.1.0');
    // The tag's tree still lists the manifest, but its blob is gone: `ls-tree`
    // answers, `git show` does not. A gate that cannot read its baseline must
    // fail rather than treat the crate as unpublished.
    const rev = spawnSync('git', ['rev-parse', 'v0.1.0:crates/mindcore-runtime/Cargo.toml'], {
      cwd: root,
      encoding: 'utf8',
    });
    assert.equal(rev.status, 0, rev.stderr);
    const manifest = rev.stdout.trim();
    rmSync(join(root, '.git', 'objects', manifest.slice(0, 2), manifest.slice(2)));
    commit('this head');

    const bin = join(root, 'bin');
    mkdirSync(bin);
    writeFileSync(
      join(bin, 'cargo'),
      '#!/bin/sh\n[ "$1" = semver-checks ] && [ "$2" = --version ] && exit 0\nexit 0\n',
      { mode: 0o755 },
    );

    const run = spawnSync(process.execPath, ['tooling/semver/check.mjs'], {
      cwd: root,
      encoding: 'utf8',
      env: { ...process.env, PATH: `${bin}:${process.env.PATH}` },
    });
    assert.equal(run.status, 1, run.stdout + run.stderr);
    assert.ok(run.stderr.includes('could not read'), run.stderr);
    assert.ok(!run.stdout.includes('was not published at v0.1.0'), run.stdout);
  });
});

function gitRepo(fn) {
  const root = mkdtempSync(join(tmpdir(), 'semver-check-'));
  scratch.push(root);
  const git = (...args) => {
    const result = spawnSync('git', ['-c', 'commit.gpgsign=false', ...args], { cwd: root, encoding: 'utf8' });
    assert.equal(result.status, 0, `git ${args.join(' ')}: ${result.stderr}`);
  };
  git('init', '--quiet', '--initial-branch', 'main');
  git('config', 'user.email', 'test@example.invalid');
  git('config', 'user.name', 'test');
  git('config', 'tag.gpgsign', 'false');
  const commit = (name) => {
    writeFileSync(join(root, name), name);
    git('add', name);
    git('commit', '--quiet', '-m', name);
  };
  fn({ root, git, commit });
  return root;
}

test('baselineTag is null without a v* tag or any git history', () => {
  // A directory that is not a repository at all answers "no baseline" too.
  assert.equal(baselineTag(fixture(cleanFixture)), null);
  gitRepo(({ root }) => assert.equal(baselineTag(root), null));
});

test('baselineTag is the previous stable tag on a tag commit and the newest stable tag elsewhere', () => {
  gitRepo(({ root, git, commit }) => {
    commit('one');
    assert.equal(baselineTag(root), null);
    git('tag', 'v0.1.0');
    // On the first release's own commit there is no predecessor to diff against.
    assert.equal(baselineTag(root), null);
    commit('two');
    assert.equal(baselineTag(root), 'v0.1.0');
    git('tag', 'v0.2.0');
    assert.equal(baselineTag(root), 'v0.1.0');
    commit('three');
    assert.equal(baselineTag(root), 'v0.2.0');
  });
});

test('baselineTag ignores a non-release tag between two releases', () => {
  gitRepo(({ root, git, commit }) => {
    commit('one');
    git('tag', 'v0.1.0');
    commit('two');
    git('tag', 'nightly-1');
    commit('three');
    git('tag', 'v0.2.0');
    // The non-release tag sits on the parent commit but is not a baseline.
    assert.equal(baselineTag(root), 'v0.1.0');
  });
});

test('baselineTag is null when only prerelease tags exist', () => {
  gitRepo(({ root, git, commit }) => {
    commit('one');
    git('tag', 'v0.1.0-rc.1');
    // A prerelease claims no registry version, so it is never a baseline.
    assert.equal(baselineTag(root), null);
    commit('two');
    git('tag', 'v0.1.0-rc.2');
    assert.equal(baselineTag(root), null);
  });
});

test('baselineTag prefers a stable tag over a newer prerelease', () => {
  gitRepo(({ root, git, commit }) => {
    commit('one');
    git('tag', 'v0.1.0');
    commit('two');
    git('tag', 'v0.2.0-rc.1');
    commit('three');
    git('tag', 'v0.2.0');
    // -v:refname puts v0.2.0-rc.1 first, but the rc is not a stable baseline.
    assert.equal(baselineTag(root), 'v0.1.0');
    commit('four');
    assert.equal(baselineTag(root), 'v0.2.0');
  });
});

test('baselineTag ignores a short alias tag that version sort ranks first', () => {
  gitRepo(({ root, git, commit }) => {
    commit('one');
    git('tag', 'v1.9.0');
    commit('two');
    // `v2` is a moving alias, not a release; only a full vX.Y.Z is a baseline.
    git('tag', 'v2');
    assert.equal(baselineTag(root), 'v1.9.0');
  });
});

test('baselineTag skips an alias tag on the parent of a release commit', () => {
  gitRepo(({ root, git, commit }) => {
    commit('one');
    git('tag', 'v1.9.0');
    commit('two');
    git('tag', 'v2');
    commit('three');
    git('tag', 'v2.0.0');
    // HEAD is the v2.0.0 release; the alias on its parent must not be the
    // predecessor the API diff compares against.
    assert.equal(baselineTag(root), 'v1.9.0');
  });
});

// --- Strategy B: breaking-bump skip and fail-closed changed-crate selection ---

const MEMBERS = [...PUBLISHABLE, ...PRIVATE_CRATES];

function workspaceWithMembers(root, version) {
  writeFileSync(
    join(root, 'Cargo.toml'),
    `[workspace]\nmembers = [\n${MEMBERS.map((name) => `  "crates/${name}",`).join('\n')}\n]\n[workspace.package]\nversion = "${version}"\n`,
  );
}

function memberLock(version, serde = '1.0.0') {
  const blocks = MEMBERS.map(
    (name) => `[[package]]\nname = "${name}"\nversion = "${version}"\n`,
  );
  blocks.push(`[[package]]\nname = "serde"\nversion = "${serde}"\n`);
  return `# This file is automatically @generated by Cargo.\nversion = 4\n\n${blocks.join('\n')}`;
}

function writeReleaseTree(root, version, serde = '1.0.0') {
  workspaceWithMembers(root, version);
  for (const name of PUBLISHABLE) {
    const deps = PUBLIC_DEPS[name]
      .map((dep) => `${dep} = { path = "../${dep}", version = "${version}" }\n`)
      .join('');
    crateToml(root, name, { deps });
  }
  for (const name of PRIVATE_CRATES) {
    crateToml(root, name, {
      publish: 'false',
      deps: 'mindcore-base = { path = "../mindcore-base" }\n',
    });
  }
  writeFileSync(join(root, 'Cargo.lock'), memberLock(version, serde));
  writeFileSync(join(root, 'CHANGELOG.md'), '# Changelog\n');
}

function releaseRepo({ tag = 'v0.2.0', version = '0.2.0' } = {}, fn) {
  gitRepo(({ root, git, commit }) => {
    writeReleaseTree(root, version);
    mkdirSync(join(root, 'tooling', 'semver'), { recursive: true });
    mkdirSync(join(root, 'tooling', 'git'), { recursive: true });
    cpSync(join(HERE, 'check.mjs'), join(root, 'tooling', 'semver', 'check.mjs'));
    cpSync(join(HERE, '..', 'git', 'baseline.mjs'), join(root, 'tooling', 'git', 'baseline.mjs'));
    git('add', '--all');
    git('commit', '--quiet', '-m', `release ${tag}`);
    git('tag', tag);
    fn({ root, git, commit });
  });
}

function writeSource(root, crate, body = 'pub fn changed() {}\n') {
  const dir = join(root, 'crates', crate, 'src');
  mkdirSync(dir, { recursive: true });
  writeFileSync(join(dir, 'lib.rs'), body);
}

function fakeCargo(root) {
  const bin = join(root, 'bin');
  mkdirSync(bin, { recursive: true });
  const log = join(root, 'cargo-args.log');
  writeFileSync(
    join(bin, 'cargo'),
    `#!/bin/sh\nif [ "$1" = semver-checks ] && [ "$2" = --version ]; then exit 0; fi\necho "$@" >> "${log}"\nexit 100\n`,
    { mode: 0o755 },
  );
  return { bin, log };
}

function runCheck(root, bin, ...args) {
  return spawnSync(process.execPath, ['tooling/semver/check.mjs', ...args], {
    cwd: root,
    encoding: 'utf8',
    env: { ...process.env, PATH: `${bin}:${process.env.PATH}` },
  });
}

test('semverSkipReason skips only breaking-permitted bumps', () => {
  assert.ok(semverSkipReason('0.2.0', 'v0.1.0'));
  assert.ok(semverSkipReason('0.7.0-rc.1', 'v0.6.1'));
  assert.ok(semverSkipReason('1.0.0', 'v0.9.0'));
  assert.equal(semverSkipReason('0.1.1', 'v0.1.0'), null);
  assert.equal(semverSkipReason('1.2.1', 'v1.2.0'), null);
  assert.equal(semverSkipReason('1.3.0', 'v1.2.0'), null);
  assert.equal(semverSkipReason('not-a-version', 'v0.1.0'), null);
  assert.equal(semverSkipReason('0.2.0', 'nightly'), null);
});

test('Strategy B skips the API diff on a 0.x minor bump and keeps --static', () => {
  releaseRepo({ tag: 'v0.1.0', version: '0.1.0' }, ({ root, git }) => {
    writeReleaseTree(root, '0.2.0');
    writeSource(root, 'mindcore-cli');
    git('add', '--all');
    git('commit', '--quiet', '-m', 'breaking 0.2.0');
    const { bin, log } = fakeCargo(root);
    const run = runCheck(root, bin);
    assert.equal(run.status, 0, run.stderr);
    assert.match(run.stdout, /0\.x minor bump/);
    assert.equal(existsSync(log), false, 'no cargo semver-checks run on a 0.x minor bump');
    // The static rules still run: a publishable crate set to private fails.
    crateToml(root, 'mindcore-base', { publish: 'false' });
    assert.equal(runCheck(root, bin, '--static').status, 1);
  });
});

test('Strategy B skips the API diff on a major bump', () => {
  releaseRepo({ tag: 'v0.1.0', version: '0.1.0' }, ({ root, git }) => {
    writeReleaseTree(root, '1.0.0');
    writeSource(root, 'mindcore-cli');
    git('add', '--all');
    git('commit', '--quiet', '-m', 'breaking 1.0.0');
    const { bin, log } = fakeCargo(root);
    const run = runCheck(root, bin);
    assert.equal(run.status, 0, run.stderr);
    assert.match(run.stdout, /major bump/);
    assert.equal(existsSync(log), false, 'no cargo semver-checks run on a major bump');
  });
});

test('a patch bump checks only the changed crate and its dependents', () => {
  releaseRepo({}, ({ root, git }) => {
    writeReleaseTree(root, '0.2.1');
    writeSource(root, 'mindcore-cli');
    git('add', '--all');
    git('commit', '--quiet', '-m', 'cli fix');
    const { bin, log } = fakeCargo(root);
    const run = runCheck(root, bin);
    assert.equal(run.status, 0, run.stderr);
    const diffs = readFileSync(log, 'utf8');
    assert.match(diffs, /check-release -p mindcore-cli --baseline-rev v0\.2\.0/);
    assert.doesNotMatch(diffs, /-p mindcore-base/);
    assert.equal(diffs.trim().split('\n').length, 1, diffs);
  });
});

test('a changed shared base selects every publishable crate', () => {
  releaseRepo({}, ({ root, git }) => {
    writeReleaseTree(root, '0.2.1');
    writeSource(root, 'mindcore-base');
    git('add', '--all');
    git('commit', '--quiet', '-m', 'base change');
    const { bin, log } = fakeCargo(root);
    const run = runCheck(root, bin);
    assert.equal(run.status, 0, run.stderr);
    const diffs = readFileSync(log, 'utf8');
    for (const name of PUBLISHABLE) assert.ok(diffs.includes(`-p ${name}`), name);
  });
});

test('a release version bump and docs change select no crate', () => {
  releaseRepo({}, ({ root, git }) => {
    writeReleaseTree(root, '0.2.1');
    writeFileSync(join(root, 'CHANGELOG.md'), '# Changelog\n\n## [0.2.1]\n');
    git('add', '--all');
    git('commit', '--quiet', '-m', 'release 0.2.1');
    const { bin, log } = fakeCargo(root);
    const run = runCheck(root, bin);
    assert.equal(run.status, 0, run.stderr);
    assert.match(run.stdout, /no publishable crate changed/);
    assert.equal(existsSync(log), false);
    assert.deepEqual(selectSemverCrates(root, 'v0.2.0'), []);
  });
});

test('an external lockfile change selects every publishable crate', () => {
  releaseRepo({}, ({ root, git }) => {
    writeReleaseTree(root, '0.2.1');
    writeFileSync(join(root, 'Cargo.lock'), memberLock('0.2.1', '1.0.1'));
    git('add', '--all');
    git('commit', '--quiet', '-m', 'dependency bump');
    assert.deepEqual(selectSemverCrates(root, 'v0.2.0'), PUBLISHABLE);
  });
});

test('selectSemverCrates fails closed on an unreadable baseline or an empty change', () => {
  releaseRepo({}, ({ root }) => {
    assert.deepEqual(selectSemverCrates(root, 'v9.9.9'), PUBLISHABLE);
    assert.deepEqual(selectSemverCrates(root, 'v0.2.0'), PUBLISHABLE);
  });
});

test('--crate restricts the API diff to the named publishable crate', () => {
  releaseRepo({}, ({ root, git }) => {
    writeReleaseTree(root, '0.2.1');
    writeSource(root, 'mindcore-base');
    git('add', '--all');
    git('commit', '--quiet', '-m', 'base change');
    const { bin, log } = fakeCargo(root);
    const run = runCheck(root, bin, '--blocking', '--crate', 'mindcore-spi');
    assert.equal(run.status, 1);
    const diffs = readFileSync(log, 'utf8');
    assert.match(diffs, /-p mindcore-spi /);
    assert.doesNotMatch(diffs, /-p mindcore-base/);
    assert.equal(diffs.trim().split('\n').length, 1);
    const unknown = runCheck(root, bin, '--blocking', '--crate', 'mindcore-nope');
    assert.equal(unknown.status, 1);
    assert.match(unknown.stderr, /unknown publishable crate/);
  });
});

test('--list-crates prints the changed-crate plan and [] on a minor bump', () => {
  releaseRepo({}, ({ root, git }) => {
    writeReleaseTree(root, '0.2.1');
    writeSource(root, 'mindcore-cli');
    git('add', '--all');
    git('commit', '--quiet', '-m', 'cli change');
    const { bin } = fakeCargo(root);
    const listed = runCheck(root, bin, '--list-crates');
    assert.equal(listed.status, 0, listed.stderr);
    assert.deepEqual(JSON.parse(listed.stdout), ['mindcore-cli']);
    writeReleaseTree(root, '0.3.0');
    git('add', '--all');
    git('commit', '--quiet', '-m', 'minor bump');
    const skipped = runCheck(root, bin, '--list-crates');
    assert.equal(skipped.status, 0, skipped.stderr);
    assert.deepEqual(JSON.parse(skipped.stdout), []);
  });
});

test('the CLI refuses contradictory gate flags', () => {
  releaseRepo({}, ({ root }) => {
    const { bin } = fakeCargo(root);
    assert.equal(runCheck(root, bin, '--static', '--crate', 'mindcore-cli').status, 1);
    assert.equal(runCheck(root, bin, '--static', '--list-crates').status, 1);
    assert.equal(runCheck(root, bin, '--list-crates', '--crate', 'mindcore-cli').status, 1);
    assert.equal(runCheck(root, bin, '--crate').status, 1);
  });
});
