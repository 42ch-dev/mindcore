#!/usr/bin/env node
/**
 * Bump the workspace version: `[workspace.package] version` in `Cargo.toml`,
 * every workspace member `[[package]]` version in `Cargo.lock`, and every inline
 * `version = "..."` requirement on a path dependency between members.
 *
 * Member manifests take their own version from `version.workspace = true`, but an
 * inline dependency (`{ path = "../mindcore-base", version = "0.1.0" }`) still
 * carries a number whose `^` requirement would reject the bumped version.
 *
 * The plain move is forward-only. `--prerelease` is the one backward step it
 * allows: it walks a stable workspace version to a prerelease of the same core
 * (`0.2.0 -> 0.2.0-alpha.1`), which is the cut an agent prepares.
 *
 * CLI: node tooling/release/bump-version.mjs <X.Y.Z[-pre]> [--prerelease]
 *
 * @module tooling/release/bump-version
 */

import { spawnSync } from "node:child_process";
import { readFileSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import {
  parseVersion,
  readWorkspaceVersion,
  repoRoot,
  resolveNextVersion,
  tableBody,
  workspacePackageSection,
} from "./next-version.mjs";

/**
 * @param {string} contents Cargo.toml
 * @returns {string[]} Member directories relative to the workspace root.
 */
export function parseWorkspaceMembers(contents) {
  const body = tableBody(contents, "workspace").match(/^members\s*=\s*\[([\s\S]*?)\]/m)?.[1];
  if (body === undefined) {
    throw new Error("Cargo.toml: missing [workspace].members array");
  }
  const paths = [...body.replace(/#.*$/gm, "").matchAll(/"([^"]+)"/g)].map(([, path]) => path);
  if (paths.some((path) => /[*?[\]]/.test(path))) {
    throw new Error("Cargo.toml: workspace members must be explicit paths, not globs");
  }
  return paths;
}

/**
 * @param {string} contents A member Cargo.toml.
 * @returns {string}
 */
export function parsePackageName(contents) {
  const name = tableBody(contents, "package").match(/^name\s*=\s*"([^"]+)"/m)?.[1];
  if (!name) {
    throw new Error("Cargo.toml: missing [package].name");
  }
  return name;
}

/**
 * @param {string} contents Cargo.toml
 * @param {string} version
 * @returns {string}
 */
export function replaceWorkspaceVersion(contents, version) {
  const section = workspacePackageSection(contents);
  const pattern = /^version\s*=\s*"[^"]*"/m;
  // Match, not changed-string: a first release keeps the same version text.
  if (!pattern.test(section)) {
    throw new Error('Cargo.toml: missing version = "..." in [workspace.package]');
  }
  return contents.replace(section, () => section.replace(pattern, `version = "${version}"`));
}

/**
 * @param {string} contents Cargo.lock
 * @param {string} packageName
 * @param {string} version
 * @returns {string}
 */
export function replaceLockVersion(contents, packageName, version) {
  const escaped = packageName.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
  const pattern = new RegExp(
    `(\\[\\[package\\]\\]\\nname = "${escaped}"\\nversion = ")[^"]+(")`,
  );
  if (!pattern.test(contents)) {
    throw new Error(`Cargo.lock: missing [[package]] entry for ${packageName}`);
  }
  return contents.replace(pattern, `$1${version}$2`);
}

/**
 * Rewrite the `version` requirement of every inline dependency on a workspace
 * member. A dependency counts as internal when its `path` resolves to a member
 * directory, or when its name is a member package name. External dependencies
 * carry no `path` and are left alone.
 *
 * shortcut: only single-line inline tables are rewritten; a member dependency
 * spread over several lines is left as is.
 *
 * @param {string} contents A member Cargo.toml.
 * @param {{ dir: string; name: string }} self
 * @param {{ dir: string; name: string }[]} members
 * @param {string} version
 * @returns {string}
 */
export function replaceMemberDependencyVersions(contents, self, members, version) {
  const internalDirs = new Set(members.map((member) => resolve(member.dir)));
  return contents.replace(
    /^(\s*)([A-Za-z0-9_-]+)\s*=\s*\{([^}]*)\}(.*)$/gm,
    (line, indent, name, body, tail) => {
      const path = body.match(/(?:^|,)\s*path\s*=\s*"([^"]+)"/)?.[1];
      // A path is what makes a dependency internal; a bare name that happens to
      // match a member is an external crate with the same name.
      if (path === undefined) {
        return line;
      }
      const internal = internalDirs.has(resolve(self.dir, path));
      if (!internal) {
        return line;
      }
      const requirement = /(^|,)(\s*version\s*=\s*)"[^"]*"/;
      if (!requirement.test(body)) {
        return line;
      }
      return `${indent}${name} = {${body.replace(requirement, `$1$2"${version}"`)}}${tail}`;
    },
  );
}

