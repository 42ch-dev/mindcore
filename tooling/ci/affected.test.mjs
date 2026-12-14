// The selector is exercised through its pure entry point with `cargo metadata`
// shapes from a synthetic workspace and a stand-in for `cargo tree`; the real
// Cargo resolver, Git and the workflow are asserted from the checked-in files.
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import test from 'node:test';
import { classify, isGlobalTrigger, validateSelection } from './affected.mjs';

const HERE = dirname(fileURLToPath(import.meta.url));
const ROOT = join(HERE, '..', '..');
const ROOT_DIR = '/workspace';

// Build a `cargo metadata` document whose members live at crates/<name>. A dep
// with `active: false` is declared with a path but absent from the resolve
// graph, like an inactive optional dependency.
function workspace(specs, rootDir = ROOT_DIR) {
  const directory = (name) => `${rootDir}/crates/${name}`;
  const packages = specs.map((spec) => ({
    id: `path+file://${directory(spec.name)}#0.1.0`,
    name: spec.name,
    manifest_path: `${directory(spec.name)}/Cargo.toml`,
    dependencies: (spec.deps ?? []).map((dep) => ({
      name: dep.name,
      kind: dep.kind ?? null,
      optional: dep.optional ?? false,
      features: dep.features ?? [],
      path: directory(dep.name),
      target: null,
    })),
    targets: spec.targets ?? [{ kind: ['lib'], 'required-features': [] }],
  }));
  const packagesByName = new Map(packages.map((pkg) => [pkg.name, pkg]));
  const nodes = specs.map((spec) => ({
    id: packagesByName.get(spec.name).id,
    deps: (spec.deps ?? [])
      .filter((dep) => dep.active !== false)
      .map((dep) => ({
        pkg: packagesByName.get(dep.name).id,
        dep_kinds: [{ kind: dep.kind ?? null, target: null }],
      })),
  }));
  return { packages, resolve: { nodes }, workspace_members: packages.map((pkg) => pkg.id) };
}

// `cargo tree -f "{p}|{f}"` output for exactly the named members.
function treeFrom(featuresByName) {
  return (names) => {
    const chosen = names === null ? null : new Set(names);
    return [...featuresByName]
      .filter(([name]) => chosen === null || chosen.has(name))
      .map(([name, features]) => `${name}|${features.join(' ')}`)
      .join('\n');
  };
}

function select(specs, paths, { event = 'pull_request', tree } = {}) {
  const metadata = workspace(specs);
  const features = new Map(specs.map((spec) => [spec.name, []]));
  return classify({
    event,
    paths,
    metadata,
    rootDir: ROOT_DIR,
    tree: tree ?? treeFrom(features),
  }).args;
}

// A job's steps start at a six-space `- name:` or `- uses:`; splitting there
// keeps each step's keys and body together without parsing the YAML.
const STEP_START = /(?=^ {6}- (?:name|uses):)/m;

// The nextest install is needed only by the nextest commands, so its own step
// must be gated to the events that run them.
function nextestInstallIsGated(job) {
  const step = job.split(STEP_START).find((block) => block.includes('nextest@0.9.152'));
  const guard = step?.match(/^ {8}if: .*$/m);
  return Boolean(guard && guard[0].includes('pull_request') && guard[0].includes('merge_group'));
}

const leafAndOther = [{ name: 'leaf' }, { name: 'other' }];

test('a leaf-crate change selects only that crate', () => {
  assert.equal(select(leafAndOther, ['crates/leaf/src/lib.rs']), '-p leaf');
});

test('a change to a shared base selects the whole workspace', () => {
  const specs = [
    { name: 'base' },
    { name: 'mid', deps: [{ name: 'base' }] },
    { name: 'top', deps: [{ name: 'mid' }] },
  ];
  assert.equal(select(specs, ['crates/base/src/lib.rs']), '--workspace');
});

