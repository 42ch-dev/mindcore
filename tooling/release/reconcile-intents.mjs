#!/usr/bin/env node
// Backfill release bookkeeping for a release that died mid-chain.
//
// `prepare` binds every stable version to one merge commit with `release-v<version>`, and
// `tag-sqlite` records `migrations-v<version>` once `mindcore-sqlite` reached the registry.
// A run killed between those two steps leaves an intent with no migration record; a run
// killed before the SQLite upload leaves an intent for a version that never shipped. Both
// are resolved here, before a new version is bound, so later checks never compare against a
// migration set that did not ship and never treat a dead intent as a live release.
//
// For each stable `release-v<X.Y.Z>` with no `v<X.Y.Z>` and no `migrations-v<X.Y.Z>`:
//   mindcore-sqlite@X.Y.Z is on crates.io -> backfill `migrations-v<X.Y.Z>` at the intent commit;
//   crates.io answers 404                 -> the intent stays unresolved and nothing is written:
//                                            404 means this one crate is absent, which is not
//                                            proof that the cohort never shipped;
//   anything else                         -> fail closed; a gate that cannot read the registry
//                                            must not decide what shipped.
// An existing tag is never moved to another commit.
//
// CLI: node tooling/release/reconcile-intents.mjs [--dry-run]

import { execFileSync } from 'node:child_process';
import { dirname, join } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

const SQLITE = 'mindcore-sqlite';
const CRATES_IO = 'https://crates.io';
// Stable only: a prerelease is never uploaded, so it has no migration record to repair.
const INTENT = /^release-v(\d+\.\d+\.\d+)$/;
const USER_AGENT = 'mindcore-release/0.1 (github.com/42ch-dev/mindcore)';

/** @returns {string | null} The version a `release-v*` tag names, or null. */
export function parseIntentTag(tag) {
  return INTENT.exec(tag)?.[1] ?? null;
}

function parts(version) {
  return version.split('.').map(Number);
}

function compareVersions(a, b) {
  const left = parts(a);
  const right = parts(b);
  for (let i = 0; i < 3; i += 1) {
    if (left[i] !== right[i]) return left[i] - right[i];
  }
  return 0;
}

/**
 * Stable intents in numeric version order. A prerelease tag never matches INTENT, so it is
 * absent here rather than specially skipped.
 *
 * @param {string[]} tags
 * @returns {{ tag: string, version: string }[]}
 */
export function stableIntents(tags) {
  const intents = [];
  for (const tag of tags) {
    const version = parseIntentTag(tag);
    if (version !== null) intents.push({ tag, version });
  }
  return intents.sort((a, b) => compareVersions(a.version, b.version));
}

/**
 * What each unresolved intent needs. Pure over its inputs: the caller supplies tag lookup and
 * the crates.io probe, and nothing is written here. `tag` is null when the registry does not
 * know the SQLite version: that crate is simply absent, so the intent stays unresolved and
 * nothing is recorded about the rest of the cohort.
 *
 * @param {{ tag: string, version: string }[]} intents
 * @param {{
 *   hasTag: (tag: string) => boolean,
 *   commitOf: (tag: string) => string,
 *   probe: (version: string) => Promise<'uploaded' | 'absent'>,
 * }} io
 * @returns {Promise<{ tag: string | null, version: string, commit: string, state: 'uploaded' | 'absent' }[]>}
 */
export async function planReconciliation(intents, { hasTag, commitOf, probe }) {
  const actions = [];
  for (const { tag, version } of intents) {
    // A finished release and an already-recorded migration set both mean nothing to repair.
    if (hasTag(`v${version}`)) continue;
    if (hasTag(`migrations-v${version}`)) continue;
    const state = await probe(version);
    actions.push({
      tag: state === 'uploaded' ? `migrations-v${version}` : null,
      version,
      commit: commitOf(tag),
      state,
    });
  }
  return actions;
}

function git(cwd, args) {
  try {
    return execFileSync('git', args, { cwd, encoding: 'utf8', stdio: ['ignore', 'pipe', 'ignore'] });
  } catch {
    return null;
  }
}

function mustGit(cwd, args) {
  const output = git(cwd, args);
  if (output === null) throw new Error(`git ${args.join(' ')} failed`);
  return output;
}

/** The commit a tag names, or null when the tag is absent or unreadable. */
export function tagCommit(cwd, tag) {
  return git(cwd, ['rev-parse', '-q', '--verify', `refs/tags/${tag}^{commit}`])?.trim() ?? null;
}

