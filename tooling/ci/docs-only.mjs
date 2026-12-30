#!/usr/bin/env node
// Fail-closed "this change is documentation only" classifier shared by
// .github/workflows/ci.yml and .github/workflows/codeql.yml.
//
//   node tooling/ci/docs-only.mjs BASE_SHA HEAD_SHA
//   node tooling/ci/docs-only.mjs --lanes BASE_SHA HEAD_SHA
//
// The default invocation prints exactly `true` or `false` on stdout and exits
// 0 after a successful classification; an empty change classifies as `false`.
// Only usage and Git failures exit nonzero, and they print nothing on stdout,
// so a caller can never read a broken detector as "pure docs".
//
// `--lanes` prints the base-trusted CI lane verdicts, one `key=value` per line:
// `is-docs-only`, `run-lint`, `run-tests`, `run-nshm`, `run-windows` and
// `run-sqlx-check`. It uses the same changed-path list and fails closed the
// same way; the CI workflow treats any other output as "run every lane".
import { spawnSync } from 'node:child_process';

// Documentation is Markdown only where Markdown is documentation — the root
// README files and the docs/ and .agents/ trees — plus the files that are
// documentation by exact name or location: the root llms.txt navigation index
// and the reviewed docs/assets visual assets. Markdown and other files
// elsewhere are source or test input (crates/**/fixtures/*.md,
// docs/assets/run.sh), so they run every job; no directory wildcard admits
// everything under docs/assets/.
const DOCUMENTATION_FILES = new Set([
  'LICENSE',
  'llms.txt',
  'docs/assets/architecture.archify.json',
  'docs/assets/architecture.svg',
  'docs/assets/hero-en-dark.svg',
  'docs/assets/hero-en-light.svg',
  'docs/assets/hero-zh-dark.svg',
  'docs/assets/hero-zh-light.svg',
  'docs/assets/mind-concept.png',
]);
const DOCUMENTATION_ROOTS = ['docs/', '.agents/'];
// Path lists are small, but a pathological PR must not turn into a spawn error.
const MAX_OUTPUT = 64 * 1024 * 1024;

// Lane trigger sets for pull requests and merge-queue entries. Each lane runs
// unless the base-trusted classifier positively proves every changed path is
// outside its triggers; a path outside the non-Rust allowlist (`.github/` and
// `tooling/`) always runs the Rust lint and test lanes.
const WINDOWS_FILES = new Set(['Cargo.toml', 'Cargo.lock', '.github/workflows/ci.yml']);
const WINDOWS_PREFIXES = [
  '.cargo/',
  '.sqlx/',
  'crates/mindcore-base/',
  'crates/mindcore-spi/',
  'crates/mindcore-sqlite/',
  'crates/mindcore-runtime/',
  'crates/mindcore-cli/',
];
const NSHM_FILES = new Set(['Cargo.toml', 'Cargo.lock', '.github/workflows/ci.yml']);
const NSHM_PREFIXES = [
  '.cargo/',
  '.sqlx/',
  'crates/mindcore-base/',
  'crates/mindcore-spi/',
  'crates/mindcore-sqlite/',
  'crates/mindcore-runtime/',
  'crates/mindcore-nshm/',
  'fixtures/native-shell-consumer/',
];

const matches = (path, files, prefixes) =>
  files.has(path) || prefixes.some((prefix) => path.startsWith(prefix));

// The Rust lint and test lanes need no run for a pure workflow/tooling change;
// documentation-only changes are already skipped through `is-docs-only`.
const isWorkflowOrTooling = (path) => path.startsWith('.github/') || path.startsWith('tooling/');

// A SQLx offline-cache refresh is only needed when the change touches SQL,
// migrations, Rust sources, the offline cache or Cargo inputs.
const isSqlxRelevant = (path) => {
  if (path.startsWith('.sqlx/') || path.startsWith('.cargo/')) return true;
  if (path.endsWith('.rs') || path.endsWith('.sql')) return true;
  const name = path.split('/').pop();
  return name === 'Cargo.toml' || name === 'Cargo.lock';
};

