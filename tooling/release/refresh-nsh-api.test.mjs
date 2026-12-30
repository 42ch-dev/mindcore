import assert from "node:assert/strict";
import {
  chmodSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  realpathSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { spawnSync } from "node:child_process";
import { after, describe, it } from "node:test";
import { fileURLToPath } from "node:url";

const SCRIPT_DIR = dirname(fileURLToPath(import.meta.url));
const SCRIPT = join(SCRIPT_DIR, "refresh-nsh-api.mjs");

const BASELINE_NSHM =
  "# The version of mindcore-nshm that first offered each declaration.\n" +
  "mindcore.d.ts: BaselineSymbol 0.5.0\n";
const BASELINE_EMBED =
  "# The version of mindcore-embed-nshm that first offered each declaration.\n" +
  "mindcore-embed.d.ts: BaselineEmbed 0.5.0\n";
const PROVISIONAL_NSHM =
  "# provisional\nmindcore.d.ts: ProvisionalSymbol 0.6.0-rc.1\n";
const PROVISIONAL_EMBED =
  "# provisional\nmindcore-embed.d.ts: ProvisionalEmbed 0.6.0-rc.1\n";

// No `${` or backticks in the fake CLI: it lives inside a String.raw template.
const FAKE_NSH = String.raw`#!/usr/bin/env node
import { appendFileSync, existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';

const argv = process.argv.slice(2);
const cwd = process.cwd();
const crateDir = argv[2];
const sincePath = join(cwd, crateDir, 'nsh-api', 'since.txt');
const nshDir = join(cwd, crateDir, '.nsh');
const nshDirBefore = existsSync(nshDir);
const logPath = process.env.FAKE_NSH_LOG;

function workspaceVersion() {
  const text = readFileSync(join(cwd, 'Cargo.toml'), 'utf8');
  const match = /\[workspace\.package\][\s\S]*?^version\s*=\s*"([^"]+)"/m.exec(text);
  if (!match) throw new Error('fixture Cargo.toml has no [workspace.package] version');
  return match[1];
}

function newEntry(version) {
  const name = crateDir.split('/').pop();
  const file = name === 'mindcore-embed-nshm' ? 'mindcore-embed.d.ts' : 'mindcore.d.ts';
  return file + ': PreviewSurface ' + version;
}

function log() {
  const sinceExists = existsSync(sincePath);
  const record = {
    argv,
    cwd,
    crateDir,
    SQLX_OFFLINE: process.env.SQLX_OFFLINE ?? null,
    sinceExists,
    since: sinceExists ? readFileSync(sincePath, 'utf8') : null,
    nshDirExists: nshDirBefore,
  };
  appendFileSync(logPath, JSON.stringify(record) + '\n');
}

if (argv[0] === 'compat' && argv[1] === 'record') {
  mkdirSync(nshDir, { recursive: true });
  writeFileSync(join(nshDir, 'types.d.ts'), '// stray\n');
  log();
  if (process.env.FAKE_NSH_RECORD_EXIT) {
    process.stderr.write('fake nsh record failure\n');
    process.exit(Number(process.env.FAKE_NSH_RECORD_EXIT));
  }
  const version = workspaceVersion();
  const existing = existsSync(sincePath) ? readFileSync(sincePath, 'utf8') : '';
  const entry = newEntry(version);
  const entries = existing
    .split('\n')
    .filter((line) => line.trim() !== '' && !line.startsWith('#'));
  let body;
  if (existing.length === 0) {
    body = '# header\n' + entry + '\n';
  } else {
    const suffix = entries.includes(entry) ? '' : entry + '\n';
    body = existing.replace(/\s*$/, '') + '\n' + suffix;
  }
  mkdirSync(join(cwd, crateDir, 'nsh-api'), { recursive: true });
  writeFileSync(sincePath, body);
  process.exit(0);
}

if (argv[0] === 'compat' && argv[1] === 'check') {
  mkdirSync(nshDir, { recursive: true });
  writeFileSync(join(nshDir, 'types.d.ts'), '// stray\n');
  log();
  if (process.env.FAKE_NSH_CHECK_EXIT) {
    process.stderr.write('fake nsh check failure\n');
    process.exit(Number(process.env.FAKE_NSH_CHECK_EXIT));
  }
  process.exit(0);
}

process.stderr.write('fake nsh: unsupported command ' + argv.join(' ') + '\n');
process.exit(64);
`;

/** @type {string[]} */
const tempDirs = [];

after(() => {
  for (const dir of tempDirs) {
    rmSync(dir, { recursive: true, force: true });
  }
});

/**
 * @param {string} path
 * @param {string} content
 */
function writeFile(path, content) {
  mkdirSync(dirname(path), { recursive: true });
  writeFileSync(path, content);
}

/**
 * @param {string} root
 * @param {string[]} args
 */
function git(root, args) {
  const result = spawnSync("git", args, { cwd: root, encoding: "utf8" });
  assert.equal(result.status, 0, `git ${args.join(" ")}: ${result.stderr}`);
  return result.stdout;
}

/**
 * @param {string} root
 * @param {string} version
 */
function writeCargoToml(root, version) {
  writeFile(
    join(root, "Cargo.toml"),
    `[workspace]
resolver = "2"
members = ["crates/mindcore-nshm", "crates/mindcore-embed-nshm"]

[workspace.package]
version = "${version}"
edition = "2021"
`,
  );
}

/**
 * Build a throwaway Git repository with two publishable NSHM crates, a stable
 * baseline tag, and a later provisional commit.
 *
 * @param {{
 *   version?: string;
 *   embedAtBaseline?: boolean;
 *   missingBaselineSince?: boolean;
 *   provisionalNshm?: string;
 *   provisionalEmbed?: string;
 *   prereleaseTag?: { tag: string; nshm: string; embed: string } | null;
 * }} [options]
 */
function makeRepo({
  version = "0.6.0",
  embedAtBaseline = true,
  missingBaselineSince = false,
  provisionalNshm = PROVISIONAL_NSHM,
  provisionalEmbed = PROVISIONAL_EMBED,
  prereleaseTag = null,
} = {}) {
  const dir = mkdtempSync(join(tmpdir(), "mindcore-refresh-"));
  tempDirs.push(dir);
  const root = join(dir, "repo");
  const bin = join(dir, "bin");
  const log = join(dir, "fake-nsh.log");
  mkdirSync(join(root, "crates"), { recursive: true });
  mkdirSync(bin, { recursive: true });
  writeFileSync(join(bin, "nsh"), FAKE_NSH);
  chmodSync(join(bin, "nsh"), 0o755);

  writeCargoToml(root, "0.5.0");
  if (!missingBaselineSince) {
    writeFile(join(root, "crates/mindcore-nshm/nsh-api/since.txt"), BASELINE_NSHM);
  }
  writeFile(
    join(root, "crates/mindcore-nshm/nsh-api/types/mindcore.d.ts"),
    "export interface Baseline {}\n",
  );
  if (embedAtBaseline) {
    writeFile(join(root, "crates/mindcore-embed-nshm/nsh-api/since.txt"), BASELINE_EMBED);
    writeFile(
      join(root, "crates/mindcore-embed-nshm/nsh-api/types/mindcore-embed.d.ts"),
      "export interface BaselineEmbed {}\n",
    );
  }

  git(root, ["init", "--quiet", "--initial-branch", "main"]);
  for (const [key, value] of [
    ["user.name", "release-test"],
    ["user.email", "release-test@example.invalid"],
    ["commit.gpgsign", "false"],
    ["tag.gpgsign", "false"],
  ]) {
    git(root, ["config", key, value]);
  }
  git(root, ["add", "--all"]);
  git(root, ["commit", "--quiet", "-m", "chore: baseline"]);
  git(root, ["tag", "v0.5.0"]);

  writeCargoToml(root, version);
  writeFile(join(root, "crates/mindcore-nshm/nsh-api/since.txt"), provisionalNshm);
  writeFile(join(root, "crates/mindcore-embed-nshm/nsh-api/since.txt"), provisionalEmbed);
  git(root, ["add", "--all"]);
  git(root, ["commit", "--quiet", "-m", "chore: provisional"]);

  if (prereleaseTag) {
    writeFile(join(root, "crates/mindcore-nshm/nsh-api/since.txt"), prereleaseTag.nshm);
    writeFile(join(root, "crates/mindcore-embed-nshm/nsh-api/since.txt"), prereleaseTag.embed);
    git(root, ["add", "--all"]);
    git(root, ["commit", "--quiet", "-m", "chore: prerelease"]);
    git(root, ["tag", prereleaseTag.tag]);
    writeFile(join(root, "crates/mindcore-nshm/nsh-api/since.txt"), provisionalNshm);
    writeFile(join(root, "crates/mindcore-embed-nshm/nsh-api/since.txt"), provisionalEmbed);
    git(root, ["add", "--all"]);
    git(root, ["commit", "--quiet", "-m", "chore: provisional again"]);
  }

  return { dir, root, bin, log };
}

/**
 * @param {{ root: string; bin: string }} repo
 * @returns {{ root: string; bin: string; log: string }}
 */
function shallowClone(repo) {
  const parent = mkdtempSync(join(tmpdir(), "mindcore-shallow-"));
  tempDirs.push(parent);
  const root = join(parent, "repo");
  git(parent, [
    "clone",
    "--quiet",
    "--depth",
    "1",
    "--branch",
    "main",
    `file://${repo.root}`,
    root,
  ]);
  return { root, bin: repo.bin, log: join(parent, "fake-nsh.log") };
}

/**
 * @param {{ root: string; bin: string; log: string }} repo
 * @param {string[]} [args]
 * @param {Record<string, string>} [env]
 */
function runScript(repo, args = [], env = {}) {
  return spawnSync(process.execPath, [SCRIPT, ...args], {
    cwd: repo.root,
    env: {
      ...process.env,
      MINDCORE_REPO_ROOT: repo.root,
      PATH: `${repo.bin}:${process.env.PATH}`,
      FAKE_NSH_LOG: repo.log,
      ...env,
    },
    encoding: "utf8",
  });
}

/**
 * @param {{ log: string }} repo
 */
function readLog(repo) {
  if (!existsSync(repo.log)) return [];
  return readFileSync(repo.log, "utf8")
    .split("\n")
    .filter((line) => line.trim() !== "")
    .map((line) => JSON.parse(line));
}

/**
 * @param {Record<string, unknown>[]} entries
 * @param {string} [crateDir]
 */
function entriesFor(entries, crateDir = "crates/mindcore-nshm") {
  return entries.filter((entry) => entry.crateDir === crateDir);
}

/**
 * @param {string} text
 */
function nonCommentLines(text) {
  return text.split("\n").filter((line) => line.trim() !== "" && !line.startsWith("#"));
}

describe("refresh-nsh-api", () => {
  it("restores the baseline since.txt before record and keeps every baseline entry", () => {
    const repo = makeRepo();
    const baseline = git(repo.root, [
      "show",
      "v0.5.0:crates/mindcore-nshm/nsh-api/since.txt",
    ]);

    const result = runScript(repo);
    assert.equal(result.status, 0, result.stderr);

    const log = readLog(repo);
    const nshm = entriesFor(log);
    const record = nshm.find((entry) => entry.argv[1] === "record");
    const check = nshm.find((entry) => entry.argv[1] === "check");
    assert.ok(record, "record must run");
    assert.ok(check, "check must run");
    assert.deepEqual(record.argv, ["compat", "record", "crates/mindcore-nshm"]);
    assert.equal(record.cwd, realpathSync(repo.root));
    assert.equal(record.SQLX_OFFLINE, "true");
    assert.equal(record.sinceExists, true);
    assert.equal(record.since, baseline);
    assert.equal(record.nshDirExists, false);
    assert.deepEqual(check.argv, ["compat", "check", "crates/mindcore-nshm"]);
    assert.equal(check.SQLX_OFFLINE, "true");
    assert.equal(check.nshDirExists, false, "the record's stray .nsh/ must be removed before check");
    assert.ok(log.indexOf(record) < log.indexOf(check), "record must precede check");

    const finalText = readFileSync(
      join(repo.root, "crates/mindcore-nshm/nsh-api/since.txt"),
      "utf8",
    );
    const finalLines = nonCommentLines(finalText);
    for (const line of nonCommentLines(baseline)) {
      assert.ok(finalLines.includes(line), `baseline entry lost: ${line}`);
    }
    assert.ok(finalLines.includes("mindcore.d.ts: PreviewSurface 0.6.0"));
    const finalEmbed = nonCommentLines(
      readFileSync(join(repo.root, "crates/mindcore-embed-nshm/nsh-api/since.txt"), "utf8"),
    );
    assert.ok(finalEmbed.includes("mindcore-embed.d.ts: PreviewSurface 0.6.0"));
  });

  it("removes a provisional since.txt for a crate absent at the baseline tag", () => {
    const repo = makeRepo({ embedAtBaseline: false });

    const result = runScript(repo);
    assert.equal(result.status, 0, result.stderr);

    const log = readLog(repo);
    const record = entriesFor(log, "crates/mindcore-embed-nshm").find(
      (entry) => entry.argv[1] === "record",
    );
    assert.ok(record, "record must run for the new crate");
    assert.equal(record.sinceExists, false, "provisional since.txt must be removed first");
    assert.equal(record.since, null);

    const finalText = readFileSync(
      join(repo.root, "crates/mindcore-embed-nshm/nsh-api/since.txt"),
      "utf8",
    );
    assert.ok(nonCommentLines(finalText).includes("mindcore-embed.d.ts: PreviewSurface 0.6.0"));
    assert.doesNotMatch(finalText, /ProvisionalEmbed/);

    const baseline = git(repo.root, [
      "show",
      "v0.5.0:crates/mindcore-nshm/nsh-api/since.txt",
    ]);
    assert.equal(entriesFor(log)[0].since, baseline, "an existing crate still restores its baseline");
  });

  it("removes a provisional since.txt when no stable baseline tag exists", () => {
    const repo = makeRepo();
    git(repo.root, ["tag", "-d", "v0.5.0"]);

    const result = runScript(repo);
    assert.equal(result.status, 0, result.stderr);

    const record = entriesFor(readLog(repo)).find((entry) => entry.argv[1] === "record");
    assert.equal(record.sinceExists, false);
    assert.equal(record.since, null);
  });

  it("fails closed when git cannot read the repository instead of deleting since.txt", () => {
    const repo = makeRepo();
    rmSync(join(repo.root, ".git"), { recursive: true, force: true });
    const before = readFileSync(
      join(repo.root, "crates/mindcore-nshm/nsh-api/since.txt"),
      "utf8",
    );

    const result = runScript(repo);
    assert.notEqual(result.status, 0);
    assert.match(result.stderr, /git|repository/i);
    assert.equal(
      readFileSync(join(repo.root, "crates/mindcore-nshm/nsh-api/since.txt"), "utf8"),
      before,
      "the provisional since.txt must not be deleted",
    );
    assert.equal(readLog(repo).length, 0, "nsh must not run");
  });

  it("fails closed in a shallow clone when the stable baseline tag is hidden", () => {
    const repo = makeRepo();
    const shallow = shallowClone(repo);
    assert.equal(git(shallow.root, ["tag", "--list"]).trim(), "");
    const before = readFileSync(
      join(shallow.root, "crates/mindcore-nshm/nsh-api/since.txt"),
      "utf8",
    );

    const result = runScript(shallow);
    assert.notEqual(result.status, 0);
    assert.match(result.stderr, /shallow/i);
    assert.match(result.stderr, /fetch-depth: 0/);
    assert.equal(
      readFileSync(join(shallow.root, "crates/mindcore-nshm/nsh-api/since.txt"), "utf8"),
      before,
      "the provisional since.txt must not be deleted",
    );
    assert.equal(readLog(shallow).length, 0, "nsh must not run");
  });

  it("fails closed when the baseline crate exists but has no nsh-api/since.txt", () => {
    const repo = makeRepo({ missingBaselineSince: true });
    const before = readFileSync(
      join(repo.root, "crates/mindcore-nshm/nsh-api/since.txt"),
      "utf8",
    );

    const result = runScript(repo);
    assert.notEqual(result.status, 0);
    assert.match(result.stderr, /baseline v0\.5\.0/);
    assert.match(result.stderr, /since\.txt/);
    assert.equal(
      readFileSync(join(repo.root, "crates/mindcore-nshm/nsh-api/since.txt"), "utf8"),
      before,
      "the provisional since.txt must not be silently deleted or re-recorded",
    );
    assert.equal(readLog(repo).length, 0, "record must not run");
  });

  it("removes the stray .nsh/ directory after success", () => {
    const repo = makeRepo();

    const result = runScript(repo);
    assert.equal(result.status, 0, result.stderr);
    assert.equal(existsSync(join(repo.root, "crates/mindcore-nshm/.nsh")), false);
    assert.equal(existsSync(join(repo.root, "crates/mindcore-embed-nshm/.nsh")), false);
  });

  it("fails closed when compat check exits 1 and still removes .nsh/", () => {
    const repo = makeRepo();

    const result = runScript(repo, [], { FAKE_NSH_CHECK_EXIT: "1" });
    assert.equal(result.status, 1);
    assert.match(result.stderr, /fake nsh check failure/);
    assert.equal(existsSync(join(repo.root, "crates/mindcore-nshm/.nsh")), false);
    assert.equal(existsSync(join(repo.root, "crates/mindcore-embed-nshm/.nsh")), false);
  });

  it("propagates a compat check exit 2 and still removes .nsh/", () => {
    const repo = makeRepo();

    const result = runScript(repo, [], { FAKE_NSH_CHECK_EXIT: "2" });
    assert.equal(result.status, 2);
    assert.match(result.stderr, /fake nsh check failure/);
    assert.equal(existsSync(join(repo.root, "crates/mindcore-nshm/.nsh")), false);
  });

  it("fails closed when compat record exits non-zero and skips check", () => {
    const repo = makeRepo();

    const result = runScript(repo, [], { FAKE_NSH_RECORD_EXIT: "1" });
    assert.equal(result.status, 1);
    assert.match(result.stderr, /fake nsh record failure/);
    const log = readLog(repo);
    assert.equal(log.length, 1);
    assert.equal(log[0].argv[1], "record");
    assert.equal(existsSync(join(repo.root, "crates/mindcore-nshm/.nsh")), false);
  });

  it("ignores prerelease tags, stamps the prerelease version and still runs check", () => {
    const rc = "# rc\nmindcore.d.ts: ReleaseCandidateOnly 0.6.0-rc.1\n";
    const rcEmbed = "# rc\nmindcore-embed.d.ts: ReleaseCandidateOnly 0.6.0-rc.1\n";
    const repo = makeRepo({
      version: "0.6.0-rc.1",
      prereleaseTag: { tag: "v0.6.0-rc.1", nshm: rc, embed: rcEmbed },
    });
    const baseline = git(repo.root, [
      "show",
      "v0.5.0:crates/mindcore-nshm/nsh-api/since.txt",
    ]);

    const result = runScript(repo);
    assert.equal(result.status, 0, result.stderr);

    const log = readLog(repo);
    const nshm = entriesFor(log);
    const record = nshm.find((entry) => entry.argv[1] === "record");
    const check = nshm.find((entry) => entry.argv[1] === "check");
    assert.equal(record.since, baseline, "the stable baseline tag must win over the prerelease tag");
    assert.ok(check, "check must run for a prerelease too");

    const finalText = readFileSync(
      join(repo.root, "crates/mindcore-nshm/nsh-api/since.txt"),
      "utf8",
    );
    const lines = nonCommentLines(finalText);
    assert.ok(lines.includes("mindcore.d.ts: BaselineSymbol 0.5.0"));
    assert.ok(lines.includes("mindcore.d.ts: PreviewSurface 0.6.0-rc.1"));
    assert.doesNotMatch(finalText, /ProvisionalSymbol|ReleaseCandidateOnly/);
  });

  it("fails closed on a failing prerelease compat check", () => {
    const rc = "# rc\nmindcore.d.ts: ReleaseCandidateOnly 0.6.0-rc.1\n";
    const repo = makeRepo({
      version: "0.6.0-rc.1",
      prereleaseTag: { tag: "v0.6.0-rc.1", nshm: rc, embed: rc },
    });

    const result = runScript(repo, [], { FAKE_NSH_CHECK_EXIT: "1" });
    assert.notEqual(result.status, 0);
    assert.match(result.stderr, /fake nsh check failure/);
    assert.equal(existsSync(join(repo.root, "crates/mindcore-nshm/.nsh")), false);
  });

  it("re-records a stable target from the stable baseline and stamps the stable version", () => {
    const repo = makeRepo({ version: "0.6.0" });

    const result = runScript(repo);
    assert.equal(result.status, 0, result.stderr);

    const finalText = readFileSync(
      join(repo.root, "crates/mindcore-nshm/nsh-api/since.txt"),
      "utf8",
    );
    const lines = nonCommentLines(finalText);
    assert.ok(lines.includes("mindcore.d.ts: BaselineSymbol 0.5.0"));
    assert.ok(lines.includes("mindcore.d.ts: PreviewSurface 0.6.0"));
    assert.doesNotMatch(finalText, /ProvisionalSymbol|0\.6\.0-rc\.1/);
  });

  it("--check runs only compat check and mutates no since.txt", () => {
    const repo = makeRepo();
    const beforeNshm = readFileSync(
      join(repo.root, "crates/mindcore-nshm/nsh-api/since.txt"),
      "utf8",
    );
    const beforeEmbed = readFileSync(
      join(repo.root, "crates/mindcore-embed-nshm/nsh-api/since.txt"),
      "utf8",
    );

    const result = runScript(repo, ["--check"]);
    assert.equal(result.status, 0, result.stderr);

    const log = readLog(repo);
    assert.equal(log.length, 2);
    assert.ok(log.every((entry) => entry.argv[1] === "check"));
    assert.deepEqual(
      log.map((entry) => entry.crateDir).sort(),
      ["crates/mindcore-embed-nshm", "crates/mindcore-nshm"],
    );
    assert.ok(log.every((entry) => entry.SQLX_OFFLINE === "true"));
    assert.equal(
      readFileSync(join(repo.root, "crates/mindcore-nshm/nsh-api/since.txt"), "utf8"),
      beforeNshm,
    );
    assert.equal(
      readFileSync(join(repo.root, "crates/mindcore-embed-nshm/nsh-api/since.txt"), "utf8"),
      beforeEmbed,
    );
    assert.equal(existsSync(join(repo.root, "crates/mindcore-nshm/.nsh")), false);
    assert.equal(existsSync(join(repo.root, "crates/mindcore-embed-nshm/.nsh")), false);
  });

  it("--check fails closed on a non-zero compat check", () => {
    const repo = makeRepo();

    const result = runScript(repo, ["--check"], { FAKE_NSH_CHECK_EXIT: "1" });
    assert.equal(result.status, 1);
    assert.match(result.stderr, /fake nsh check failure/);
    assert.equal(existsSync(join(repo.root, "crates/mindcore-nshm/.nsh")), false);
  });

  it("rejects unknown arguments without running nsh", () => {
    const repo = makeRepo();

    const result = runScript(repo, ["--bogus"]);
    assert.notEqual(result.status, 0);
    assert.match(result.stderr, /Usage:/);
    assert.equal(readLog(repo).length, 0);
  });
});
