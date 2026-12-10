#!/usr/bin/env node
// Fail-closed affected-package selector for the CI `tests` lane.
//
//   GITHUB_EVENT_NAME=pull_request node tooling/ci/affected.mjs BASE_SHA HEAD_SHA
//
// Prints exactly one line on stdout: `--workspace`, or one `-p <name>` per
// selected package, sorted by name. Only a pull request and a merge-queue entry
// may narrow the run; every other event prints `--workspace`. The same happens
// for any uncertainty: an empty or unreadable change, a path outside every
// member, a path that can change every package (Cargo.toml, Cargo.lock,
// .cargo/, .sqlx/, .config/, tooling/, .github/, bindings/, docs/, .agents/,
// toolchain and linter configs), unavailable metadata, a feature mismatch that
// no workspace activator explains, an unmet `required-features` target, or a
// selection that fails validation.
//
// The workflow runs the copy the BASE commit carries (`git show`), so a pull
// request cannot weaken its own selection. The script only reads Git data,
// manifests and Cargo metadata; it never executes anything from the head tree.
import { spawnSync } from 'node:child_process';
import { dirname, relative, resolve, sep } from 'node:path';
import { pathToFileURL } from 'node:url';

// Path lists and metadata are small, but a pathological change must not turn
// into a spawn error.
const MAX_OUTPUT = 64 * 1024 * 1024;
// A hung metadata/tree call must not hang the lane; a timeout prints --workspace.
const COMMAND_TIMEOUT_MS = 120_000;
const FULL = '--workspace';
const ALLOWED_EVENTS = new Set(['pull_request', 'merge_group']);
const PACKAGE_NAME = '[A-Za-z0-9_-]{1,64}';
const SELECTION = new RegExp(`^(?:${FULL}|-p ${PACKAGE_NAME}(?: -p ${PACKAGE_NAME})*)$`);

// A change here can alter the build of every package, or is CI/tooling input.
const GLOBAL_PREFIXES = [
  '.cargo/',
  '.config/',
  '.github/',
  '.sqlx/',
  '.agents/',
  'bindings/',
  'docs/',
  'tooling/',
];
const GLOBAL_FILES = new Set([
  'Cargo.toml',
  'Cargo.lock',
  'clippy.toml',
  'deny.toml',
  'rust-toolchain',
  'rust-toolchain.toml',
  'rustfmt.toml',
]);

export const isGlobalTrigger = (path) =>
  GLOBAL_FILES.has(path) || GLOBAL_PREFIXES.some((prefix) => path.startsWith(prefix));

export const validateSelection = (selection) => SELECTION.test(selection);

// `git` output must be valid UTF-8: a path we cannot decode could belong to any
// package, so decoding failure is an uncertainty, not a partial list.
function decodeUtf8(buffer) {
  return new TextDecoder('utf-8', { fatal: true }).decode(buffer);
}

function run(command, args, { binary = false } = {}) {
  const result = spawnSync(command, args, { maxBuffer: MAX_OUTPUT, timeout: COMMAND_TIMEOUT_MS });
  if (result.error) throw new Error(`cannot run ${command}: ${result.error.message}`);
  if (result.status !== 0) {
    const stderr = result.stderr === undefined ? '' : result.stderr.toString('utf8').trim();
    throw new Error(`${command} ${args.join(' ')} failed (${result.status}): ${stderr}`);
  }
  return binary ? decodeUtf8(result.stdout) : result.stdout.toString('utf8');
}

const git = (args) => run('git', args, { binary: true });
const cargo = (args) => run('cargo', args);

export function changedPaths(base, head) {
  // A criss-cross history can have several merge bases; the first is what a
  // single-base `git diff` uses, and ambiguity only ever selects more.
  const mergeBase = git(['merge-base', base, head]).split('\n')[0].trim();
  if (mergeBase === '') throw new Error(`no merge base for ${base} and ${head}`);
  // --no-renames: a cross-package move must surface as a deletion plus an
  // addition, so both owners are selected.
  return git(['diff', '--name-only', '--no-renames', '-z', mergeBase, head])
    .split('\0')
    .filter((path) => path !== '');
}

