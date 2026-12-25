#!/usr/bin/env node
/**
 * Bump the workspace version: `[workspace.package] version` in `Cargo.toml`,
 * every workspace member `[[package]]` version in `Cargo.lock`, every inline
 * `version = "..."` requirement on a path dependency between members, and
 * internal workspace path dependencies in Native Shell consumer manifests and
 * lockfiles when present.
 *
 * Member manifests take their own version from `version.workspace = true`, but an
 * inline dependency (`{ path = "../mindcore-base", version = "0.1.0" }`) still
 * carries a number whose `^` requirement would reject the bumped version.
 *
 * A prerelease target (`X.Y.Z-<identifier>`) is inferred from its `-` suffix:
 * when it shares the workspace `major.minor.patch` core, it may move an
 * untagged stable workspace to a prerelease of that core
 * (`0.2.0 -> 0.2.0-alpha.1`) or advance a prerelease workspace to a strictly
 * higher prerelease of that core (`0.2.0-alpha.1 -> 0.2.0-rc.1`). A higher-core
 * prerelease follows the forward-only rule (`0.1.0 -> 0.2.0-rc.1`). The
 * `--prerelease` flag stays supported to enforce same-core prerelease targets.
 *
 * CLI: node tooling/release/bump-version.mjs <X.Y.Z[-pre]> [--prerelease]
 *
 * @module tooling/release/bump-version
 */

import { existsSync, readFileSync, writeFileSync } from "node:fs";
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

/** Native Shell consumer directories relative to the workspace root. */
export const NSH_APP_DIRS = ["fixtures/native-shell-consumer", "apps/mind-viewer"];

/**
 * Rewrite internal workspace path dependency versions in a Native Shell
 * manifest (`nsh.json`). External registry dependencies (without `path`) and
 * paths outside `internalDirs` are left untouched.
 *
 * @param {string} raw
 * @param {string} appDir
 * @param {Set<string>} internalDirs Resolved absolute paths to workspace member directories.
 * @param {string} version
 * @param {string} [label] Path shown in parse errors.
 * @returns {string}
 */
export function replaceNshManifestVersions(
  raw,
  appDir,
  internalDirs,
  version,
  label = "nsh.json",
) {
  let parsed;
  try {
    parsed = JSON.parse(raw);
  } catch (error) {
    throw new Error(
      `${label}: invalid JSON (${error instanceof Error ? error.message : String(error)})`,
    );
  }
  if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
    throw new Error(`${label}: expected a JSON object`);
  }
  let changed = false;
  if (
    parsed.dependencies &&
    typeof parsed.dependencies === "object" &&
    !Array.isArray(parsed.dependencies)
  ) {
    for (const spec of Object.values(parsed.dependencies)) {
      if (
        spec &&
        typeof spec === "object" &&
        !Array.isArray(spec) &&
        typeof spec.path === "string" &&
        typeof spec.version === "string" &&
        internalDirs.has(resolve(appDir, spec.path))
      ) {
        const next = spec.version.startsWith("^") ? `^${version}` : version;
        if (spec.version !== next) {
          spec.version = next;
          changed = true;
        }
      }
    }
  }
  if (!changed) {
    return raw;
  }
  return JSON.stringify(parsed, null, 2) + (raw.endsWith("\n") ? "\n" : "");
}

/**
 * Rewrite internal workspace path package versions in a Native Shell lockfile
 * (`nsh.lock`). External registry packages (`source` set or without `path`)
 * and paths outside `internalDirs` are left untouched.
 *
 * @param {string} raw
 * @param {string} appDir
 * @param {Set<string>} internalDirs Resolved absolute paths to workspace member directories.
 * @param {string} version
 * @param {string} [label] Path shown in parse errors.
 * @returns {string}
 */
export function replaceNshLockVersions(raw, appDir, internalDirs, version, label = "nsh.lock") {
  let parsed;
  try {
    parsed = JSON.parse(raw);
  } catch (error) {
    throw new Error(
      `${label}: invalid JSON (${error instanceof Error ? error.message : String(error)})`,
    );
  }
  if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
    throw new Error(`${label}: expected a JSON object`);
  }
  let changed = false;
  if (Array.isArray(parsed.packages)) {
    for (const pkg of parsed.packages) {
      if (
        pkg &&
        typeof pkg === "object" &&
        !Array.isArray(pkg) &&
        typeof pkg.path === "string" &&
        typeof pkg.version === "string" &&
        !pkg.source &&
        internalDirs.has(resolve(appDir, pkg.path))
      ) {
        if (pkg.version !== version) {
          pkg.version = version;
          changed = true;
        }
      }
    }
  }
  if (!changed) {
    return raw;
  }
  return JSON.stringify(parsed, null, 2) + (raw.endsWith("\n") ? "\n" : "");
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
  // write, so a rejected bump leaves the Cargo manifests, the lockfile, and any
  // Native Shell consumer manifests/lockfiles as they were.
  const cargoPath = join(root, "Cargo.toml");
  const cargo = readFileSync(cargoPath, "utf8");
  const manifests = parseWorkspaceMembers(cargo).map((memberPath) => {
    const dir = join(root, memberPath);
    const contents = readFileSync(join(dir, "Cargo.toml"), "utf8");
    return { dir, contents, name: parsePackageName(contents) };
  });
  const members = manifests.map((manifest) => manifest.name);
  const internalDirs = new Set(manifests.map((manifest) => resolve(manifest.dir)));

  const lockPath = join(root, "Cargo.lock");
  let lock = readFileSync(lockPath, "utf8");
  for (const member of members) {
    lock = replaceLockVersion(lock, member, version);
  }

  const nextCargo = replaceWorkspaceVersion(cargo, version);
  const memberUpdates = manifests
    .map((manifest) => ({
      path: join(manifest.dir, "Cargo.toml"),
      before: manifest.contents,
      after: replaceMemberDependencyVersions(manifest.contents, manifest, manifests, version),
    }))
    .filter((entry) => entry.after !== entry.before);

  const nshUpdates = [];
  for (const relDir of NSH_APP_DIRS) {
    const appDir = join(root, relDir);
    for (const [filename, replacer] of [
      ["nsh.json", replaceNshManifestVersions],
      ["nsh.lock", replaceNshLockVersions],
    ]) {
      const filePath = join(appDir, filename);
      if (!existsSync(filePath)) {
        continue;
      }
      const before = readFileSync(filePath, "utf8");
      const after = replacer(before, appDir, internalDirs, version, `${relDir}/${filename}`);
      if (after !== before) {
        nshUpdates.push({ path: filePath, after });
      }
    }
  }

  for (const update of memberUpdates) {
    writeFileSync(update.path, update.after, "utf8");
  }
  for (const update of nshUpdates) {
    writeFileSync(update.path, update.after, "utf8");
  }

  writeFileSync(cargoPath, nextCargo, "utf8");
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
