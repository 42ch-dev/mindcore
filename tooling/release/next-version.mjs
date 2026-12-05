#!/usr/bin/env node
/**
 * Resolve the next workspace release version from `[workspace.package] version`.
 *
 * CLI:
 *   node tooling/release/next-version.mjs                       # patch bump of the current version
 *   node tooling/release/next-version.mjs --current             # print the current version
 *   node tooling/release/next-version.mjs <X.Y.Z>               # validate an explicit version
 *   node tooling/release/next-version.mjs <X.Y.Z-pre> --prerelease  # same-core prerelease cut
 *
 * An explicit version must exceed the current one, except before the first
 * release: with no `v*` tag in the repository, the current version is still
 * free, so naming it is how the first release ships.
 *
 * `--prerelease` is the one backward move: a stable workspace to a prerelease of
 * the same core (`0.2.0 -> 0.2.0-alpha.1`), refused once that core is tagged.
 *
 * @module tooling/release/next-version
 */

import { spawnSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

// Strict SemVer 2.0.0: no leading zeros in the core, non-empty identifiers,
// no leading zeros in numeric prerelease identifiers.
const SEMVER_PATTERN =
  /^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)(?:-((?:[0-9A-Za-z-]+)(?:\.[0-9A-Za-z-]+)*))?$/;
const NUMERIC_IDENTIFIER = /^\d+$/;
const LEADING_ZERO_IDENTIFIER = /^0\d/;

/**
 * @typedef {{ major: bigint; minor: bigint; patch: bigint; prerelease: string[] | null }} ParsedVersion
 */

/**
 * @param {string} text
 * @returns {ParsedVersion | null}
 */
export function parseVersion(text) {
  const match = SEMVER_PATTERN.exec(String(text).trim());
  if (!match) {
    return null;
  }
  const prerelease = match[4] === undefined ? null : match[4].split(".");
  if (
    prerelease?.some(
      (id) => NUMERIC_IDENTIFIER.test(id) && LEADING_ZERO_IDENTIFIER.test(id),
    )
  ) {
    return null;
  }
  return {
    major: BigInt(match[1]),
    minor: BigInt(match[2]),
    patch: BigInt(match[3]),
    prerelease,
  };
}

/**
 * SemVer precedence: negative when a < b, 0 when equal, positive when a > b.
 *
 * @param {string} a
 * @param {string} b
 * @returns {number}
 */
export function compareVersions(a, b) {
  const left = parseVersion(a);
  const right = parseVersion(b);
  if (!left || !right) {
    throw new Error(`Cannot compare invalid SemVer: "${a}" vs "${b}"`);
  }
  for (const part of ["major", "minor", "patch"]) {
    if (left[part] !== right[part]) {
      return left[part] < right[part] ? -1 : 1;
    }
  }
  if (left.prerelease === null && right.prerelease === null) {
    return 0;
  }
  // A release outranks any prerelease of the same core.
  if (left.prerelease === null) {
    return 1;
  }
  if (right.prerelease === null) {
    return -1;
  }
  const length = Math.max(left.prerelease.length, right.prerelease.length);
  for (let index = 0; index < length; index += 1) {
    const l = left.prerelease[index];
    const r = right.prerelease[index];
    if (l === undefined) {
      return -1;
    }
    if (r === undefined) {
      return 1;
    }
    if (l === r) {
      continue;
    }
    const lNumeric = NUMERIC_IDENTIFIER.test(l);
    const rNumeric = NUMERIC_IDENTIFIER.test(r);
    if (lNumeric && rNumeric) {
      const leftNumber = BigInt(l);
      const rightNumber = BigInt(r);
      return leftNumber < rightNumber ? -1 : 1;
    }
    // Numeric identifiers rank below alphanumeric ones.
    if (lNumeric) {
      return -1;
    }
    if (rNumeric) {
      return 1;
    }
    return l < r ? -1 : 1;
  }
  return 0;
}

/**
 * The default next version: a prerelease promotes to its core version (the
 * release it announces), while a stable version takes the next patch.
 *
 * @param {string} current
 * @returns {string}
 */