const readMetadata = () => JSON.parse(cargo(['metadata', '--locked', '--format-version', '1']));

// `cargo tree`'s feature graph is "much closer to a feature-unified graph" than
// the metadata graph, not an exact proof. The test lane builds dev-dependencies,
// so both trees include normal, build and dev edges; the caller pairs this with
// the required-features guard and fails closed on every mismatch.
function readFeatureTree(names) {
  const selection = names === null ? ['--workspace'] : names.flatMap((name) => ['-p', name]);
  return cargo([
    'tree',
    '--locked',
    '-e',
    'normal,build,dev',
    '--prefix',
    'none',
    '-f',
    '{p}|{f}',
    ...selection,
  ]);
}

const relativePath = (rootDir, absolute) => relative(rootDir, absolute).split(sep).join('/');

function buildGraph(metadata, rootDir) {
  if (!metadata || !Array.isArray(metadata.packages) || !Array.isArray(metadata.workspace_members)) {
    throw new Error('cargo metadata is incomplete');
  }
  const packages = new Map(metadata.packages.map((pkg) => [pkg.id, pkg]));
  const namesById = new Map();
  const members = new Map();
  const byRoot = new Map();
  for (const id of metadata.workspace_members) {
    const pkg = packages.get(id);
    if (!pkg) throw new Error(`workspace member ${id} is missing from packages`);
    const root = relativePath(rootDir, dirname(pkg.manifest_path));
    members.set(pkg.name, { id, name: pkg.name, root });
    namesById.set(id, pkg.name);
    byRoot.set(root, pkg.name);
  }
  const forward = new Map([...members.keys()].map((name) => [name, new Set()]));
  const addEdge = (from, to) => {
    if (from !== to && forward.has(from) && forward.has(to)) forward.get(from).add(to);
  };
  // Every kind and every target cfg: over-selecting is safe, missing a consumer
  // is not.
  for (const node of metadata.resolve?.nodes ?? []) {
    const from = namesById.get(node.id);
    if (from === undefined) continue;
    for (const dep of node.deps ?? []) {
      const to = namesById.get(dep.pkg);
      if (to === undefined) continue;
      const kinds = dep.dep_kinds ?? [];
      if (kinds.some((entry) => entry.kind === null || entry.kind === 'dev' || entry.kind === 'build')) {
        addEdge(from, to);
      }
    }
  }
  // Declared path dependencies supplement the resolve graph: an inactive
  // optional dependency is absent from `resolve`, but activating it can still
  // change a consumer's tests.
  const declared = new Map([...members.keys()].map((name) => [name, []]));
  for (const member of members.values()) {
    for (const dep of packages.get(member.id).dependencies ?? []) {
      const to = dep.path
        ? byRoot.get(relativePath(rootDir, resolve(rootDir, dep.path)))
        : members.has(dep.name)
          ? dep.name
          : undefined;
      if (to === undefined) continue;
      declared.get(member.name).push({ name: to, kind: dep.kind ?? null, features: dep.features ?? [] });
      addEdge(member.name, to);
    }
  }
  const reverse = new Map([...members.keys()].map((name) => [name, new Set()]));
  for (const [from, targets] of forward) {
    for (const to of targets) reverse.get(to).add(from);
  }
  return { members, packages, reverse, declared };
}

function memberForPath(path, graph) {
  let match = null;
  for (const member of graph.members.values()) {
    if (member.root === '') continue;
    // The trailing slash is the boundary: crates/foo must not own crates/foo-bar.
    if (path === member.root || path.startsWith(`${member.root}/`)) {
      if (match === null || member.root.length > match.root.length) match = member;
    }
  }
  return match;
}

function reverseClosure(roots, reverse) {
  const seen = new Set();
  const queue = [...roots];
  for (let index = 0; index < queue.length; index++) {
    const name = queue[index];
    if (seen.has(name)) continue;
    seen.add(name);
    for (const consumer of reverse.get(name) ?? []) {
      if (!seen.has(consumer)) queue.push(consumer);
    }
  }
  return seen;
}