export function listTags(cwd, pattern) {
  const tags = git(cwd, ['tag', '--list', pattern]);
  if (tags === null) throw new Error(`git tag --list ${pattern} failed`);
  return tags.split('\n').filter(Boolean);
}

/**
 * crates.io as the record of what reached the registry. Only the two answers this decision
 * rests on are accepted; a timeout, a 5xx or a rate limit is not "not uploaded".
 *
 * @returns {Promise<'uploaded' | 'absent'>}
 */
export async function probeSqlite(version, base = process.env.MINDCORE_CRATES_IO_BASE ?? CRATES_IO) {
  const url = `${base.replace(/\/$/, '')}/api/v1/crates/${SQLITE}/${version}`;
  let response;
  try {
    response = await fetch(url, {
      headers: { 'User-Agent': USER_AGENT },
      signal: AbortSignal.timeout(10_000),
    });
  } catch (error) {
    throw new Error(`could not reach crates.io for ${SQLITE}@${version}: ${error.message}`);
  }
  if (response.status === 200) return 'uploaded';
  if (response.status === 404) return 'absent';
  throw new Error(`crates.io answered ${response.status} for ${SQLITE}@${version}; refusing to guess`);
}

/**
 * Create a tag only where it does not already exist, and never move one. An existing tag at
 * another commit is an error rather than a silent rebind.
 *
 * @returns {'created' | 'exists'}
 */
export function ensureTag(cwd, tag, commit) {
  const existing = tagCommit(cwd, tag);
  if (existing !== null) {
    if (existing !== commit) {
      throw new Error(`${tag} already points at ${existing}, not ${commit}; refusing to rebind`);
    }
    return 'exists';
  }
  mustGit(cwd, ['tag', tag, commit]);
  return 'created';
}

function pushTag(cwd, tag) {
  if (git(cwd, ['remote', 'get-url', 'origin']) === null) {
    console.log(`${tag} left local: this checkout has no origin remote`);
    return;
  }
  mustGit(cwd, ['push', 'origin', `refs/tags/${tag}`]);
}

function repoRoot() {
  return process.env.MINDCORE_REPO_ROOT ?? join(dirname(fileURLToPath(import.meta.url)), '..', '..');
}

const short = (commit) => commit.slice(0, 12);

export async function main(root = repoRoot(), { dryRun = false } = {}) {
  // Tags are the record; a checkout that does not have them cannot answer.
  if (git(root, ['remote', 'get-url', 'origin']) !== null) {
    mustGit(root, ['fetch', '--tags', '--force', 'origin']);
  }

  const intents = stableIntents(listTags(root, 'release-v*'));
  if (intents.length === 0) {
    console.log('no stable release intents');
    return 0;
  }

  const actions = await planReconciliation(intents, {
    hasTag: (tag) => tagCommit(root, tag) !== null,
    commitOf: (tag) => mustGit(root, ['rev-parse', `${tag}^{commit}`]).trim(),
    probe: (version) => probeSqlite(version),
  });
  if (actions.length === 0) {
    console.log(`${intents.length} stable intent(s); every one is already resolved`);
    return 0;
  }

  for (const { tag, version, commit, state } of actions) {
    if (tag === null) {
      console.log(
        `${version} remains unresolved: ${SQLITE}@${version} is not on crates.io, so the intent ` +
          'stays unrecorded (nothing was written)',
      );
      continue;
    }
    if (dryRun) {
      console.log(
        `would create ${tag} at ${short(commit)} (${SQLITE}@${version} ` +
          `${state === 'uploaded' ? 'is' : 'is not'} on crates.io)`,
      );
      continue;
    }
    const result = ensureTag(root, tag, commit);
    if (result === 'created') pushTag(root, tag);
    console.log(`${result === 'created' ? 'created' : 'kept'} ${tag} at ${short(commit)}`);
  }
  return 0;
}

// CLI: `--dry-run` reports and writes nothing; any other argument is a usage error.
if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const args = process.argv.slice(2);
  const unknown = args.filter((arg) => arg !== '--dry-run');
  if (unknown.length) {
    console.error(
      `Usage: node tooling/release/reconcile-intents.mjs [--dry-run]\nunknown argument: ${unknown[0]}`,
    );
    process.exit(1);
  }
  main(undefined, { dryRun: args.includes('--dry-run') }).then(
    (code) => process.exit(code),
    (error) => {
      console.error(`error: ${error.message}`);
      process.exit(1);
    },
  );
}
