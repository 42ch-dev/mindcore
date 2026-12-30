#!/usr/bin/env node
/**
 * Refresh and verify the Native Shell API compatibility record (`nsh-api/`).
 *
 * CLI:
 *   node tooling/release/refresh-nsh-api.mjs            # restore, record, check
 *   node tooling/release/refresh-nsh-api.mjs --check    # check only, no writes
 *
 * Every publishable crate that carries `crates/<crate>/nsh-api/` is processed.
 * The compatibility ledger always starts from the newest stable `v*` tag —
 * prerelease tags are Git-only and never a baseline. A crate that did not exist
 * at that tag (or a repository with no stable tag yet) starts with no
 * `since.txt`, so `record` stamps its entries with the current version.
 *
 * Both modes run `nsh compat check` fail-closed and remove the stray `.nsh/`
 * directory `nsh` generates beside the crate.
 *
 * @module tooling/release/refresh-nsh-api
 */

import { existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { spawnSync } from "node:child_process";
import { fileURLToPath } from "node:url";

import { baselineTag, git, isShallow, SHALLOW_HINT } from "../git/baseline.mjs";
import { PUBLISHABLE } from "../semver/check.mjs";
import { readWorkspaceVersion, repoRoot } from "./next-version.mjs";

/**
 * @param {string} message
 * @param {number} [exitCode]
 */
function fail(message, exitCode = 1) {
  const error = new Error(message);
  error.exitCode = exitCode;
  return error;
}

/**
 * @param {string} root
 * @param {string} crateName
 * @returns {string}
 */
function currentVersion(root, crateName) {
  try {
    return readWorkspaceVersion(root);
  } catch {
    const manifest = readFileSync(join(root, "crates", crateName, "Cargo.toml"), "utf8");
    const version = /\[package\][\s\S]*?^version\s*=\s*"([^"]+)"/m.exec(manifest)?.[1];
    if (!version) {
      throw fail(`cannot read the workspace or ${crateName} crate version`);
    }
    return version;
  }
}

/**
 * @param {string} root
 * @param {string[]} args
 */
function runNsh(root, args) {
  const result = spawnSync("nsh", args, {
    cwd: root,
    env: { ...process.env, SQLX_OFFLINE: "true" },
    encoding: "utf8",
    maxBuffer: 64 * 1024 * 1024,
  });
  if (result.error) {
    throw fail(`nsh ${args.join(" ")} failed to start: ${result.error.message}`);
  }
  if (result.status !== 0) {
    const detail = (result.stderr ?? "").trim();
    throw fail(
      `nsh ${args.join(" ")} exited ${result.status}${detail ? `: ${detail}` : ""}`,
      result.status ?? 1,
    );
  }
}

/**
 * Reset the compatibility ledger to the stable baseline before `record`.
 *
 * @param {string} root
 * @param {string} crateDir
 * @param {string} crateRoot
 */
function restoreSince(root, crateDir, crateRoot) {
  const sincePath = join(crateRoot, "nsh-api", "since.txt");
  const tag = baselineTag(root);
  if (tag === null) {
    if (isShallow(root)) {
      throw fail(
        `no stable baseline tag in a shallow clone; refusing to discard ${crateDir}/nsh-api/since.txt. ${SHALLOW_HINT}`,
      );
    }
    const inside = git(root, ["rev-parse", "--is-inside-work-tree"]);
    if (inside === null || inside.trim() !== "true") {
      throw fail(
        `cannot read the git repository at ${root}; refusing to reset ${crateDir}/nsh-api/since.txt`,
      );
    }
    const tags = git(root, ["tag", "--list", "v*"]);
    if (tags === null) {
      throw fail(
        `cannot read git tags at ${root}; refusing to reset ${crateDir}/nsh-api/since.txt`,
      );
    }
    rmSync(sincePath, { force: true });
    console.log(`refresh-nsh-api: no stable baseline tag; ${crateDir} starts at the current version`);
    return;
  }

  const listed = git(root, ["ls-tree", "--name-only", tag, "--", crateDir]);
  if (listed === null) {
    throw fail(`cannot inspect ${crateDir} at baseline ${tag}`);
  }
  if (listed.trim() === "") {
    rmSync(sincePath, { force: true });
    console.log(`refresh-nsh-api: ${crateDir} is new since ${tag}; starting at the current version`);
    return;
  }

  const baseline = git(root, ["show", `${tag}:${crateDir}/nsh-api/since.txt`]);
  if (baseline === null) {
    throw fail(`baseline ${tag} has ${crateDir} but no ${crateDir}/nsh-api/since.txt`);
  }
  mkdirSync(dirname(sincePath), { recursive: true });
  writeFileSync(sincePath, baseline, "utf8");
  console.log(`refresh-nsh-api: restored ${crateDir}/nsh-api/since.txt from ${tag}`);
}

function main(argv) {
  const checkOnly = argv.length === 1 && argv[0] === "--check";
  if (!checkOnly && argv.length > 0) {
    console.error("Usage: node tooling/release/refresh-nsh-api.mjs [--check]");
    process.exitCode = 1;
    return;
  }

  const root = repoRoot();
  const crates = PUBLISHABLE.filter((name) =>
    existsSync(join(root, "crates", name, "nsh-api")),
  );
  if (crates.length === 0) {
    console.log("refresh-nsh-api: no publishable crate carries nsh-api/");
    return;
  }

  const version = currentVersion(root, crates[0]);
  const kind = version.includes("-") ? "prerelease" : "stable";

  for (const name of crates) {
    const crateDir = `crates/${name}`;
    const crateRoot = join(root, crateDir);
    const label = `${crateDir} (${kind} ${version})`;
    console.log(`refresh-nsh-api: ${checkOnly ? "check" : "refresh"} ${label}`);
    try {
      if (checkOnly) {
        try {
          runNsh(root, ["compat", "check", crateDir]);
        } finally {
          rmSync(join(crateRoot, ".nsh"), { recursive: true, force: true });
        }
        continue;
      }
      try {
        restoreSince(root, crateDir, crateRoot);
        runNsh(root, ["compat", "record", crateDir]);
        rmSync(join(crateRoot, ".nsh"), { recursive: true, force: true });
        runNsh(root, ["compat", "check", crateDir]);
      } finally {
        rmSync(join(crateRoot, ".nsh"), { recursive: true, force: true });
      }
    } catch (error) {
      console.error(`refresh-nsh-api: ${error instanceof Error ? error.message : String(error)}`);
      process.exitCode = error?.exitCode ?? 1;
      return;
    }
  }
}

if (process.argv[1] && fileURLToPath(import.meta.url) === process.argv[1]) {
  main(process.argv.slice(2));
}
