#!/usr/bin/env node
// Release-surface lint for docs/semver.md.
//
// Static checks always run. The `cargo semver-checks` API diff runs only once a
// `v*` baseline tag exists — before the first tag this script skips it, so it
// is safe on a brand-new history. The diff is blocking on a release tag commit;
// `--blocking` makes it blocking everywhere, for the release workflow's window
// between the merged release PR and the tag it is about to create.
//
// `--static` stops after the static checks. CI runs that: the API diff builds
// rustdoc JSON for the current and the baseline tree of every published crate,
// which costs minutes per crate, and off a release tag its verdict is only a
// warning. The release gate is where the diff has to block.

import { execFileSync, spawnSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

import { baselineTag, git, isShallow, SHALLOW_HINT } from '../git/baseline.mjs';

// The public crates, in the topological order of their internal dependencies:
// each manifest pins the registry version of the crates it actually depends on,
// so publishing in this order lets crates.io resolve every upload. The order is
// not a claim that each crate depends on every earlier one. `mindcore-daemon`,
// `mindcore-reference` and the test-only `mindcore-consumer-tests` are private
// (`publish = false`) and are not checked here.
export const PUBLISHABLE = [
  'mindcore-base',
  'mindcore-spi',
  'mindcore-embed',
  'mindcore-judge',
  'mindcore-sqlite',
  'mindcore-runtime',
  'mindcore-nshm',
  'mindcore-embed-nshm',
  'mindcore-cli',
];

// Tables cargo rejects at package time when a path dep has no `version`.
// dev-dependencies are absent on purpose: see depTables().
const DEP_TABLES = ['dependencies', 'build-dependencies'];

const SEMVER =
  /^(\d+)\.(\d+)\.(\d+)(?:-([0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*))?(?:\+([0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*))?$/;

// SemVer forbids leading zeros in the numeric core and in numeric prerelease
// identifiers; the plain regex above would accept `01.2.3` and `1.2.3-01`.
export const isSemver = (value) => {
  if (typeof value !== 'string') return false;
  const match = SEMVER.exec(value);
  if (!match) return false;
  if ([match[1], match[2], match[3]].some((part) => part.length > 1 && part.startsWith('0'))) {
    return false;
  }
  const prerelease = match[4];
  if (prerelease) {
    for (const identifier of prerelease.split('.')) {
      if (/^\d+$/.test(identifier) && identifier.length > 1 && identifier.startsWith('0')) {
        return false;
      }
    }
  }
  return true;
};

// The manifests this reads use single-line values only: scalars, arrays and
// inline tables. Dotted keys descend into nested objects; `#` comments end a
// line outside double-quoted strings.
export function parseToml(text) {
  const root = {};
  let table = root;
  // Quoted keys are legal TOML (`"foo" = ...`); compare them unquoted or the
  // dependency checks would look up `"foo"` and miss the entry.
  const key = (part) => unquote(part.trim());
  for (const raw of text.split('\n')) {
    const line = stripComment(raw).trim();
    if (!line) continue;
    const header = /^\[([^\]]+)\]$/.exec(line);
    if (header) {
      table = header[1].split('.').map(key).reduce((o, k) => (o[k] ??= {}), root);
      continue;
    }
    const kv = /^([^=]+?)\s*=\s*(.+)$/.exec(line);
    if (!kv) continue;
    const keys = kv[1].trim().split('.').map(key);
    const leaf = keys.pop();
    const target = keys.reduce((o, k) => (o[k] ??= {}), table);
    target[leaf] = unquote(kv[2].trim());
  }
  return root;
}

function stripComment(line) {
  let inString = false;
  for (let i = 0; i < line.length; i++) {
    if (line[i] === '"') inString = !inString;
    else if (line[i] === '#' && !inString) return line.slice(0, i);
  }
  return line;
}

function readManifest(path, errors) {
  try {
    return parseToml(readFileSync(path, 'utf8'));
  } catch {
    errors.push(`${path}: manifest missing or unreadable`);
    return null;
  }
}

// An internal path dependency is publishable only when it also pins `version`;
// cargo strips `path` on publish and resolves the declared version instead.
function depNeedsVersion(spec) {
  if (typeof spec === 'string')
    return /\bpath\s*=/.test(spec) && !/\bversion\s*=/.test(spec);
  return spec !== null && typeof spec === 'object' && 'path' in spec && !('version' in spec);
}

// `{ workspace = true }` defers `path`/`version` to the root entry, which is
// what cargo rewrites when packaging. Inline tables stay raw source text.
function inheritsWorkspace(spec) {
  if (typeof spec === 'string') return /\bworkspace\s*=\s*true\b/.test(spec);
  return spec !== null && typeof spec === 'object' && String(spec.workspace).trim() === 'true';
}

// Every table cargo validates at package time, prefixed `target.<cfg>.` for
// target-specific entries. dev-dependencies are excluded: cargo drops
// versionless (and path-only) dev-deps from the packaged manifest instead of
// failing, so a version cannot be required there.
function depTables(toml) {
  const tables = [];
  for (const table of DEP_TABLES) {
    if (toml[table]) tables.push([table, toml[table]]);
  }
  for (const [cfg, section] of Object.entries(toml.target ?? {})) {
    // parseToml unquotes keys, so re-quote a non-bare cfg key to keep the
    // reported header valid TOML, e.g. `target.'cfg(unix)'.dependencies`.
    const label = /^[A-Za-z0-9_-]+$/.test(cfg) ? cfg : `'${cfg}'`;
    for (const table of DEP_TABLES) {
      if (section?.[table]) tables.push([`target.${label}.${table}`, section[table]]);
    }
  }
  return tables;
}

// `publish` gates where a crate may be uploaded. Unset and `true` mean the
// default registry; `["crates-io"]` (or the bare string) names it explicitly.
// Anything else — `false` or another registry — keeps the crate off crates.io.
export function publishesToCratesIo(publish) {
  if (publish === undefined || publish === 'true') return true;
  const value = publish.trim();
  const list = /^\[(.*)\]$/.exec(value);
  const entries = (list ? list[1].split(',') : [value])
    .map((entry) => unquote(entry.trim()))
    .filter(Boolean);
  return entries.length === 1 && entries[0] === 'crates-io';
}

// Basic/literal string values lose their quotes; other values (booleans, arrays,
// inline tables) stay raw so checks match on their source text.
function unquote(value) {
  return value.length >= 2 &&
    ((value.startsWith('"') && value.endsWith('"')) ||
      (value.startsWith("'") && value.endsWith("'")))
    ? value.slice(1, -1)
    : value;
}
// Static lints only — no git, no cargo. Returns the list of violations.
export function checkManifests(rootDir) {
  const errors = [];

  const root = readManifest(join(rootDir, 'Cargo.toml'), errors);
  if (root) {
    const version = root.workspace?.package?.version;
    if (!isSemver(version)) {
      errors.push(
        `Cargo.toml: [workspace.package] version ${JSON.stringify(version)} is not valid SemVer`,
      );
    }
  }

  for (const crate of PUBLISHABLE) {
    const toml = readManifest(join(rootDir, 'crates', crate, 'Cargo.toml'), errors);
    if (!toml) continue;
    const pkg = toml.package ?? {};

    if (!publishesToCratesIo(pkg.publish)) {
      errors.push(
        `${crate}: publishable crate has \`publish = ${pkg.publish}\`; a published crate's ` +
          `value must be unset, \`true\`, or \`["crates-io"]\``,
      );
    }

    for (const [table, deps] of depTables(toml)) {
      for (const [dep, spec] of Object.entries(deps ?? {})) {
        // `{ workspace = true }` carries no path of its own; the root entry it
        // resolves to is what cargo rewrites on publish.
        const resolved = inheritsWorkspace(spec)
          ? root?.workspace?.dependencies?.[dep]
          : spec;
        if (resolved !== undefined && depNeedsVersion(resolved)) {
          errors.push(
            `${crate}: [${table}] \`${dep}\` uses \`path\` without \`version\`; it cannot resolve on crates.io`,
          );
        }
      }
    }

    if (crate === 'mindcore-spi' && toml.features && 'test-scoring' in toml.features) {
      errors.push(
        `mindcore-spi: \`test-scoring\` is a private test probe and must not ship in the published feature set`,
      );
    }
  }

  return errors;
}

function hasSemverChecks(cwd) {
  try {
    execFileSync('cargo', ['semver-checks', '--version'], { cwd, stdio: 'ignore' });
    return true;
  } catch {
    return false;
  }
}

// The API baseline of a crate is the version the baseline tag shipped: a crate
// that release kept private has no shipped API to stay compatible with, so
// there is nothing to diff against until its first upload. A manifest absent
// from the tag answers the same way — the crate did not exist yet. A failed Git
// read does not: it throws, because a gate that cannot read its baseline must
// not pass.
function publishableAtBaseline(rootDir, tag, crate) {
  const path = `crates/${crate}/Cargo.toml`;
  // List first so "absent from the tag" and "git could not answer" stay apart;
  // `git show` fails the same way for both.
  const listed = git(rootDir, ['ls-tree', '--name-only', tag, '--', path]);
  if (listed === null) throw new Error(`could not list ${path} at ${tag}`);
  if (listed.trim() === '') return false;
  const manifest = git(rootDir, ['show', `${tag}:${path}`]);
  if (manifest === null) throw new Error(`could not read ${path} at ${tag}`);
  return publishesToCratesIo(parseToml(manifest).package?.publish);
}

// The numeric core of a stable baseline tag, or null when it is not `vX.Y.Z`.
function tagCore(tag) {
  const match = /^v(\d+)\.(\d+)\.(\d+)$/.exec(tag);
  if (!match) return null;
  return { major: Number(match[1]), minor: Number(match[2]), patch: Number(match[3]) };
}

function workspaceVersion(rootDir) {
  const root = readManifest(join(rootDir, 'Cargo.toml'), []);
  const version = root?.workspace?.package?.version;
  return typeof version === 'string' ? version : null;
}

// Strategy B: docs/semver.md permits breaking changes on a major bump and, while
// pre-stable, on a 0.x minor bump. Those releases skip the API diff cleanly; a
// patch (0.Y.Z1 -> 0.Y.Z2) or a >=1.0.0 minor/patch release still owes a
// compatible API and runs the diff. Anything unparseable fails closed (null).
export function semverSkipReason(currentVersion, tag) {
  if (typeof currentVersion !== 'string' || typeof tag !== 'string') return null;
  const baseline = tagCore(tag);
  const current = /^(\d+)\.(\d+)\.(\d+)(?:[-+]|$)/.exec(currentVersion);
  if (!baseline || !current) return null;
  const major = Number(current[1]);
  const minor = Number(current[2]);
  if (major > baseline.major) {
    return `major bump ${tag} -> ${currentVersion} permits breaking changes; API diff skipped`;
  }
  if (baseline.major === 0 && major === 0 && minor > baseline.minor) {
    return `0.x minor bump ${tag} -> ${currentVersion} is the pre-stable breaking release (docs/semver.md); API diff skipped`;
  }
  return null;
}

// Workspace member roots declared in the root manifest. The array is usually
// multi-line, which the single-line parseToml above cannot fold into one value,
// so read the raw `members = [...]` array.
function workspaceMemberRoots(rootTomlText) {
  const match = /(?:^|\n)members\s*=\s*\[([\s\S]*?)\]/.exec(rootTomlText);
  if (!match) return null;
  const members = [...match[1].matchAll(/"([^"]+)"/g)].map((entry) => entry[1]);
  return members.length > 0 ? members : null;
}

// Dependency names declared by a crate manifest, across every table. Renamed
// dependencies resolve to their `package = "..."` crate name.
function dependencyNames(toml) {
  const names = [];
  const collect = (deps) => {
    for (const [key, spec] of Object.entries(deps ?? {})) {
      const text = typeof spec === 'string' ? spec : '';
      const renamed = /package\s*=\s*"([^"]+)"/.exec(text);
      names.push(renamed ? renamed[1] : key);
    }
  };
  collect(toml.dependencies);
  collect(toml['build-dependencies']);
  collect(toml['dev-dependencies']);
  for (const section of Object.values(toml.target ?? {})) {
    collect(section?.dependencies);
    collect(section?.['build-dependencies']);
    collect(section?.['dev-dependencies']);
  }
  return names;
}