/**
 * The one spelling a version may be written as: no surrounding whitespace, no
 * build metadata, no reordered prerelease identifiers. Every rewrite below uses
 * this string, so what was validated is exactly what lands in the manifests.
 *
 * @param {string} text
 * @returns {string | null}
 */
export function canonicalVersion(text) {
  if (typeof text !== "string" || text === "" || text !== text.trim()) {
    return null;
  }
  const parsed = parseVersion(text);
  if (parsed === null) {
    return null;
  }
  const core = `${parsed.major}.${parsed.minor}.${parsed.patch}`;
  return parsed.prerelease === null ? core : `${core}-${parsed.prerelease.join(".")}`;
}

/**
 * The `--prerelease` move: a stable workspace version to a prerelease of the same
 * core. `resolveNextVersion` is forward-only, so the plain path cannot express it:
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
 * Whether the stable release tag for this version exists. `git tag --list` here
 * answers for exactly one name, so a `v0.2.0` elsewhere in history does not
 * stand in for the version being cut.
 *
 * Fails closed: a Git that cannot answer (not a repository, no binary, a killed
 * process) throws instead of reporting "no tag", because the guard exists to
 * protect a release that may already have shipped.
 *
 * @param {string} root
 * @param {string} tag
 * @returns {boolean}
 */
function isTagged(root, tag) {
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
 * @param {string} root
 * @param {string} target
 * @param {{ prerelease?: boolean }} [options]
 * @returns {{ current: string; members: string[]; version: string }}
 */
export function bumpVersion(root, target, { prerelease = false } = {}) {
  const current = readWorkspaceVersion(root);
  const version = canonicalVersion(target);
  if (version === null) {
    throw new Error(`Invalid or noncanonical version: ${JSON.stringify(target)}`);
  }
  if (prerelease) {
    assertPrereleaseMove(current, version);
    // The stable core already shipped: its prerelease would claim the same version
    // line retroactively, after consumers have pinned the release.
    if (isTagged(root, `v${current}`)) {
      throw new Error(
        `v${current} is already released; a prerelease of a released version cannot be cut`,
      );
    }
  } else if (resolveNextVersion(current, version, root) !== version) {
    // Same rule as next-version: an explicit version must be strictly greater,
    // except equality before the first release (no v* tag yet).
    throw new Error(`Refusing to bump ${current} to ${version}.`);
  }

  const cargoPath = join(root, "Cargo.toml");
  const cargo = readFileSync(cargoPath, "utf8");
  const manifests = parseWorkspaceMembers(cargo).map((memberPath) => {
    const dir = join(root, memberPath);
    const contents = readFileSync(join(dir, "Cargo.toml"), "utf8");
    return { dir, contents, name: parsePackageName(contents) };
  });
  const members = manifests.map((manifest) => manifest.name);

  const lockPath = join(root, "Cargo.lock");
  let lock = readFileSync(lockPath, "utf8");
  for (const member of members) {
    lock = replaceLockVersion(lock, member, version);
  }

  for (const manifest of manifests) {
    const updated = replaceMemberDependencyVersions(manifest.contents, manifest, manifests, version);
    if (updated !== manifest.contents) {
      writeFileSync(join(manifest.dir, "Cargo.toml"), updated, "utf8");
    }
  }

  writeFileSync(cargoPath, replaceWorkspaceVersion(cargo, version), "utf8");
  writeFileSync(lockPath, lock, "utf8");
  return { current, members, version };
}

if (process.argv[1] && fileURLToPath(import.meta.url) === process.argv[1]) {
  const argv = process.argv.slice(2);
  const flags = argv.filter((arg) => arg.startsWith("-"));
  const positional = argv.filter((arg) => !arg.startsWith("-"));
  const unknown = flags.filter((flag) => flag !== "--prerelease");
  if (positional.length !== 1 || unknown.length > 0) {
    console.error(
      `Usage: node tooling/release/bump-version.mjs <X.Y.Z[-pre]> [--prerelease]` +
        (unknown.length > 0 ? `\nunknown argument: ${unknown[0]}` : ""),
    );
    process.exit(1);
  }
  try {
    const { current, members, version } = bumpVersion(repoRoot(), positional[0], {
      prerelease: flags.includes("--prerelease"),
    });
    console.log(
      `Bumped workspace version ${current} -> ${version} (${members.length} lock entries: ${members.join(", ")}).`,
    );
  } catch (error) {
    console.error(error instanceof Error ? error.message : String(error));
    process.exit(1);
  }
}