test('a selected package pulls its workspace dev-dependency closure in', () => {
  // mindcore-consumer-tests dev-depends on mindcore-runtime: narrowing must
  // include runtime and runtime's own consumers, not the consumer alone.
  const specs = [
    { name: 'runtime' },
    { name: 'consumer-tests', deps: [{ name: 'runtime', kind: 'dev' }] },
    { name: 'other' },
  ];
  assert.equal(
    select(specs, ['crates/consumer-tests/tests/consumer_mvp.rs']),
    '-p consumer-tests -p runtime',
  );
});

test('dev-dependencies of a selected package are included recursively', () => {
  // daemon dev-depends on knowledge and spi; knowledge normally depends on spi.
  const specs = [
    { name: 'spi' },
    { name: 'knowledge', deps: [{ name: 'spi' }] },
    {
      name: 'daemon',
      deps: [
        { name: 'knowledge', kind: 'dev' },
        { name: 'spi', kind: 'dev' },
      ],
    },
    { name: 'other' },
  ];
  assert.equal(
    select(specs, ['crates/daemon/src/lib.rs']),
    '-p daemon -p knowledge -p spi',
  );
});

test('a build-dependency consumer is selected', () => {
  const specs = [
    { name: 'tool' },
    { name: 'consumer', deps: [{ name: 'tool', kind: 'build' }] },
    { name: 'other' },
  ];
  assert.equal(select(specs, ['crates/tool/src/lib.rs']), '-p consumer -p tool');
});

test('an inactive optional path dependency still selects its consumer', () => {
  const specs = [
    { name: 'dep' },
    { name: 'consumer', deps: [{ name: 'dep', optional: true, active: false }] },
    { name: 'other' },
  ];
  assert.equal(select(specs, ['crates/dep/src/lib.rs']), '-p consumer -p dep');
});

test('a change touching two package roots selects both owners', () => {
  const specs = [{ name: 'a' }, { name: 'b' }, { name: 'c' }];
  assert.equal(select(specs, ['crates/a/src/lib.rs', 'crates/b/src/lib.rs']), '-p a -p b');
});

test('a member root is a path prefix, not a string prefix', () => {
  const specs = [{ name: 'foo' }, { name: 'foo-bar' }];
  assert.equal(select(specs, ['crates/foo-bar/src/lib.rs']), '-p foo-bar');
});

test('a real cross-package move reports both the old and new owner', (t) => {
  const root = mkdtempSync(join(tmpdir(), 'affected-rename-'));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  const env = {
    ...process.env,
    GIT_CONFIG_GLOBAL: '/dev/null',
    GIT_CONFIG_SYSTEM: '/dev/null',
    GIT_CONFIG_NOSYSTEM: '1',
    GIT_AUTHOR_NAME: 'test',
    GIT_AUTHOR_EMAIL: 'test@example.invalid',
    GIT_COMMITTER_NAME: 'test',
    GIT_COMMITTER_EMAIL: 'test@example.invalid',
  };
  const git = (...args) => {
    const result = spawnSync('git', args, { cwd: root, encoding: 'utf8', env });
    assert.equal(result.status, 0, `git ${args.join(' ')}: ${result.stderr}`);
    return result.stdout.trim();
  };
  git('init', '--quiet', '--initial-branch', 'main');
  git('config', 'commit.gpgsign', 'false');
  mkdirSync(join(root, 'crates/a/src'), { recursive: true });
  mkdirSync(join(root, 'crates/b/src'), { recursive: true });
  writeFileSync(join(root, 'crates/a/src/lib.rs'), 'pub fn moved() {}\n');
  writeFileSync(join(root, 'crates/b/src/lib.rs'), 'pub fn b() {}\n');
  git('add', '--all');
  git('commit', '--quiet', '-m', 'base');
  const base = git('rev-parse', 'HEAD');
  git('mv', 'crates/a/src/lib.rs', 'crates/b/src/moved.rs');
  git('commit', '--quiet', '-m', 'move across crates');
  const head = git('rev-parse', 'HEAD');
  const result = spawnSync(
    process.execPath,
    [
      '--input-type=module',
      '-e',
      `import { changedPaths } from ${JSON.stringify(pathToFileURL(join(HERE, 'affected.mjs')).href)}; console.log(JSON.stringify(changedPaths(process.argv[1], process.argv[2])))`,
      base,
      head,
    ],
    { cwd: root, encoding: 'utf8', env },
  );
  assert.equal(result.status, 0, result.stderr);
  assert.deepEqual(JSON.parse(result.stdout), ['crates/a/src/lib.rs', 'crates/b/src/moved.rs']);
});