// Normalize the version literals a release bump rewrites, so a version-only
// manifest change does not look like a crate change.
function normalizeManifestVersions(text, versions) {
  let out = text;
  for (const version of versions) {
    if (typeof version !== 'string' || version === '') continue;
    const escaped = version.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
    out = out.replace(
      new RegExp(`(\\bversion\\s*=\\s*)"${escaped}"`, 'g'),
      '$1"<workspace-version>"',
    );
  }
  return out;
}

// Normalize only the workspace members' own version fields and member-version
// dependency entries in Cargo.lock; an external package version change must
// still surface as a lockfile change.
function normalizeLockfile(text, memberNames, versions) {
  const versionSet = new Set(versions.filter((value) => typeof value === 'string'));
  let current = null;
  return text
    .split('\n')
    .map((line) => {
      const name = /^name = "([^"]+)"$/.exec(line);
      if (name) {
        current = name[1];
        return line;
      }
      const version = /^version = "([^"]+)"$/.exec(line);
      if (version && current !== null && memberNames.has(current)) {
        return 'version = "<workspace-version>"';
      }
      let out = line;
      for (const member of memberNames) {
        for (const value of versionSet) {
          out = out.split(`"${member} ${value}"`).join(`"${member}"`);
        }
      }
      return out;
    })
    .join('\n');
}

