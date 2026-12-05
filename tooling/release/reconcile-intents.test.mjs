// The reconciliation is driven through its CLI in a throwaway git repo, with a local server
// standing in for crates.io: the decision rests on a registry answer, so the test supplies one.
import assert from 'node:assert/strict';
import { spawn, spawnSync } from 'node:child_process';
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:http';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import test, { after } from 'node:test';
import { fileURLToPath } from 'node:url';

import { parseIntentTag, planReconciliation, stableIntents } from './reconcile-intents.mjs';

const SCRIPT = join(dirname(fileURLToPath(import.meta.url)), 'reconcile-intents.mjs');
const scratch = [];

after(() => {
  for (const dir of scratch.splice(0)) rmSync(dir, { recursive: true, force: true });
});

function repo() {
  const root = mkdtempSync(join(tmpdir(), 'reconcile-intents-'));
  scratch.push(root);
  const git = (...args) => {
    const result = spawnSync('git', ['-c', 'commit.gpgsign=false', ...args], {
      cwd: root,
      encoding: 'utf8',
    });
    assert.equal(result.status, 0, `git ${args.join(' ')}: ${result.stderr}`);
    return result.stdout.trim();
  };
  git('init', '--quiet', '--initial-branch', 'main');
  git('config', 'user.email', 'test@example.invalid');
  git('config', 'user.name', 'test');
  git('config', 'tag.gpgsign', 'false');
  writeFileSync(join(root, 'a'), 'a');
  git('add', '--all');
  git('commit', '--quiet', '-m', 'one');
  return { root, git, head: git('rev-parse', 'HEAD') };
}

async function registry(answers) {
  const server = createServer((request, response) => {
    const match = /^\/api\/v1\/crates\/mindcore-sqlite\/([^/]+)$/.exec(request.url);
    const status = match ? (answers[match[1]] ?? 404) : 404;
    response.writeHead(status);
    response.end(status === 200 ? '{}' : '');
  });
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  const { port } = server.address();
  return {
    url: `http://127.0.0.1:${port}`,
    close: () => new Promise((resolve) => server.close(resolve)),
  };
}

// The registry lives in this process, so the CLI must run asynchronously: a synchronous
// spawn would block this event loop and the server could never answer.
const run = (root, base, args = []) =>
  new Promise((resolve) => {
    const child = spawn(process.execPath, [SCRIPT, ...args], {
      cwd: root,
      env: { ...process.env, MINDCORE_REPO_ROOT: root, MINDCORE_CRATES_IO_BASE: base },
    });
    let stdout = '';
    let stderr = '';
    child.stdout.on('data', (chunk) => (stdout += chunk));
    child.stderr.on('data', (chunk) => (stderr += chunk));
    child.on('close', (status) => resolve({ status, stdout, stderr }));
  });

test('only stable intent tags are intents, ordered numerically', () => {
  assert.equal(parseIntentTag('release-v0.2.0'), '0.2.0');
  assert.equal(parseIntentTag('release-v0.2.0-rc.1'), null);
  assert.equal(parseIntentTag('release-skipped-v0.2.0'), null);
  assert.equal(parseIntentTag('v0.2.0'), null);
  assert.deepEqual(
    stableIntents(['release-v0.10.0', 'release-v0.9.0', 'release-v0.2.0-rc.1', 'v0.1.0']).map(
      (intent) => intent.version,
    ),
    ['0.9.0', '0.10.0'],
  );
});

test('resolved intents are skipped without asking the registry', async () => {
  let probes = 0;
  const probe = async () => {
    probes += 1;
    return 'uploaded';
  };
  const intents = [
    { tag: 'release-v0.1.0', version: '0.1.0' },
    { tag: 'release-v0.2.0', version: '0.2.0' },
    { tag: 'release-v0.3.0', version: '0.3.0' },
    { tag: 'release-v0.4.0', version: '0.4.0' },
  ];
  const resolved = new Set(['v0.1.0', 'migrations-v0.2.0', 'release-skipped-v0.3.0']);
  const actions = await planReconciliation(intents.slice(0, 3), {
    hasTag: (tag) => resolved.has(tag),
    commitOf: () => 'c',
    probe,
  });
  assert.deepEqual(actions, []);
  assert.equal(probes, 0);

  const [action] = await planReconciliation([intents[3]], {
    hasTag: () => false,
    commitOf: () => 'abcd',
    probe,
  });
  assert.deepEqual(action, {
    tag: 'migrations-v0.4.0',
    version: '0.4.0',
    commit: 'abcd',
    state: 'uploaded',
  });
  assert.equal(probes, 1);
});