test('global paths always select the whole workspace', () => {
  const global = [
    'Cargo.toml',
    'Cargo.lock',
    '.cargo/config.toml',
    '.sqlx/query-abc.json',
    '.config/nextest.toml',
    '.github/workflows/ci.yml',
    'tooling/ci/affected.mjs',
    'bindings/node/index.js',
    'docs/guide.md',
    '.agents/specs/thing.md',
    'rust-toolchain.toml',
    'clippy.toml',
  ];
  for (const path of global) {
    assert.equal(select(leafAndOther, ['crates/leaf/src/lib.rs', path]), '--workspace', path);
  }
  // A crate's own manifest is inside its member root, so it is not global.
  assert.equal(isGlobalTrigger('crates/leaf/Cargo.toml'), false);
});

test('an empty, unreadable or unowned change selects the whole workspace', () => {
  assert.equal(select(leafAndOther, []), '--workspace');
  assert.equal(select(leafAndOther, ['README.md']), '--workspace');
  assert.equal(select(leafAndOther, ['crates/unknown/src/lib.rs']), '--workspace');
  const metadata = workspace(leafAndOther);
  assert.equal(
    classify({ event: 'pull_request', paths: ['crates/leaf/src/lib.rs'], metadata: {}, tree: () => '' })
      .args,
    '--workspace',
  );
});

test('only a pull request or merge queue may narrow the run', () => {
  const metadata = workspace(leafAndOther);
  const tree = treeFrom(new Map(leafAndOther.map((spec) => [spec.name, []])));
  for (const event of ['push', 'schedule', 'workflow_dispatch', undefined, '']) {
    const { args } = classify({
      event,
      paths: ['crates/leaf/src/lib.rs'],
      metadata,
      rootDir: ROOT_DIR,
      tree,
    });
    assert.equal(args, '--workspace', String(event));
  }
  const { args } = classify({
    event: 'merge_group',
    paths: ['crates/leaf/src/lib.rs'],
    metadata,
    rootDir: ROOT_DIR,
    tree,
  });
  assert.equal(args, '-p leaf');
});

test('the selection is deterministic and valid', () => {
  const specs = [{ name: 'a' }, { name: 'b' }, { name: 'c' }];
  const forward = select(specs, ['crates/a/src/lib.rs', 'crates/c/src/lib.rs']);
  assert.equal(forward, '-p a -p c');
  assert.equal(validateSelection('--workspace'), true);
  assert.equal(validateSelection('-p mindcore-spi -p mindcore-sqlite'), true);
  assert.equal(validateSelection('--workspace -p a'), false);
  assert.equal(validateSelection('-p  a'), false);
  assert.equal(validateSelection('junk'), false);
});

test('a feature activated by another workspace member pulls that member in', () => {
  const specs = [
    { name: 'lib' },
    { name: 'tool', deps: [{ name: 'lib' }] },
    { name: 'activator', deps: [{ name: 'lib', features: ['gated'] }] },
    { name: 'other' },
  ];
  const tree = (names) => {
    const chosen = new Set(names ?? ['lib', 'tool', 'activator']);
    chosen.add('lib');
    // The full workspace activates gated through activator. A subset that does
    // not include activator must lose it, then repair by adding that member.
    const gated = names === null || chosen.has('activator');
    return [...chosen]
      .sort()
      .map((name) => `${name}|${name === 'lib' && gated ? 'gated implied' : ''}`)
      .join('\n');
  };
  assert.equal(
    select(specs, ['crates/tool/src/lib.rs'], { tree }),
    '-p activator -p tool',
  );
});

test('a workspace dependency member losing a feature fails closed', () => {
  const specs = [
    { name: 'dep' },
    { name: 'consumer', deps: [{ name: 'dep' }] },
    { name: 'other' },
  ];
  const tree = (names) => {
    const chosen = new Set(names ?? ['dep', 'consumer', 'other']);
    chosen.add('dep');
    const full = names === null;
    return [...chosen]
      .sort()
      .map((name) => `${name}|${name === 'dep' && full ? 'gated' : ''}`)
      .join('\n');
  };
  assert.equal(select(specs, ['crates/consumer/src/lib.rs'], { tree }), '--workspace');
});