// Paths that cannot alter any publishable crate's Rust API. Anything else
// outside a workspace member is ambiguous and selects every publishable crate.
const NON_API_PREFIXES = ['.github/', 'tooling/', 'docs/', '.agents/', 'apps/', 'fixtures/'];
const NON_API_FILES = new Set(['CHANGELOG.md', 'CONTRIBUTING.md', 'LICENSE', 'llms.txt']);

function isNonApiPath(path) {
  return (
    NON_API_FILES.has(path) ||
    NON_API_PREFIXES.some((prefix) => path.startsWith(prefix)) ||
    (!path.includes('/') && path.startsWith('README') && path.endsWith('.md'))
  );
}

// Fail-closed changed-crate selection: a publishable crate is checked when its
// own files changed since `tag`, or when a workspace crate it transitively
// depends on changed. Any ambiguity (Git failure, unreadable manifest, an
// unknown root path, a lockfile or workspace-config change) selects every
// publishable crate.
export function selectSemverCrates(rootDir, tag) {
  const all = [...PUBLISHABLE];
  try {
    const diff = git(rootDir, ['diff', '--name-only', '--no-renames', '-z', tag, 'HEAD']);
    if (diff === null) return all;
    const paths = diff.split('\0').filter((path) => path !== '');
    if (paths.length === 0) return all;

    const headRootText = readFileSync(join(rootDir, 'Cargo.toml'), 'utf8');
    const tagRootText = git(rootDir, ['show', `${tag}:Cargo.toml`]);
    if (tagRootText === null) return all;
    const headRoot = parseToml(headRootText);
    const tagRoot = parseToml(tagRootText);
    const headVersion = headRoot.workspace?.package?.version;
    const tagVersion = tagRoot.workspace?.package?.version;
    if (typeof headVersion !== 'string' || typeof tagVersion !== 'string') return all;
    const versions = [headVersion, tagVersion];

    const memberRoots = workspaceMemberRoots(headRootText);
    if (!memberRoots) return all;
    const memberNameByRoot = new Map();
    const manifestByMember = new Map();
    for (const memberRoot of memberRoots) {
      let text;
      try {
        text = readFileSync(join(rootDir, memberRoot, 'Cargo.toml'), 'utf8');
      } catch {
        return all;
      }
      const toml = parseToml(text);
      const name = typeof toml.package?.name === 'string' ? toml.package.name : null;
      if (!name) return all;
      memberNameByRoot.set(memberRoot, name);
      manifestByMember.set(name, toml);
    }
    const memberNames = new Set(memberNameByRoot.values());

    // Workspace dependency graph among members (all dependency kinds: an
    // over-selection is safe, a missed consumer is not).
    const dependencies = new Map();
    for (const [name, toml] of manifestByMember) {
      const edges = new Set();
      for (const dep of dependencyNames(toml)) {
        if (memberNames.has(dep)) edges.add(dep);
      }
      dependencies.set(name, edges);
    }
    const reach = (name) => {
      const seen = new Set();
      const stack = [name];
      while (stack.length > 0) {
        const current = stack.pop();
        if (seen.has(current)) continue;
        seen.add(current);
        for (const dep of dependencies.get(current) ?? []) stack.push(dep);
      }
      return seen;
    };

    const changed = new Set();
    let global = false;
    for (const path of paths) {
      if (path === 'Cargo.toml') {
        if (normalizeManifestVersions(headRootText, versions) !== normalizeManifestVersions(tagRootText, versions)) {
          global = true;
          break;
        }
        continue;
      }
      if (path === 'Cargo.lock') {
        const headLock = readFileSync(join(rootDir, 'Cargo.lock'), 'utf8');
        const tagLock = git(rootDir, ['show', `${tag}:Cargo.lock`]);
        if (tagLock === null) {
          global = true;
          break;
        }
        if (normalizeLockfile(headLock, memberNames, versions) !== normalizeLockfile(tagLock, memberNames, versions)) {
          global = true;
          break;
        }
        continue;
      }
      if (path.startsWith('.cargo/') || path.startsWith('.sqlx/')) {
        global = true;
        break;
      }
      let owner = null;
      for (const [root, name] of memberNameByRoot) {
        if (path === root || path.startsWith(`${root}/`)) {
          if (owner === null || root.length > owner.root.length) owner = { root, name };
        }
      }
      if (owner === null) {
        if (isNonApiPath(path)) continue;
        global = true;
        break;
      }
      if (path === `${owner.root}/Cargo.toml`) {
        const headManifest = readFileSync(join(rootDir, path), 'utf8');
        const tagManifest = git(rootDir, ['show', `${tag}:${path}`]);
        if (tagManifest === null) {
          changed.add(owner.name);
          continue;
        }
        if (normalizeManifestVersions(headManifest, versions) !== normalizeManifestVersions(tagManifest, versions)) {
          changed.add(owner.name);
        }
        continue;
      }
      changed.add(owner.name);
    }
    if (global) return all;
    if (changed.size === 0) return [];

    const selected = [];
    for (const crate of PUBLISHABLE) {
      if (!memberNames.has(crate)) return all;
      const reachable = reach(crate);
      if ([...reachable].some((name) => changed.has(name))) selected.push(crate);
    }
    return selected;
  } catch {
    return all;
  }
}