function git(args) {
  const result = spawnSync('git', args, { encoding: 'utf8', maxBuffer: MAX_OUTPUT });
  if (result.error) throw new Error(`cannot run git: ${result.error.message}`);
  // Status before output: a partial list from a failed `git diff` must never be
  // read as the changed-file set.
  if (result.status !== 0) {
    throw new Error(`git ${args.join(' ')} failed: ${(result.stderr ?? '').trim()}`);
  }
  return result.stdout;
}

const isUnderDocumentationRoot = (path) =>
  DOCUMENTATION_ROOTS.some((root) => path.startsWith(root));

const isDocumentation = (path) =>
  DOCUMENTATION_FILES.has(path) ||
  (isUnderDocumentationRoot(path) && (path.endsWith('.md') || path.endsWith('/.gitkeep'))) ||
  // Only the repository's own README files are documentation at the root:
  // CONTRIBUTING.md, CHANGELOG.md and test fixtures are not.
  (!path.includes('/') && path.startsWith('README') && path.endsWith('.md'));

function changedPaths(base, head) {
  if (base === undefined || head === undefined) {
    throw new Error('usage: node tooling/ci/docs-only.mjs [--lanes] BASE_SHA HEAD_SHA');
  }
  // A criss-cross history can have several merge bases; the first is the one a
  // single-base `git diff` would pick, and it is not the PR's synthetic merge.
  const mergeBase = git(['merge-base', base, head]).split('\n')[0].trim();
  if (mergeBase === '') throw new Error(`no merge base for ${base} and ${head}`);
  // --no-renames: a rename must surface as a deletion plus an addition, or moving
  // a Rust source under docs/ would pass as documentation.
  return git(['diff', '--name-only', '--no-renames', '-z', mergeBase, head])
    .split('\0')
    .filter((path) => path !== '');
}

function classify(argv) {
  const [base, head, ...extra] = argv;
  if (base === undefined || head === undefined || extra.length > 0) {
    throw new Error('usage: node tooling/ci/docs-only.mjs BASE_SHA HEAD_SHA');
  }
  const paths = changedPaths(base, head);
  // An empty change proves nothing: run everything rather than skip.
  return paths.length > 0 && paths.every(isDocumentation);
}

function classifyLanes(paths) {
  if (paths.length === 0) {
    // An empty change proves nothing: every lane runs.
    return {
      'is-docs-only': false,
      'run-lint': true,
      'run-tests': true,
      'run-nshm': true,
      'run-windows': true,
      'run-sqlx-check': true,
    };
  }
  const isDocsOnly = paths.every(isDocumentation);
  const rustLane = !isDocsOnly && paths.some((path) => !isWorkflowOrTooling(path));
  return {
    'is-docs-only': isDocsOnly,
    'run-lint': rustLane,
    'run-tests': rustLane,
    'run-nshm': paths.some((path) => matches(path, NSHM_FILES, NSHM_PREFIXES)),
    'run-windows': paths.some((path) => matches(path, WINDOWS_FILES, WINDOWS_PREFIXES)),
    'run-sqlx-check': paths.some(isSqlxRelevant),
  };
}

try {
  const argv = process.argv.slice(2);
  if (argv[0] === '--lanes') {
    const [base, head, ...extra] = argv.slice(1);
    if (base === undefined || head === undefined || extra.length > 0) {
      throw new Error('usage: node tooling/ci/docs-only.mjs --lanes BASE_SHA HEAD_SHA');
    }
    const lanes = classifyLanes(changedPaths(base, head));
    process.stdout.write(
      `${Object.entries(lanes)
        .map(([key, value]) => `${key}=${value}`)
        .join('\n')}\n`,
    );
  } else {
    process.stdout.write(`${classify(argv)}\n`);
  }
} catch (error) {
  process.stderr.write(`docs-only: ${error.message}\n`);
  process.exitCode = 1;
}