function buildActivators(graph) {
  const activators = new Map();
  for (const [consumer, deps] of graph.declared) {
    for (const dep of deps) {
      for (const feature of dep.features) {
        const key = `${dep.name}\u0000${feature}`;
        const set = activators.get(key) ?? new Set();
        set.add(consumer);
        activators.set(key, set);
      }
    }
  }
  return activators;
}

// A selected package's workspace dev-dependencies are built as part of its
// tests even when they are not selected roots, and a subset root set resolves
// their features differently from the full workspace. Include them (and their
// own reverse closures, so consumers keep using the same feature roots) instead
// of replicating the resolver. External dev-dependencies are absent from
// workspace metadata and are left to Cargo; they cannot change a workspace
// member's feature resolution.
function expandDevClosure(selected, graph) {
  let changed = true;
  while (changed) {
    changed = false;
    for (const name of [...selected].sort()) {
      for (const dep of graph.declared.get(name) ?? []) {
        if (dep.kind !== 'dev' || dep.name === name) continue;
        for (const reached of reverseClosure([dep.name], graph.reverse)) {
          if (!selected.has(reached)) {
            selected.add(reached);
            changed = true;
          }
        }
      }
    }
  }
}

function parseFeatureTree(text) {
  const features = new Map();
  for (const line of text.split('\n')) {
    const separator = line.indexOf('|');
    if (separator <= 0) continue;
    // `{p}` prints the package name followed by its version and source, so the
    // name is the first whitespace-separated token.
    const name = line.slice(0, separator).trim().split(/\s+/)[0];
    const set = features.get(name) ?? new Set();
    // `{f}` has been printed both comma- and space-separated across versions.
    // A deduplicated dependency prints `(*)`, which is not a feature.
    const printed = line.slice(separator + 1).trim().replace(/\(\*\)/g, '');
    for (const feature of printed.split(/[\s,]+/)) {
      if (feature !== '') set.add(feature);
    }
    features.set(name, set);
  }
  return features;
}

function requiredFeaturesUnmet(metadata, selected, subsetTree) {
  const unmet = [];
  for (const pkg of metadata.packages ?? []) {
    if (!selected.has(pkg.name)) continue;
    const enabled = subsetTree.get(pkg.name) ?? new Set();
    for (const target of pkg.targets ?? []) {
      for (const feature of target['required-features'] ?? []) {
        if (!enabled.has(feature)) unmet.push(`${pkg.name}/${feature}`);
      }
    }
  }
  return unmet;
}