test('a feature mismatch without a workspace activator selects the whole workspace', () => {
  const specs = [
    { name: 'lib' },
    { name: 'tool', deps: [{ name: 'lib' }] },
    { name: 'activator', deps: [{ name: 'lib' }] },
  ];
  const tree = (names) => {
    const chosen = new Set(names ?? ['lib', 'tool', 'activator']);
    if (chosen.has('tool')) chosen.add('lib');
    const full = names === null;
    return [...chosen]
      .sort()
      .map((name) => `${name}|${name === 'tool' && full ? 'gated' : ''}`)
      .join('\n');
  };
  assert.equal(select(specs, ['crates/tool/src/lib.rs'], { tree }), '--workspace');
});

test('a deduplicated tree marker is not a feature', () => {
  const specs = [{ name: 'lib' }, { name: 'tool', deps: [{ name: 'lib' }] }, { name: 'other' }];
  const tree = (names) => {
    const chosen = new Set(names ?? ['lib', 'tool', 'other']);
    return [...chosen].sort().map((name) => `${name}|${name === 'lib' ? '(*) gated' : ''}`).join('\n');
  };
  assert.equal(select(specs, ['crates/lib/src/lib.rs'], { tree }), '-p lib -p tool');
});

test('an unmet required-features target selects the whole workspace', () => {
  const specs = [
    { name: 'lib', targets: [{ kind: ['test'], 'required-features': ['gated'] }] },
    { name: 'tool', deps: [{ name: 'lib' }] },
    { name: 'other' },
  ];
  assert.equal(select(specs, ['crates/lib/src/lib.rs']), '--workspace');
});

test('a feature-tree failure selects the whole workspace', () => {
  const tree = () => {
    throw new Error('cargo tree failed');
  };
  assert.equal(select(leafAndOther, ['crates/leaf/src/lib.rs'], { tree }), '--workspace');
});

test('the nextest ci profile keeps native semantics and bounds a hung test', () => {
  const config = readFileSync(join(ROOT, '.config/nextest.toml'), 'utf8');
  assert.match(
    config,
    /nextest-version\s*=\s*\{\s*required\s*=\s*"0\.9\.150",\s*recommended\s*=\s*"0\.9\.152"\s*\}/,
  );
  assert.match(config, /\[profile\.ci\]/);
  assert.match(config, /fail-fast\s*=\s*false/);
  assert.match(config, /retries\s*=\s*0/);
  assert.match(
    config,
    /slow-timeout\s*=\s*\{\s*period\s*=\s*"180s",\s*terminate-after\s*=\s*2,\s*grace-period\s*=\s*"10s"\s*\}/,
  );
  assert.match(config, /\[profile\.ci\.junit\]/);
  assert.match(config, /path\s*=\s*"junit\.xml"/);
  // A default-filter would change which tests run independently of selection.
  assert.doesNotMatch(config, /default-filter/);
});

