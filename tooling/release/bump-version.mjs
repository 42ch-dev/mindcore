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
 * Read and validate `bindings/node/package.json` — the Node host that loads the
 * addon — before the first manifest write. An absent package (a fixture, a
 * trimmed tree) answers null; any other read error, or a package without a
 * version, throws, so a failed bump leaves the tree byte-identical.
 *
 * @param {string} root
 * @returns {{ path: string; contents: string } | null}
 */
function readNodePackage(root) {
  const path = join(root, "bindings/node/package.json");
  let contents;
  try {
    contents = readFileSync(path, "utf8");
  } catch (error) {
    if (error.code === "ENOENT") {
      return null;
    }
    throw error;
  }
  if (!/("version"\s*:\s*")[^"]*(")/.test(contents)) {
    throw new Error(`bindings/node/package.json: missing "version"`);
  }
  return { path, contents };
}

/**
 * Pin the Node package at the same version, so the release commit carries one
 * version everywhere.
 *
 * @param {{ path: string; contents: string } | null} nodePackage
 * @param {string} version
 */
function writeNodePackage(nodePackage, version) {
  if (nodePackage === null) {
    return;
  }
  writeFileSync(
    nodePackage.path,
    nodePackage.contents.replace(/("version"\s*:\s*")[^"]*(")/, `$1${version}$2`),
    "utf8",
  );
}

/**
 * Read the optional npm lockfile before the first write. Its root version and
 * the root package entry must stay in lockstep with package.json.
 *
 * @param {string} root
 * @returns {{ path: string; lock: Record<string, any> } | null}
 */
function readNodeLock(root) {
  const path = join(root, "bindings/node/package-lock.json");
  let contents;
  try {
    contents = readFileSync(path, "utf8");
  } catch (error) {
    if (error.code === "ENOENT") {
      return null;
    }
    throw error;
  }
  const lock = JSON.parse(contents);
  if (typeof lock.version !== "string" || typeof lock.packages?.[""]?.version !== "string") {
    throw new Error(`bindings/node/package-lock.json: missing root "version"`);
  }
  return { path, lock };
}

/**
 * Keep the npm lockfile's two root version fields aligned with package.json.
 *
 * @param {{ path: string; lock: Record<string, any> } | null} nodeLock
 * @param {string} version
 */
function writeNodeLock(nodeLock, version) {
  if (nodeLock === null) {
    return;
  }
  nodeLock.lock.version = version;
  nodeLock.lock.packages[""].version = version;
  writeFileSync(nodeLock.path, `${JSON.stringify(nodeLock.lock, null, 2)}\n`, "utf8");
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
  // One rule with next-version: forward-only, except the same-core prerelease move.
  if (resolveNextVersion(current, version, root, { prerelease }) !== version) {
    throw new Error(`Refusing to bump ${current} to ${version}.`);
  }
  // Every read and validation that can refuse the bump happens before the first
  // write, so a rejected bump leaves the Cargo manifests and the Node package as
  // they were.
  const nodePackage = readNodePackage(root);
  const nodeLock = readNodeLock(root);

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
  writeNodePackage(nodePackage, version);
  writeNodeLock(nodeLock, version);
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