test('an absent registry answer records the intent as skipped', async () => {
  const [action] = await planReconciliation([{ tag: 'release-v0.5.0', version: '0.5.0' }], {
    hasTag: () => false,
    commitOf: () => 'c0ffee',
    probe: async () => 'absent',
  });
  assert.equal(action.tag, 'release-skipped-v0.5.0');
  assert.equal(action.state, 'absent');
});

test('an indeterminate registry answer fails closed', async () => {
  await assert.rejects(
    planReconciliation([{ tag: 'release-v0.6.0', version: '0.6.0' }], {
      hasTag: () => false,
      commitOf: () => 'c',
      probe: async () => {
        throw new Error('crates.io answered 503');
      },
    }),
    /crates\.io answered 503/,
  );
});

test('backfills the migration tag at the intent commit once sqlite is on the registry', async () => {
  const { root, git, head } = repo();
  git('tag', 'release-v0.2.0', head);
  const server = await registry({ '0.2.0': 200 });
  try {
    const result = await run(root, server.url);
    assert.equal(result.status, 0, result.stderr);
    assert.match(result.stdout, /created migrations-v0\.2\.0/);
    assert.equal(git('rev-parse', 'migrations-v0.2.0^{commit}'), head);

    // A rerun is a no-op: the record exists and the registry is not asked again.
    const again = await run(root, server.url);
    assert.equal(again.status, 0, again.stderr);
    assert.match(again.stdout, /every one is already resolved/);
  } finally {
    await server.close();
  }
});

test('records a never-uploaded intent as skipped and writes nothing else', async () => {
  const { root, git, head } = repo();
  git('tag', 'release-v0.3.0', head);
  const server = await registry({});
  try {
    const result = await run(root, server.url);
    assert.equal(result.status, 0, result.stderr);
    assert.match(result.stdout, /created release-skipped-v0\.3\.0/);
    assert.equal(git('rev-parse', 'release-skipped-v0.3.0^{commit}'), head);
    assert.equal(git('tag', '--list', 'migrations-v*'), '');
  } finally {
    await server.close();
  }
});

test('a registry error stops the run and creates no tag', async () => {
  const { root, git, head } = repo();
  git('tag', 'release-v0.7.0', head);
  const server = await registry({ '0.7.0': 503 });
  try {
    const result = await run(root, server.url);
    assert.equal(result.status, 1, result.stdout);
    assert.match(result.stderr, /503/);
    assert.equal(git('tag', '--list', 'release-v*'), 'release-v0.7.0');
    assert.equal(git('tag', '--list', 'migrations-v*'), '');
    assert.doesNotMatch(result.stdout, /created/);
  } finally {
    await server.close();
  }
});

test('a prerelease intent is ignored and the registry is never asked', async () => {
  const { root, git, head } = repo();
  git('tag', 'release-v0.4.0-rc.1', head);
  const server = await registry({});
  try {
    const result = await run(root, server.url);
    assert.equal(result.status, 0, result.stderr);
    assert.match(result.stdout, /no stable release intents/);
    assert.equal(git('tag', '--list', 'migrations-v*'), '');
    assert.equal(git('tag', '--list', 'release-skipped-v*'), '');
  } finally {
    await server.close();
  }
});

test('--dry-run reports the tag it would create and writes none', async () => {
  const { root, git, head } = repo();
  git('tag', 'release-v0.2.0', head);
  const server = await registry({ '0.2.0': 200 });
  try {
    const result = await run(root, server.url, ['--dry-run']);
    assert.equal(result.status, 0, result.stderr);
    assert.match(result.stdout, /would create migrations-v0\.2\.0/);
    assert.equal(git('tag', '--list', 'migrations-v*'), '');
  } finally {
    await server.close();
  }
});