export function main(
  rootDir = repoRoot(),
  { blocking: forceBlocking = false, staticOnly = false, crates = [], listCrates = false } = {},
) {
  for (const crate of crates) {
    if (!PUBLISHABLE.includes(crate)) {
      console.error(`error: unknown publishable crate ${JSON.stringify(crate)}`);
      return 1;
    }
  }
  const errors = checkManifests(rootDir);
  if (errors.length) {
    for (const error of errors) console.error(`error: ${error}`);
    console.error('SemVer policy violations — see docs/semver.md');
    return 1;
  }
  if (staticOnly) return 0;

  const tag = baselineTag(rootDir);
  if (!tag) {
    if (isShallow(rootDir)) {
      console.error(`error: ${SHALLOW_HINT}`);
      return 1;
    }
    if (listCrates) process.stdout.write('[]\n');
    else console.log('no baseline tag; API diff check skipped');
    return 0;
  }

  if (git(rootDir, ['cat-file', '-e', `${tag}^{commit}`]) === null) {
    console.error(
      `error: baseline tag ${tag} is not in this clone; a shallow checkout hides the previous ` +
        'release. Fetch the tags and their history (actions/checkout: fetch-depth: 0).',
    );
    return 1;
  }

  // Strategy B: a breaking-permitted bump skips the API diff cleanly; the
  // static checks above already ran.
  const skipReason = semverSkipReason(workspaceVersion(rootDir), tag);
  if (skipReason) {
    if (listCrates) process.stdout.write('[]\n');
    else console.log(skipReason);
    return 0;
  }

  const selected = crates.length > 0 ? crates : selectSemverCrates(rootDir, tag);
  if (listCrates) {
    const publishable = [];
    for (const crate of selected) {
      let atBaseline;
      try {
        atBaseline = publishableAtBaseline(rootDir, tag, crate);
      } catch (error) {
        console.error(`error: ${error.message}; the API diff needs a readable baseline`);
        return 1;
      }
      if (atBaseline) publishable.push(crate);
    }
    process.stdout.write(`${JSON.stringify(publishable)}\n`);
    return 0;
  }

  if (!hasSemverChecks(rootDir)) {
    console.error(`error: baseline tag ${tag} exists but cargo-semver-checks is not installed`);
    console.error('install it with: cargo install cargo-semver-checks --locked');
    return 1;
  }

  // Blocking on a release tag commit (HEAD is an exact v* tag): that tag is the
  // release, so an API break must fail. Off a tag commit a breaking change lands
  // with the release PR's version bump — report it as a warning and let the
  // tag-time check enforce it. `--blocking` forces it for the release workflow,
  // which checks the merged PR before creating the tag: the baseline is then
  // still the newest released tag.
  const blocking =
    forceBlocking ||
    git(rootDir, ['describe', '--tags', '--exact-match', '--match', 'v*', 'HEAD']) !== null;
  if (!blocking) {
    console.log(`API diff against ${tag} is non-blocking until a release tag lands`);
  }
  if (selected.length === 0) {
    console.log(`no publishable crate changed since ${tag}; API diff skipped`);
    return 0;
  }

  for (const crate of selected) {
    let publishable;
    try {
      publishable = publishableAtBaseline(rootDir, tag, crate);
    } catch (error) {
      console.error(`error: ${error.message}; the API diff needs a readable baseline`);
      return 1;
    }
    if (!publishable) {
      console.log(`${crate} was not published at ${tag}; its API diff is skipped until the first upload`);
      continue;
    }
    // Exit status decides what happened: cargo-semver-checks exits 100 for a
    // completed check with violations; any other failure — a build error, an
    // invalid lint table, a signal or a spawn failure — means the API diff
    // never ran, so it fails in every mode instead of passing as a warning.
    const result = spawnSync(
      'cargo',
      ['semver-checks', 'check-release', '-p', crate, '--baseline-rev', tag],
      { cwd: rootDir, encoding: 'utf8' },
    );
    if (result.stdout) process.stdout.write(result.stdout);
    if (result.stderr) process.stderr.write(result.stderr);
    if (result.status === 0) continue;
    if (result.status !== 100) {
      console.error(
        `error: the API diff for ${crate} vs ${tag} could not run (cargo semver-checks tool failure)`,
      );
      return 1;
    }
    if (blocking) {
      console.error(`error: cargo semver-checks reported violations in ${crate} vs ${tag}`);
      return 1;
    }
    console.error(`warning: cargo semver-checks reported violations in ${crate} vs ${tag} (non-blocking)`);
  }
  return 0;
}