// Pure classification: no Git and no Cargo runs here. `paths` is the changed
// file list relative to the repository root, `metadata` is `cargo metadata`
// output and `tree(names)` returns `cargo tree` output, `null` meaning the full
// workspace. Every path returns `{ args, reason }`; nothing throws.
export function classify({ event, paths, metadata, tree, rootDir = process.cwd(), log = () => {} }) {
  const full = (reason) => {
    log(`affected: ${reason} — running the full workspace`);
    return { args: FULL, reason };
  };
  if (!ALLOWED_EVENTS.has(event)) {
    return full(`event ${event || '(unset)'} is not a pull request or merge queue`);
  }
  if (!Array.isArray(paths) || paths.length === 0) return full('the change is empty or unreadable');
  try {
    const graph = buildGraph(metadata, rootDir);
    if (graph.members.size === 0) return full('the workspace has no members');
    const roots = new Set();
    for (const path of paths) {
      if (isGlobalTrigger(path)) return full(`${path} can affect every package`);
      const member = memberForPath(path, graph);
      if (member === null) return full(`${path} belongs to no workspace member`);
      roots.add(member.name);
    }
    const selected = reverseClosure(roots, graph.reverse);
    if (selected.size === graph.members.size) return full('the reverse closure is the whole workspace');
    expandDevClosure(selected, graph);
    if (selected.size === graph.members.size) {
      return full('the dev-inclusive closure is the whole workspace');
    }
    if (typeof tree !== 'function') return full('no feature resolver is available');
    let fullTree;
    try {
      fullTree = parseFeatureTree(tree(null));
    } catch (error) {
      return full(`cargo tree failed: ${error.message}`);
    }
    const activators = buildActivators(graph);
    for (let round = 0; round <= graph.members.size; round++) {
      let subsetTree;
      try {
        subsetTree = parseFeatureTree(tree([...selected].sort()));
      } catch (error) {
        return full(`cargo tree failed for the selection: ${error.message}`);
      }
      const missing = [];
      // Every workspace member present in both trees is compared, not only
      // selected roots: an unselected dependency member can lose features when
      // another member stops activating them. External packages are excluded by
      // graph.members; workspace dependencies remain fail-closed.
      for (const name of [...graph.members.keys()].sort()) {
        if (!subsetTree.has(name)) continue;
        const available = subsetTree.get(name);
        for (const feature of fullTree.get(name) ?? []) {
          if (!available.has(feature)) missing.push({ name, feature });
        }
      }
      if (missing.length === 0) {
        const unmet = requiredFeaturesUnmet(metadata, selected, subsetTree);
        if (unmet.length > 0) return full(`required-features are unmet for ${unmet.join(', ')}`);
        const args = `-p ${[...selected].sort().join(' -p ')}`;
        if (!SELECTION.test(args)) return full('the selection failed output validation');
        log(`affected: ${[...selected].sort().join(', ')}`);
        return { args, reason: 'affected' };
      }
      // A feature the full workspace enables but this subset does not can only
      // be restored by including the member that declares it. Features without
      // a declarer (defaults, feature implications) may come back once the
      // activatable ones are included, so retry before failing closed.
      let added = false;
      const unactivatable = [];
      for (const { name, feature } of missing) {
        const enabling = activators.get(`${name}\u0000${feature}`);
        if (!enabling || enabling.size === 0) {
          unactivatable.push(`${name}/${feature}`);
          continue;
        }
        for (const activator of enabling) {
          if (!selected.has(activator)) {
            selected.add(activator);
            added = true;
          }
        }
      }
      if (!added) {
        const still = unactivatable.length > 0 ? unactivatable : missing.map(({ name, feature }) => `${name}/${feature}`);
        return full(`the selection still misses ${still.join(', ')}`);
      }
      // A newly included activator has its own dev-dependencies to include
      // before the next feature comparison.
      expandDevClosure(selected, graph);
      if (selected.size === graph.members.size) {
        return full('the dev-inclusive closure grows to the whole workspace');
      }
    }
    return full('the feature-activator closure did not converge');
  } catch (error) {
    return full(`classification failed: ${error.message}`);
  }
}

function main(argv) {
  const [base, head, ...extra] = argv;
  if (base === undefined || head === undefined || extra.length > 0) {
    process.stderr.write('usage: node tooling/ci/affected.mjs BASE_SHA HEAD_SHA\n');
    process.exitCode = 2;
    return;
  }
  const log = (message) => process.stderr.write(`${message}\n`);
  let selection = FULL;
  try {
    const event = process.env.GITHUB_EVENT_NAME ?? '';
    if (!ALLOWED_EVENTS.has(event)) {
      log(`affected: event ${event || '(unset)'} is not a pull request or merge queue — running the full workspace`);
    } else {
      const paths = changedPaths(base, head);
      if (paths.length === 0) {
        log('affected: the change is empty — running the full workspace');
      } else {
        selection = classify({
          event,
          paths,
          metadata: readMetadata(),
          tree: readFeatureTree,
          rootDir: process.cwd(),
          log,
        }).args;
      }
    }
  } catch (error) {
    log(`affected: ${error.message} — running the full workspace`);
  }
  process.stdout.write(`${selection}\n`);
}

if (process.argv[1] !== undefined && import.meta.url === pathToFileURL(process.argv[1]).href) {
  main(process.argv.slice(2));
}