test('the tests lane selects from the base copy and keeps main native', () => {
  const workflow = readFileSync(join(ROOT, '.github/workflows/ci.yml'), 'utf8');
  const start = workflow.indexOf('\n  tests:');
  const end = workflow.indexOf('\n  rust:');
  assert.ok(start > 0 && end > start, 'tests job found');
  const job = workflow.slice(start, end);

  // The clone must carry the merge base and the base's own classifier.
  assert.match(job, /fetch-depth: 0/);
  // nextest is installed at the profile's required version and only where the
  // nextest commands run; main's native lane must not depend on that install.
  // The event guard must belong to the install step itself, not to another
  // step, so the label, comments, key order and pinned SHA stay ignored.
  assert.ok(nextestInstallIsGated(job), 'the nextest install step is gated');
  const ungated = job
    .split(STEP_START)
    .map((block) => (block.includes('nextest@0.9.152') ? block.replace(/^ {8}if: .*\n/m, '') : block))
    .join('');
  assert.equal(nextestInstallIsGated(ungated), false);

  // Trusted classifier: base-commit copy, validated output, no eval, and a
  // --workspace fallback for every failure.
  assert.ok(job.includes('git show "${BASE_SHA}:tooling/ci/affected.mjs"'));
  assert.ok(job.includes('selection=--workspace'));
  assert.ok(job.includes('^-p\\ [A-Za-z0-9_-]{1,64}'));
  assert.doesNotMatch(job, /\beval\b/);
  assert.match(
    job,
    /- name: Select affected packages\n\s+id: affected\n\s+if: github\.event_name == 'pull_request' \|\| github\.event_name == 'merge_group'/,
  );
  // Preparation creates the two-parent merge commit that the checkout and
  // selector share; a missing or invalid preparation falls back to --workspace.
  assert.ok(job.includes('steps.prepare-merge.outputs.sha'));
  assert.ok(job.includes('git merge-tree --write-tree'));
  assert.ok(!job.includes('github.event.pull_request.merge_commit_sha'));

  // Pull requests and merge queues run nextest (process-per-test) plus the
  // selected packages' doctests, which nextest cannot run.
  assert.match(
    job,
    /cargo nextest run --locked "\$\{cargo_args\[@\]\}" "\$\{run_args\[@\]\}"/,
  );
  assert.match(job, /run_args=\(--profile ci --no-fail-fast "\$empty" --partition "slice:\$partition"\)/);
  assert.match(job, /cargo test --locked --doc "\$\{cargo_args\[@\]\}"/);
  // A failed nextest run must still report doctests; a failed setup or
  // selection has no selection to report and must not run them. Doctests also
  // run in one leg only, so the two halves never execute them twice.
  assert.match(
    job,
    /- name: PR doctests\n\s+if: always\(\) && !cancelled\(\) && steps\.affected\.outcome == 'success' && matrix\.leg == 'shard-1' && \(github\.event_name == 'pull_request' \|\| github\.event_name == 'merge_group'\)/,
  );
  // Exactly one doctest step: the other leg has nothing to execute.
  const doctestGuards = [...job.matchAll(/matrix\.leg == 'shard-1'/g)];
  assert.equal(doctestGuards.length, 1, 'doctests are gated to the first leg once');
  assert.doesNotMatch(job, /matrix\.leg == 'shard-2'/);

  // Main and every event that is not a pull request or merge group keep the
  // native full workspace run.
  assert.match(job, /test-supervisor\.sh cargo test --locked --workspace/);
  assert.ok(
    job.includes("github.event_name != 'pull_request' && github.event_name != 'merge_group'"),
  );

  // The lane is a conditional matrix: two parallel legs for a pull request or
  // merge group, one `full` leg for main and schedule. A failing leg must not
  // cancel its sibling, and each leg executes one disjoint nextest slice.
  // Comments may sit between the keys; only the keys and their values matter.
  assert.match(
    job,
    /strategy:\n(?:\s*#.*\n)*\s+fail-fast: false\n(?:\s*#.*\n)*\s+matrix:\n(?:\s*#.*\n)*\s+leg: \$\{\{ fromJSON\(/,
  );
  assert.ok(
    job.includes(
      "&& '[\"shard-1\", \"shard-2\"]' || '[\"full\"]'",
    ),
    'the two halves apply to pull requests and merge groups only',
  );
  assert.match(job, /shard-1\) partition=1\/2; empty=--no-tests=fail/);
  // A selection smaller than the number of slices leaves one leg empty, so
  // only the first leg fails on an empty slice.
  assert.match(job, /shard-2\) partition=2\/2; empty=--no-tests=pass/);
  assert.match(job, /--partition "slice:\$partition"/);

  // Diagnostics from a red leg must not collide with its sibling's upload.
  assert.ok(
    job.includes('name: test-diagnostics-${{ github.run_attempt }}${{ matrix.leg != \'full\' && format(\'-{0}\', matrix.leg) || \'\' }}'),
  );

  // JUnit timings are uploaded on every outcome. Each leg uploads its own
  // name; the single main/schedule leg keeps the attempt-only name.
  assert.ok(job.includes('target/nextest/ci/junit.xml'));
  assert.ok(
    job.includes('name: nextest-junit-${{ github.run_attempt }}${{ matrix.leg != \'full\' && format(\'-{0}\', matrix.leg) || \'\' }}'),
  );
});