function repoRoot() {
  return join(dirname(fileURLToPath(import.meta.url)), '..', '..');
}

// CLI: `--blocking` forces the API diff to block off a tag commit; `--static`
// skips the API diff entirely; `--crate <name>` restricts the diff to named
// publishable crates; `--list-crates` prints the fail-closed changed-crate
// selection as a JSON array for the release matrix. `--static` is
// contradictory with every mode that runs or plans the diff, so those
// combinations are usage errors rather than silently weakened gates.
if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const args = process.argv.slice(2);
  let blocking = false;
  let staticOnly = false;
  let listCrates = false;
  const crates = [];
  for (let index = 0; index < args.length; index += 1) {
    const arg = args[index];
    if (arg === '--blocking') blocking = true;
    else if (arg === '--static') staticOnly = true;
    else if (arg === '--list-crates') listCrates = true;
    else if (arg === '--crate') {
      const value = args[index + 1];
      if (value === undefined || value.startsWith('--')) {
        console.error('Usage: node tooling/semver/check.mjs [--blocking] [--static] [--crate <name>]... [--list-crates]\n--crate requires a crate name');
        process.exit(1);
      }
      crates.push(value);
      index += 1;
    } else if (arg.startsWith('--crate=')) {
      crates.push(arg.slice('--crate='.length));
    } else {
      console.error(
        `Usage: node tooling/semver/check.mjs [--blocking] [--static] [--crate <name>]... [--list-crates]\nunknown argument: ${arg}`,
      );
      process.exit(1);
    }
  }
  if (staticOnly && (blocking || crates.length > 0 || listCrates)) {
    console.error('Usage: node tooling/semver/check.mjs [--blocking] [--static] [--crate <name>]... [--list-crates]\n--static is mutually exclusive with --blocking, --crate and --list-crates');
    process.exit(1);
  }
  if (listCrates && crates.length > 0) {
    console.error('Usage: node tooling/semver/check.mjs [--blocking] [--static] [--crate <name>]... [--list-crates]\n--list-crates and --crate are mutually exclusive');
    process.exit(1);
  }
  process.exit(main(undefined, { blocking, staticOnly, crates, listCrates }));
}
