// Static invariants for workflow-level concurrency groups: no third-party YAML
// parser, only the top-level `concurrency:` block we control here.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import test from 'node:test';

const WORKFLOWS = join(dirname(fileURLToPath(import.meta.url)), '..', '..', '.github', 'workflows');

function concurrencyBlock(name) {
  const lines = readFileSync(join(WORKFLOWS, `${name}.yml`), 'utf8').split('\n');
  const start = lines.findIndex((line) => /^concurrency:/.test(line));
  assert.notEqual(start, -1, `${name}.yml must define a top-level concurrency block`);
  let end = start + 1;
  while (
    end < lines.length &&
    (lines[end].trim() === '' || /^\s/.test(lines[end]) || lines[end].startsWith('#'))
  ) {
    end += 1;
  }
  return lines.slice(start, end);
}

function field(block, key) {
  const lines = block;
  const index = lines.findIndex((line) => new RegExp(`^  ${key}:(.*)$`).test(line));
  assert.notEqual(index, -1, `concurrency block must define ${key}`);
  const first = lines[index].match(new RegExp(`^  ${key}:(.*)$`))[1].trim();
  if (!/^[>|][+-]?$/.test(first) && first !== '') {
    return first.replace(/\s+/g, ' ');
  }
  const parts = [];
  for (let i = index + 1; i < lines.length; i += 1) {
    const line = lines[i];
    if (line.trim() === '' || line.trimStart().startsWith('#')) continue;
    if (!/^\s{4,}/.test(line)) break;
    parts.push(line.trim());
  }
  return parts.join(' ').replace(/\s+/g, ' ');
}

test('ci cancels superseded runs per event without cross-event collisions', () => {
  const block = concurrencyBlock('ci');
  assert.equal(field(block, 'cancel-in-progress'), 'true');

  const group = field(block, 'group');
  assert.match(group, /github\.event_name == 'schedule'/);
  assert.match(group, /format\('ci-schedule-\{0\}', github\.ref\)/);
  assert.match(group, /github\.event_name == 'merge_group'/);
  assert.match(group, /github\.event\.merge_group\.head_ref/);
  assert.match(group, /github\.event_name == 'pull_request'/);
  assert.match(group, /github\.event\.pull_request\.number/);
  assert.match(group, /format\('ci-push-\{0\}', github\.ref\)/);
  assert.match(group, /format\('ci-pr-\{0\}', github\.event\.pull_request\.number\)/);
  assert.match(group, /format\('ci-merge-group-\{0\}', github\.event\.merge_group\.head_ref\)/);
});

test('codeql groups schedule, merge queue and push separately', () => {
  const block = concurrencyBlock('codeql');
  assert.equal(field(block, 'cancel-in-progress'), 'true');

  const group = field(block, 'group');
  assert.match(group, /github\.event_name == 'schedule'/);
  assert.match(group, /format\('codeql-schedule-\{0\}', github\.ref\)/);
  assert.match(group, /github\.event_name == 'merge_group'/);
  assert.match(group, /format\('codeql-merge-group-\{0\}', github\.event\.merge_group\.head_ref\)/);
  assert.match(group, /format\('codeql-\{0\}', github\.ref\)/);
});

test('release never cancels and isolates non-release PRs from the active release', () => {
  const block = concurrencyBlock('release');
  assert.equal(field(block, 'cancel-in-progress'), 'false');

  const group = field(block, 'group');
  assert.match(group, /github\.event\.pull_request\.merged == true/);
  assert.match(group, /contains\(github\.event\.pull_request\.labels\.\*\.name, 'release'\)/);
  assert.match(group, /&& 'release-main'/);
  assert.match(group, /\|\| format\('release-noop-\{0\}', github\.run_id\)/);
});

test('new-release keeps its single group and cancels superseded dispatches', () => {
  const block = concurrencyBlock('new-release');
  assert.equal(field(block, 'group'), 'new-release');
  assert.equal(field(block, 'cancel-in-progress'), 'true');
});

test('lane and gate jobs stay inside their workflow concurrency groups', () => {
  for (const name of ['ci', 'release']) {
    const workflow = readFileSync(join(WORKFLOWS, `${name}.yml`), 'utf8');
    const jobsIndex = workflow.indexOf('\njobs:\n');
    assert.notEqual(jobsIndex, -1, `${name}.yml has a jobs section`);
    const jobsBody = workflow.slice(jobsIndex);
    // No job overrides the top-level group: every job of an event shares it.
    assert.doesNotMatch(
      jobsBody,
      /^ {4}concurrency:/m,
      `${name}.yml must not add a job-level concurrency override`,
    );
  }
  // The release gate split did not add a second cancellation policy: the single
  // release-main group still never cancels an active release.
  const release = concurrencyBlock('release');
  assert.equal(field(release, 'cancel-in-progress'), 'false');
  assert.match(field(release, 'group'), /&& 'release-main'/);
  // CI still cancels superseded pull-request runs only within the same PR.
  const ci = concurrencyBlock('ci');
  assert.equal(field(ci, 'cancel-in-progress'), 'true');
  assert.match(field(ci, 'group'), /format\('ci-pr-\{0\}', github\.event\.pull_request\.number\)/);
});