test('the nshm lane runs check and test as isolated cached legs', () => {
  const workflow = readFileSync(join(ROOT, '.github/workflows/ci.yml'), 'utf8');
  const start = workflow.indexOf('\n  nshm:');
  const end = workflow.indexOf('\n  rust:');
  assert.ok(start > 0 && end > start, 'nshm job found');
  const job = workflow.slice(start, end);

  // One leg per consumer command, on every event, and a failing leg must not
  // cancel its sibling.
  assert.match(
    job,
    /strategy:\n(?:\s*#.*\n)*\s+fail-fast: false\n(?:\s*#.*\n)*\s+matrix:\n(?:\s*#.*\n)*\s+mode: \[check, test\]/,
  );
  assert.ok(!job.includes('fromJSON'), 'both legs run on every event: no event-conditional matrix');

  // One step's own text, so a key found in a sibling step cannot satisfy an
  // assertion about this one.
  const step = (name) => {
    const block = job.split(STEP_START).find((part) => part.startsWith(`      - name: ${name}`));
    assert.ok(block, `${name} step found`);
    return block;
  };
  // The keys a step passes to its action: every line under its `with:`.
  const withBlock = (block, label) => {
    const lines = block.split('\n');
    const at = lines.findIndex((line) => line.trim() === 'with:');
    assert.notEqual(at, -1, `${label} has a with block`);
    const indent = lines[at].search(/\S/);
    const body = [];
    for (const line of lines.slice(at + 1)) {
      if (line.trim() !== '' && line.search(/\S/) <= indent) break;
      body.push(line);
    }
    return body.join('\n');
  };

  // The pinned bytes are proved by every leg, and before its cache is restored.
  const verify = job.indexOf('sha256sum -c -');
  const verifyVersion = job.indexOf('--version');
  const cargoRestoreStep = step('Restore Native Shell Cargo cache');
  const restoreStep = step('Restore Native Shell build cache');
  const saveStep = step('Save Native Shell build cache');
  const cargoSaveStep = step('Save Native Shell Cargo cache');
  assert.ok(verify > 0 && verifyVersion > verify, 'digest, then version');
  assert.ok(job.indexOf(cargoRestoreStep) > verifyVersion, 'verification precedes the Cargo restore');
  assert.ok(job.indexOf(restoreStep) > job.indexOf(cargoRestoreStep), 'Cargo restore precedes build restore');

  const cargoRestore = withBlock(cargoRestoreStep, 'Cargo restore');
  const restore = withBlock(restoreStep, 'restore');
  const save = withBlock(saveStep, 'save');
  const cargoSave = withBlock(cargoSaveStep, 'Cargo save');

  // The mode is its own segment of the primary key, ahead of the shared inputs
  // the old single-lane key carried.
  assert.match(
    restore,
    /^ {10}key: \$\{\{ runner\.os \}\}-nsh-\$\{\{ matrix\.mode \}\}-\$\{\{ env\.NSH_VERSION \}\}-/m,
  );
  // And of every restore prefix: one line without it would bridge the two
  // namespaces, letting `test` restore the target `check` saved.
  const prefixAt = restore.indexOf('restore-keys:');
  assert.notEqual(prefixAt, -1, 'restore prefixes present');
  const prefixLines = restore
    .slice(prefixAt)
    .split('\n')
    .slice(1)
    .filter((line) => line.trim() !== '');
  assert.ok(prefixLines.length > 0, 'at least one restore prefix');
  for (const line of prefixLines) {
    assert.match(line, /nsh-\$\{\{ matrix\.mode \}\}-\$\{\{ env\.NSH_VERSION \}\}-/, line);
  }

  // Build and Cargo entries own disjoint paths, and each save writes back the
  // exact key its own restore computed.
  const buildPaths = ['fixtures/native-shell-consumer/target', '~/.cache/nsh'];
  for (const path of buildPaths) {
    assert.ok(restore.includes(path), `restore path ${path}`);
    assert.ok(save.includes(path), `save path ${path}`);
    assert.ok(!cargoRestore.includes(path), `Cargo restore excludes ${path}`);
    assert.ok(!cargoSave.includes(path), `Cargo save excludes ${path}`);
  }
  for (const path of ['~/.cargo/registry', '~/.cargo/git']) {
    assert.ok(!restore.includes(path), `build restore excludes ${path}`);
    assert.ok(!save.includes(path), `build save excludes ${path}`);
    assert.ok(cargoRestore.includes(path), `Cargo restore path ${path}`);
    assert.ok(cargoSave.includes(path), `Cargo save path ${path}`);
  }
  assert.match(save, /^ {10}key: \$\{\{ steps\.nsh-cache\.outputs\.cache-primary-key \}\}$/m);
  assert.match(
    cargoSave,
    /^ {10}key: \$\{\{ steps\.nsh-cargo-cache\.outputs\.cache-primary-key \}\}$/m,
  );

  // Cargo dependencies are shared by both commands and identified by the lock.
  assert.match(
    cargoRestore,
    /^ {10}key: \$\{\{ runner\.os \}\}-nsh-cargo-\$\{\{ hashFiles\('Cargo\.lock'\) \}\}$/m,
  );
  assert.ok(!cargoRestore.includes('matrix.mode'), 'Cargo restore is mode-less');
  const cargoPrefixAt = cargoRestore.indexOf('restore-keys:');
  assert.notEqual(cargoPrefixAt, -1, 'Cargo restore prefixes present');
  const cargoPrefixLines = cargoRestore
    .slice(cargoPrefixAt)
    .split('\n')
    .slice(1)
    .filter((line) => line.trim() !== '');
  assert.ok(cargoPrefixLines.length > 0, 'at least one Cargo restore prefix');
  for (const line of cargoPrefixLines) {
    assert.match(line, /^ {12}\$\{\{ runner\.os \}\}-nsh-cargo-$/, line);
  }

  // Only main writes, and only over a restore miss in each own namespace.
  const saveCondition = "\n        if: github.ref == 'refs/heads/main' && ";
  assert.ok(saveStep.includes(`${saveCondition}steps.nsh-cache.outputs.cache-hit != 'true'\n`));
  assert.ok(
    cargoSaveStep.includes(`${saveCondition}steps.nsh-cargo-cache.outputs.cache-hit != 'true'\n`),
  );

  // Each leg executes only the command it is named for, and an unknown mode is
  // a failure rather than a silent pass.
  const run = step('Run the consumer fixture');
  assert.match(run, /^ {10}MODE: \$\{\{ matrix\.mode \}\}$/m);
  assert.match(run, /case "\$MODE" in\n\s+check\) nsh check ;;\n\s+test\) nsh test ;;\n/);
  assert.match(run, /\*\) echo "::error::unexpected nshm mode \$MODE"; exit 1 ;;/);
  assert.doesNotMatch(run, /nsh check\n\s+nsh test/);
  // Both commands still exist exactly once, one per leg.
  assert.equal(run.match(/nsh check/g).length, 1);
  assert.equal(run.match(/nsh test/g).length, 1);

  assert.ok(
    job.indexOf(cargoRestoreStep) < job.indexOf(restoreStep) &&
      job.indexOf(restoreStep) < job.indexOf(run) &&
      job.indexOf(run) < job.indexOf(saveStep) &&
      job.indexOf(saveStep) < job.indexOf(cargoSaveStep),
    'Cargo restore, build restore, consumer, build save, Cargo save',
  );

  // The required check keeps its name and depends on the matrix, so either
  // failed leg turns it red.
  const rust = workflow.slice(end, workflow.indexOf('\n  corpus:'));
  assert.match(rust, /^ {4}needs: \[docs-only, lint, tooling, tests, nshm\]$/m);
  assert.ok(rust.includes('NSHM_RESULT: ${{ needs.nshm.result }}'));
  assert.ok(rust.includes('require_lane nshm "$NSHM_RESULT"'));
});
