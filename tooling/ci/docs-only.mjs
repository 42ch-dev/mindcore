#!/usr/bin/env node
// Fail-closed "this change is documentation only" classifier shared by
// .github/workflows/ci.yml and .github/workflows/codeql.yml.
//
//   node tooling/ci/docs-only.mjs BASE_SHA HEAD_SHA
//
// Prints exactly `true` or `false` on stdout and exits 0 after a successful
// classification; an empty change classifies as `false`. Only usage and Git
// failures exit nonzero, and they print nothing on stdout, so a caller can never
// read a broken detector as "pure docs".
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

function classify(argv) {
  const [base, head, ...extra] = argv;
  if (base === undefined || head === undefined || extra.length > 0) {
    throw new Error('usage: node tooling/ci/docs-only.mjs BASE_SHA HEAD_SHA');
  }
  // A criss-cross history can have several merge bases; the first is the one a
  // single-base `git diff` would pick, and it is not the PR's synthetic merge.
  const mergeBase = git(['merge-base', base, head]).split('\n')[0].trim();
  if (mergeBase === '') throw new Error(`no merge base for ${base} and ${head}`);
  // --no-renames: a rename must surface as a deletion plus an addition, or moving
  // a Rust source under docs/ would pass as documentation.
  const paths = git(['diff', '--name-only', '--no-renames', '-z', mergeBase, head])
    .split('\0')
    .filter((path) => path !== '');
  // An empty change proves nothing: run everything rather than skip.
  return paths.length > 0 && paths.every(isDocumentation);
}

try {
  process.stdout.write(`${classify(process.argv.slice(2))}\n`);
} catch (error) {
  process.stderr.write(`docs-only: ${error.message}\n`);
  process.exitCode = 1;
}