export function patchBump(current) {
  const parsed = parseVersion(current);
  if (!parsed) {
    throw new Error(`Invalid current version: "${current}"`);
  }
  if (parsed.prerelease) {
    return `${parsed.major}.${parsed.minor}.${parsed.patch}`;
  }
  return `${parsed.major}.${parsed.minor}.${parsed.patch + 1n}`;
}

/**
 * Whether any `v*` release tag exists. A repository that cannot answer (not a
 * git checkout, git missing) counts as tagged: the strict rule stays the safe
 * default.
 *
 * @param {string} [root]
 * @returns {boolean}
 */
export function hasReleaseTag(root = repoRoot()) {
  const result = spawnSync("git", ["tag", "--list", "v*"], {
    cwd: root,
    encoding: "utf8",
  });
  return result.status !== 0 || result.stdout.trim() !== "";
}

/**
 * Whether one release tag exists. `git tag --list` here answers for exactly one
 * name, so a `v0.2.0` elsewhere in history does not stand in for the version
 * being cut.
 *
 * Fails closed: a Git that cannot answer (not a repository, no binary, a killed
 * process) throws instead of reporting "no tag", because the guard exists to
 * protect a release that may already have shipped.
 *
 * @param {string} root
 * @param {string} tag
 * @returns {boolean}
 */
export function hasTag(root, tag) {
  // A shallow clone hides tags, so "no v<current> tag" would be an answer the
  // clone cannot give. Ask first, and refuse before reading anything else.
  const shallow = spawnSync("git", ["rev-parse", "--is-shallow-repository"], {
    cwd: root,
    encoding: "utf8",
  });
  if (shallow.status !== 0) {
    throw new Error(
      `could not tell whether this clone is shallow (git rev-parse exited ` +
        `${shallow.status ?? "without a status"}); refusing to rewrite a version whose release ` +
        "state is unknown",
    );
  }
  if (shallow.stdout.trim() === "true") {
    throw new Error(
      `shallow clone: it hides the release tags, so ${tag} cannot be shown to be unreleased. ` +
        "Fetch the full history and the tags (git fetch --unshallow --tags) before cutting",
    );
  }
  const result = spawnSync("git", ["tag", "--list", tag], { cwd: root, encoding: "utf8" });
  if (result.status !== 0) {
    throw new Error(
      `could not read release tags (git tag --list exited ${result.status ?? "without a status"}); ` +
        "refusing to rewrite a version whose release state is unknown",
    );
  }
  return result.stdout.split("\n").includes(tag);
}

/**
 * The `--prerelease` move: a stable workspace version to a prerelease of the same
 * core. The plain rule is forward-only, so it cannot express this one:
 * `0.2.0-alpha.1` is lower than `0.2.0` and would be refused.
 *
 * @param {string} current
 * @param {string} target
 */
export function assertPrereleaseMove(current, target) {
  const next = parseVersion(target);
  if (next === null) {
    throw new Error(`Invalid SemVer: "${target}"`);
  }
  if (next.prerelease === null) {
    throw new Error(
      `--prerelease needs a prerelease target (X.Y.Z-<identifier>); ${target} is a stable version`,
    );
  }
  const stable = parseVersion(current);
  if (stable === null || stable.prerelease !== null) {
    throw new Error(`--prerelease applies to a stable workspace version; ${current} is not one`);
  }
  if (next.major !== stable.major || next.minor !== stable.minor || next.patch !== stable.patch) {
    throw new Error(
      `--prerelease keeps the core: ${current} -> ${target} changes major.minor.patch`,
    );
  }
}

/**
 * The one version rule: an explicit input must be strictly greater than the
 * current version — except before the first release, where the current version
 * is not yet tagged and naming it is how it ships. Otherwise the next patch is
 * the answer.
 *
 * `prerelease` replaces that rule with the same-core move, which no default can
 * express and which names the target: a blank input has no core to keep.
 *
 * @param {string} current
 * @param {string | undefined} input
 * @param {string} [root]
 * @param {{ prerelease?: boolean }} [options]
 * @returns {string}
 */
export function resolveNextVersion(current, input, root = repoRoot(), { prerelease = false } = {}) {
  if (input === undefined || input === "") {
    if (prerelease) {
      throw new Error("--prerelease needs an explicit prerelease version (X.Y.Z-<identifier>)");
    }
    return patchBump(current);
  }
  if (!parseVersion(input)) {
    throw new Error(`Invalid SemVer: "${input}"`);
  }
  if (prerelease) {
    assertPrereleaseMove(current, input);
    // The stable core already shipped: its prerelease would claim the same version
    // line retroactively, after consumers have pinned the release.
    if (hasTag(root, `v${current}`)) {
      throw new Error(
        `v${current} is already released; a prerelease of a released version cannot be cut`,
      );
    }
    return input;
  }
  const order = compareVersions(input, current);
  if (order > 0 || (order === 0 && !hasReleaseTag(root))) {
    return input;
  }
  throw new Error(
    `Version ${input} must be greater than the current workspace version ${current}; ` +
      "equality is allowed only before the first release, when no v* tag exists yet.",
  );
}

/**
 * @returns {string} Repository root; `MINDCORE_REPO_ROOT` overrides it for tests.
 */
export function repoRoot() {
  return (
    process.env.MINDCORE_REPO_ROOT ??
    join(dirname(fileURLToPath(import.meta.url)), "../..")
  );
}

/**
 * Body of the first `[<header>]` table in a Cargo manifest, excluding the header line.
 *
 * @param {string} contents Cargo.toml
 * @param {string} header e.g. "workspace.package"
 * @returns {string}
 */
export function tableBody(contents, header) {
  const opening = `[${header}]\n`;
  const start = contents.indexOf(opening);
  if (start === -1) {
    throw new Error(`Cargo.toml: missing [${header}] section`);
  }
  const rest = contents.slice(start + opening.length);
  const next = rest.search(/^\[/m);
  return next === -1 ? rest : rest.slice(0, next);
}

export function workspacePackageSection(contents) {
  return tableBody(contents, "workspace.package");
}

/**
 * @param {string} root
 * @returns {string}
 */
export function readWorkspaceVersion(root) {
  const contents = readFileSync(join(root, "Cargo.toml"), "utf8");
  const version = workspacePackageSection(contents).match(/^version\s*=\s*"([^"]+)"/m)?.[1];
  if (!version) {
    throw new Error('Cargo.toml: missing [workspace.package] version = "..."');
  }
  return version;
}

/**
 * @param {string[]} argv
 */
function main(argv) {
  const root = repoRoot();
  const current = readWorkspaceVersion(root);

  if (argv.length === 1 && argv[0] === "--current") {
    process.stdout.write(`${current}\n`);
    return;
  }
  const flags = argv.filter((arg) => arg.startsWith("-"));
  const positional = argv.filter((arg) => !arg.startsWith("-"));
  const unknown = flags.filter((flag) => flag !== "--prerelease");
  if (positional.length > 1 || unknown.length > 0) {
    console.error(
      "Usage: node tooling/release/next-version.mjs [--current | [<X.Y.Z>] [--prerelease]]" +
        (unknown.length > 0 ? `\nunknown argument: ${unknown[0]}` : ""),
    );
    process.exit(1);
  }
  if (positional.length === 0 && flags.length === 0) {
    process.stdout.write(`${resolveNextVersion(current)}\n`);
    return;
  }
  // `--prerelease` alone reaches the rule, which then asks for its target.
  process.stdout.write(
    `${resolveNextVersion(current, positional[0], root, { prerelease: flags.includes("--prerelease") })}\n`,
  );
}

if (process.argv[1] && fileURLToPath(import.meta.url) === process.argv[1]) {
  try {
    main(process.argv.slice(2));
  } catch (error) {
    console.error(error instanceof Error ? error.message : String(error));
    process.exit(1);
  }
}
