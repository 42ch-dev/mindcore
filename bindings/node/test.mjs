// The binding's one node:test file: the whole Mind flow of `crates/mindcore-runtime/examples/
// mind_facade.rs` through `index.js`, then the three refusals that are cheapest to get wrong.

import assert from 'node:assert/strict';
import { spawn, spawnSync } from 'node:child_process';
import {
  mkdtempSync,
  mkdirSync,
  readFileSync,
  realpathSync,
  rmSync,
  existsSync,
  symlinkSync,
  writeFileSync,
} from 'node:fs';
import { createRequire } from 'node:module';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { after, describe, it } from 'node:test';

import { MindView, MindcoreClient, MindcoreError } from './index.js';
import {
  assertReferenceAnswer,
  openFixture,
  readParityFixture,
  readParityReference,
  runParityVector,
} from './parity.mjs';

const require = createRequire(import.meta.url);

const CALLER = 'caller_wren';
const SUBJECT = 'subj_wren';
const TEXT = 'the north gate is shut after dusk';

// Every store, its journal root and its keys live under one throwaway directory, and every other
// directory a case creates is tracked here too, so the run leaves nothing behind.
const temporaryDirectories = [];
function scratchDirectory(prefix) {
  const directory = mkdtempSync(join(tmpdir(), prefix));
  temporaryDirectories.push(directory);
  return directory;
}
const root = scratchDirectory('mindcore-binding-');
after(() => {
  stopClients();
  for (const directory of temporaryDirectories) {
    rmSync(directory, { recursive: true, force: true });
  }
});

/** A client over its own store file and journal root under `root`; `journal` off keeps no publisher. */
function open(name, { journal = true } = {}) {
  return MindcoreClient.open({
    storePath: join(root, `${name}.db`),
    callerId: CALLER,
    journalDir: journal ? join(root, `${name}-journal`) : undefined,
  });
}

/**
 * One client in its own OS process. One process serves each database file once, so two clients of
 * one store are two independent owners only across processes; a case about two of them has to be
 * two processes. The program opens the client, names its Mind on stdout, waits for the operations
 * line on stdin, then runs them all at once and answers on stdout. That line, not a sleep, is what
 * makes the start simultaneous.
 */
const CLIENT_PROGRAM = `
const spec = JSON.parse(process.env.MINDCORE_CLIENT_SPEC);
const { MindcoreClient } = await import(spec.index);
const client = await MindcoreClient.open(spec.options);
let mindId = null;
if (spec.createMind) {
  mindId = (await client.createMind({ displayName: spec.createMind })).id;
  for (const subject of spec.ensureSubjects) await client.ensureSubject(mindId, subject);
}
process.stdout.write(JSON.stringify({ ready: true, mindId }) + '\\n');

const line = await new Promise((resolve) => {
  let received = '';
  process.stdin.setEncoding('utf8');
  process.stdin.on('data', (chunk) => {
    received += chunk;
    const end = received.indexOf('\\n');
    if (end >= 0) resolve(received.slice(0, end));
  });
  process.stdin.on('end', () => resolve(null));
});
if (line === null) process.exit(0);

async function run(op) {
  if (op.op === 'ensureSubject') {
    await client.ensureSubject(op.mindId, op.subject);
    return true;
  }
  if (op.op === 'capture') {
    const mind = await client.getMind(op.mindId);
    const captured = await mind.capture({
      subject: op.subject,
      content: { text: op.text },
      extensions: op.extensions,
      idempotencyKey: op.idempotencyKey,
    });
    return captured.result.candidate_ids[0];
  }
  throw new Error('unknown op ' + op.op);
}

const answer = await Promise.all(JSON.parse(line).ops.map(run)).then(
  (results) => ({ results }),
  (error) => ({ error: { code: error.code, message: error.message, details: error.details } }),
);
process.stdout.write(JSON.stringify(answer) + '\\n', () => process.exit(0));
`;

/** Every client process a case started, so a failed case still leaves none behind. */
const clientProcesses = new Set();

/** How long one client may take to answer before the case ends it, rather than wait forever. */
const CLIENT_TIMEOUT = 60_000;

/**
 * Starts one client process and opens its store. `options` are the addon's open options,
 * `createMind` names a Mind it creates (and `ensureSubjects` provisions on it) before it reports.
 * The returned handle's `run` sends one batch to that process and settles with its answers.
 */
function startClient({ options, createMind, ensureSubjects = [] }) {
  const spec = {
    index: new URL('./index.js', import.meta.url).href,
    options,
    createMind,
    ensureSubjects,
  };
  const child = spawn(process.execPath, ['--input-type=module', '-e', CLIENT_PROGRAM], {
    env: { ...process.env, MINDCORE_CLIENT_SPEC: JSON.stringify(spec) },
    stdio: ['pipe', 'pipe', 'inherit'],
  });
  clientProcesses.add(child);
  // A client this case is closing has no reader left; its own exit is the answer.
  child.stdin.on('error', () => {});

  const queued = [];
  const waiting = [];
  let gone = null;
  let partial = '';
  child.stdout.setEncoding('utf8');
  child.stdout.on('data', (chunk) => {
    partial += chunk;
    for (let end; (end = partial.indexOf('\n')) >= 0; ) {
      const message = JSON.parse(partial.slice(0, end));
      partial = partial.slice(end + 1);
      if (waiting.length) waiting.shift().resolve(message);
      else queued.push(message);
    }
  });
  child.on('exit', (code, signal) => {
    clientProcesses.delete(child);
    gone = new Error(`the client process exited ${code ?? signal} before answering`);
    for (const failed of waiting.splice(0)) failed.reject(gone);
  });
  const next = () =>
    queued.length
      ? Promise.resolve(queued.shift())
      : gone
        ? Promise.reject(gone)
        : new Promise((resolve, reject) => {
            let guard;
            const waiter = {
              resolve: (message) => {
                clearTimeout(guard);
                resolve(message);
              },
              reject: (error) => {
                clearTimeout(guard);
                reject(error);
              },
            };
            waiting.push(waiter);
            guard = setTimeout(() => {
              waiting.splice(waiting.indexOf(waiter), 1);
              child.kill();
              reject(new Error(`the client process did not answer within ${CLIENT_TIMEOUT}ms`));
            }, CLIENT_TIMEOUT);
          });

  return {
    /** The client opened and its setup ran; `mindId` is the Mind it created, if it created one. */
    ready: next,
    /** Runs `ops` together in that process: their answers in order, or the refusal one raised. */
    async run(ops) {
      child.stdin.write(`${JSON.stringify({ ops })}\n`);
      const answer = await next();
      if (answer.error) {
        throw new MindcoreError(answer.error.code, answer.error.message, answer.error.details);
      }
      return answer.results;
    },
    async close() {
      if (gone) return;
      child.stdin.end();
      await new Promise((resolve) => {
        const guard = setTimeout(() => {
          child.kill();
          resolve();
        }, 5_000);
        child.once('exit', () => {
          clearTimeout(guard);
          resolve();
        });
      });
    },
  };
}

/** Ends every client process still running; a client also exits when its stdin closes. */
function stopClients() {
  for (const child of clientProcesses) child.kill();
  clientProcesses.clear();
}

/**
 * The loader keys its artifact table by the platforms it declares, and `package.json`'s `os` is
 * meant to be that same set. Nothing in the runtime can compare the two, so this does: a platform
 * added to one and not the other fails here rather than shipping as a comment that is not true.
 */
function declaredPlatforms() {
  const here = dirname(fileURLToPath(import.meta.url));
  const manifest = JSON.parse(readFileSync(join(here, 'package.json'), 'utf8'));
  return manifest.os;
}

describe('the in-process binding', () => {
  it('runs one Mind from create through cognition', async () => {
    const client = await open('flow');

    const mind = await client.createMind({ displayName: 'Wren' });
    assert.ok(mind instanceof MindView);
    assert.match(mind.id, /^spc_/);
    assert.equal(mind.carrierEntryId, 'ke_carrier');

    await client.ensureSubject(mind.id, SUBJECT);

    const captured = await mind.capture({
      subject: SUBJECT,
      content: { text: TEXT },
      extensions: { mindcore: { source_id: "docs/north-gate", quote_span: { start: 0, end: TEXT.length } } },
      idempotencyKey: 'cap-north-gate',
    });
    const candidateId = captured.result.candidate_ids[0];
    assert.ok(candidateId, 'the capture stages one candidate');

    // The published capture path refuses a request without the required anchor extension.
    await assert.rejects(
      () => mind.capture({
        subject: SUBJECT,
        content: { text: TEXT },
        idempotencyKey: 'cap-no-anchor',
      }),
      (error) => {
        assert.ok(error instanceof MindcoreError);
        assert.equal(error.code, 'INVALID_INPUT');
        return true;
      },
    );

    const reviewed = await mind.review(candidateId, { action: 'promote' }, 'rev-north-gate');
    assert.equal(reviewed.result.outcome, 'promoted');
    const recordId = reviewed.result.record_ids[0];

    const page = await mind.recall({
      subject: SUBJECT,
      selection: { mode: 'subject_all' },
      maxItems: 10,
    });
    const record = page.records.find((candidate) => candidate.record_id === recordId);
    assert.equal(record.content.text, TEXT, 'the recorded memory carries the captured text');

    // The carrier, then the same carrier with one current-view record: the write is one revision
    // step, the next read answers it, and the judgment derives from it.
    const carrier = await mind.knowledgeGet(mind.carrierEntryId);
    const baseRevision = carrier.revision;
    const written = withRecord(carrier, mind.carrierEntryId, mind.id, recordId);
    assert.equal(
      (await mind.knowledgePut(written, baseRevision, 'kp-carrier-1')).revision,
      baseRevision + 1,
    );
    assert.equal((await mind.knowledgeGet(mind.carrierEntryId)).revision, baseRevision + 1);
    assert.equal((await mind.knowledgeList()).length, 1);

    const cognition = await mind.cognitionRead();
    assert.equal(cognition.carrierRevision, baseRevision + 1);
    assert.equal(cognition.records.length, 1);
    assert.equal(cognition.mindState.mind_state_id, mind.id);

    const minds = await client.listMinds();
    assert.equal(minds.length, 1);
    assert.deepEqual(
      { id: minds[0].id, status: minds[0].status, displayName: minds[0].displayName },
      { id: mind.id, status: 'active', displayName: 'Wren' },
    );

    // Replaying the write is the first refusal: the store answers the revision it holds. The key is
    // distinct, so this is the store's stale-base answer rather than the first write's replay.
    await assert.rejects(
      () => mind.knowledgePut(written, baseRevision, 'kp-carrier-stale'),
      (error) => {
        assert.ok(error instanceof MindcoreError);
        assert.equal(error.code, 'STORED_REVISION_STALE');
        assert.deepEqual(error.details, {
          expected_base_revision: baseRevision,
          stored_revision: baseRevision + 1,
        });
        return true;
      },
    );

    // A nullish entry falls through to the binding's structured refusal, not a TypeError.
    await assert.rejects(
      () => mind.knowledgePut(null, undefined, 'kp-carrier-null'),
      (error) => {
        assert.ok(error instanceof MindcoreError);
        assert.equal(error.code, 'INVALID_INPUT');
        return true;
      },
    );

    // A missing or non-string idempotency key gets the binding's refusal shape, not a napi TypeError.
    for (const key of [undefined, 42]) {
      await assert.rejects(
        () => mind.review('candidate-missing', { kind: 'reject' }, key),
        (error) => {
          assert.ok(error instanceof MindcoreError);
          assert.equal(error.code, 'INVALID_INPUT');
          assert.deepEqual(error.details, {
            reason: 'IDEMPOTENCY_KEY_INVALID',
            retry_class: 'terminal',
          });
          return true;
        },
      );
      await assert.rejects(
        () => mind.knowledgePut(written, baseRevision, key),
        (error) => {
          assert.ok(error instanceof MindcoreError);
          assert.equal(error.code, 'INVALID_INPUT');
          assert.deepEqual(error.details, {
            reason: 'IDEMPOTENCY_KEY_INVALID',
            retry_class: 'terminal',
          });
          return true;
        },
      );
    }
  });

  it('answers NOT_FOUND for a Mind that was never created', async () => {
    const client = await open('not-found');
    await assert.rejects(
      () => client.getMind('spc_never_created'),
      (error) => {
        assert.ok(error instanceof MindcoreError);
        assert.equal(error.code, 'NOT_FOUND');
        assert.equal(error.details, undefined);
        return true;
      },
    );
  });

  it('refuses a journalDir that is not a directory as invalid input', async () => {
    // A caller-supplied path is the caller's mistake to hear about, with the path named and the
    // io kind carried — not an internal fault.
    const path = join(root, 'not-a-directory');
    writeFileSync(path, 'this is a file');
    await assert.rejects(
      () =>
        MindcoreClient.open({
          storePath: join(root, 'refused.db'),
          callerId: CALLER,
          journalDir: join(path, 'journal'),
        }),
      (error) => {
        assert.ok(error instanceof MindcoreError);
        assert.equal(error.code, 'INVALID_INPUT');
        assert.equal(error.details.journalDir, join(path, 'journal'));
        assert.equal(typeof error.details.kind, 'string');
        return true;
      },
    );
  });

  it('refuses review on a client opened without a journal root', async () => {
    // No `journalDir`: the handle keeps no publisher, and `review` refuses before staging.
    const client = await open('no-journal', { journal: false });
    const mind = await client.createMind({ displayName: 'Journal-free' });
    await client.ensureSubject(mind.id, SUBJECT);
    const captured = await mind.capture({
      subject: SUBJECT,
      content: { text: TEXT },
      extensions: { mindcore: { source_id: "docs/north-gate", quote_span: { start: 0, end: TEXT.length } } },
      idempotencyKey: 'cap-no-journal',
    });
    await assert.rejects(
      () =>
        mind.review(captured.result.candidate_ids[0], { action: 'promote' }, 'rev-no-journal'),
      (error) => {
        assert.ok(error instanceof MindcoreError);
        assert.equal(error.code, 'INVALID_INPUT');
        return true;
      },
    );
  });

  it('serves one store file when a relative storePath outlives a directory change', async () => {
    // A relative `storePath` is resolved once, at open: the client keeps the absolute name, so no
    // later working-directory change can make a connection name a second database. The assertion is
    // about that second database not existing — the pool's one connection stays open here, so a
    // reconnect is not something this test can force from the public surface.
    const previous = process.cwd();
    const opener = scratchDirectory('mindcore-store-a-');
    const elsewhere = scratchDirectory('mindcore-store-b-');
    let client;
    let mindId;
    try {
      process.chdir(opener);
      client = await MindcoreClient.open({ storePath: 'relative.db', callerId: CALLER });
      mindId = (await client.createMind({ displayName: 'Relative store' })).id;
    } finally {
      process.chdir(previous);
    }

    process.chdir(elsewhere);
    try {
      const minds = await client.listMinds();
      assert.deepEqual(
        minds.map((row) => row.id),
        [mindId],
      );
    } finally {
      process.chdir(previous);
    }

    assert.ok(
      existsSync(join(opener, 'relative.db')),
      'the store is the file named at open',
    );
    assert.ok(
      !existsSync(join(elsewhere, 'relative.db')),
      'the directory current afterwards gained no second database',
    );
  });

  it('provisions subjects on one store from two client processes while the other writes', { timeout: 60_000 }, async () => {
    // One process serves each database file once, so two clients of one store are two owners only
    // across processes. `ensureSubject` takes the write lock up front (`BEGIN IMMEDIATE`): a
    // deferred transaction that upgrades after another connection's commit cannot be waited out,
    // and SQLite answers SQLITE_BUSY_SNAPSHOT instead of retrying. Both processes share one file,
    // so their write locks interleave across it — every call must settle as success.
    const storePath = join(root, 'race.db');
    // The capture's subject exists before anything races: an unprovisioned subject is a
    // `NOT_FOUND` by contract, so starting its provisioning in the same batch would make this case
    // assert on which write the file scheduler ran first.
    const writer = startClient({
      options: { storePath, callerId: CALLER },
      createMind: 'Raced',
      ensureSubjects: ['subj_race_writer'],
    });
    let other;
    try {
      const { mindId } = await writer.ready();
      assert.match(mindId, /^spc_/, 'the writer created the Mind it reports');
      // The second process opens the same file while the first still serves it.
      other = startClient({ options: { storePath, callerId: CALLER } });
      await other.ready();

      // Eight distinct subjects from the second process, and the same subject from both at once —
      // provisioning is an upsert, so that pair is order-independent and the race is real rather
      // than merely concurrent. Both processes are parked on the same `go` line until it arrives,
      // so the two batches start in one tick, and the capture keeps a write of another kind in the
      // mix. Every one of these must resolve: a busy or stale-snapshot refusal fails the case.
      const [provisioned, written] = await Promise.all([
        other.run([
          ...Array.from({ length: 8 }, (_, index) => ({
            op: 'ensureSubject',
            mindId,
            subject: `subj_race_${index}`,
          })),
          { op: 'ensureSubject', mindId, subject: 'subj_race_shared' },
        ]),
        writer.run([
          { op: 'ensureSubject', mindId, subject: 'subj_race_shared' },
          {
            op: 'capture',
            mindId,
            subject: 'subj_race_writer',
            text: TEXT,
            extensions: {
              mindcore: {
                source_id: 'docs/north-gate',
                quote_span: { start: 0, end: TEXT.length },
              },
            },
            idempotencyKey: 'cap-race',
          },
        ]),
      ]);

      assert.deepEqual(provisioned, Array(9).fill(true), 'every subject the racer named answered');
      assert.ok(written[0], 'the writer provisioned the shared subject');
      assert.ok(written[1], 'the capture staged one candidate');
    } finally {
      await Promise.all([writer.close(), other?.close()]);
    }
  });

  it('creates a Mind when createMind is called with no argument', async () => {
    // The declaration says `options?`; the wrapper's default keeps that true against an addon
    // argument that is otherwise undefined.
    const client = await open('defaults');
    const mind = await client.createMind();
    assert.ok(mind instanceof MindView);
    assert.match(mind.id, /^spc_/);
    const minds = await client.listMinds();
    assert.deepEqual(
      minds.map((row) => row.id),
      [mind.id],
      'the no-argument create registered exactly that Mind',
    );
    assert.equal(minds[0].displayName, null, 'an unnamed Mind carries no display name');
  });

  it('reports what a store that fails to open actually reported', async () => {
    // Both probes pass on a regular, writable file of garbage: the failure is inside the pool, and
    // the refusal must carry that failure's own kind rather than a stand-in. The path reported is
    // the resolved one — the client opened that name, not the spelling that led to it.
    const path = join(root, 'garbage.db');
    writeFileSync(path, 'not a database at all, not even close');
    const resolved = realpathSync(root);
    const resolvedPath = join(resolved, 'garbage.db');
    await assert.rejects(
      () => MindcoreClient.open({ storePath: path, callerId: CALLER }),
      (error) => {
        assert.ok(error instanceof MindcoreError);
        assert.equal(error.code, 'INTERNAL_ERROR');
        assert.equal(error.details.storePath, resolvedPath);
        assert.equal(typeof error.details.kind, 'string');
        assert.notEqual(error.details.kind, 'other error');
        return true;
      },
    );
  });

  it('declares the same platforms the loader knows how to load', async () => {
    const { PLATFORMS } = await import('./index.js');
    assert.deepEqual(
      declaredPlatforms(),
      PLATFORMS,
      'package.json os and the loader platform list must be the same set, in the same order',
    );
  });

  it('refuses an empty journalDir as a name-shape error', async () => {
    // `''` names no directory at all: the caller's spelling, refused as such rather than as a
    // filesystem fault.
    await assert.rejects(
      () =>
        MindcoreClient.open({
          storePath: join(root, 'empty-journal.db'),
          callerId: CALLER,
          journalDir: '',
        }),
      (error) => {
        assert.ok(error instanceof MindcoreError);
        assert.equal(error.code, 'INVALID_INPUT');
        assert.equal(error.details.journalDir, '');
        return true;
      },
    );
  });

  it('refuses a store through a symlink to a file, and one to a directory', async () => {
    // Q03 refuses a symbolic link at the database leaf rather than following it: following it
    // would claim the link and its target as two databases over one file. The claim's failure is
    // io `InvalidInput`, which reaches a caller through the store-open refusal's own envelope:
    // `INTERNAL_ERROR` naming the path and that io kind, since the path is one the open could not
    // serve rather than one the caller spelled wrong in a way a retry fixes.
    const target = join(root, 'real.db');
    const linkedFile = join(root, 'linked.db');
    symlinkSync(target, linkedFile);
    await assert.rejects(
      () => MindcoreClient.open({ storePath: linkedFile, callerId: CALLER }),
      (error) => {
        assert.ok(error instanceof MindcoreError);
        assert.equal(error.code, 'INTERNAL_ERROR');
        assert.equal(error.details.storePath, join(realpathSync(root), 'linked.db'));
        assert.equal(error.details.kind, 'invalid input parameter');
        assert.match(error.message, /is a symbolic link/);
        return true;
      },
    );

    // The file the link named is a store like any other: it is the link that is refused.
    const client = await MindcoreClient.open({ storePath: target, callerId: CALLER });
    const mind = await client.createMind({ displayName: 'Through a link' });
    assert.match(mind.id, /^spc_/);

    const directory = join(root, 'a-directory');
    mkdirSync(directory);
    const linkedDirectory = join(root, 'linked-directory');
    symlinkSync(directory, linkedDirectory);
    await assert.rejects(
      () =>
        MindcoreClient.open({
          storePath: linkedDirectory,
          callerId: CALLER,
        }),
      (error) => {
        assert.ok(error instanceof MindcoreError);
        assert.equal(error.code, 'INVALID_INPUT');
        assert.equal(error.details.kind, 'is a directory');
        return true;
      },
    );
  });

  it('refuses ensureSubject for a caller without a grant on that Mind', { timeout: 60_000 }, async () => {
    // The binding performs no authorization of its own: the adapter's admission answers, so the
    // refusal arrives with its own code rather than one the binding invented. The owner and the
    // stranger are separate processes, each admitted by its own caller over the one store.
    const storePath = join(root, 'authorized.db');
    const owner = startClient({
      options: { storePath, callerId: CALLER, journalDir: join(root, 'authorized-journal') },
      createMind: 'Wren',
    });
    let stranger;
    try {
      const { mindId } = await owner.ready();
      stranger = startClient({
        options: { storePath, callerId: 'caller_stranger' },
      });
      await stranger.ready();
      await assert.rejects(
        () => stranger.run([{ op: 'ensureSubject', mindId, subject: SUBJECT }]),
        (error) => {
          assert.ok(error instanceof MindcoreError);
          assert.equal(error.code, 'NOT_AUTHORIZED');
          return true;
        },
      );
    } finally {
      await Promise.all([owner.close(), stranger?.close()]);
    }
  });

  it('keeps a relative journal root pointing where it did at open', async () => {
    // A relative root names the directory that was current at open. The client retains the
    // resolved absolute path, so a later working-directory change cannot move the publication.
    const previous = process.cwd();
    const elsewhere = scratchDirectory('mindcore-elsewhere-');
    const journalName = 'relative-journal';
    let mind;
    let candidateId;
    try {
      process.chdir(root);
      const client = await MindcoreClient.open({
        storePath: join(root, 'relative.db'),
        callerId: CALLER,
        journalDir: journalName,
      });
      mind = await client.createMind({ displayName: 'Relative' });
      await client.ensureSubject(mind.id, SUBJECT);
      const captured = await mind.capture({
        subject: SUBJECT,
        content: { text: TEXT },
        extensions: { mindcore: { source_id: "docs/north-gate", quote_span: { start: 0, end: TEXT.length } } },
        idempotencyKey: 'cap-relative',
      });
      candidateId = captured.result.candidate_ids[0];
    } finally {
      process.chdir(previous);
    }

    // The publication happens with the process elsewhere: only a root resolved at open lands in
    // the directory the root named.
    process.chdir(elsewhere);
    try {
      await mind.review(candidateId, { action: 'promote' }, 'rev-relative');
    } finally {
      process.chdir(previous);
    }

    assert.ok(
      existsSync(join(root, journalName, 'records')),
      'the review published under the root the open named, not the directory current at review',
    );
    assert.ok(
      !existsSync(join(elsewhere, journalName)),
      'the directory current at publication gained nothing',
    );
  });
});

/**
 * The scoped face over one addon handle. The addon opens a Mind without a host composition, so
 * every facade call answers the facade's own `NOT_AUTHORIZED`; what these cases pin is that each
 * export reaches its `Mind` method, settles that refusal with its code and no `details`, and
 * hands every standard id through untouched.
 */
describe('the scoped binding face', () => {
  it('exposes the eight scoped operations through the facade', async () => {
    const client = await open('scoped');
    const mind = await client.createMind({ displayName: 'Scoped' });
    const refused = (error) => {
      assert.ok(error instanceof MindcoreError);
      assert.equal(error.code, 'NOT_AUTHORIZED');
      assert.equal(error.details, undefined, 'the facade refusal carries no details');
      return true;
    };

    await assert.rejects(() => mind.knowledgeView('v1:scope:doc', ['l0']), refused);
    await assert.rejects(() => mind.knowledgeViewList(['l0']), refused);
    await assert.rejects(() => mind.knowledgeHydrate([]), refused);
    await assert.rejects(
      () => mind.knowledgeContainerView({ path: '/a', layers: ['l0'] }),
      refused,
    );
    await assert.rejects(
      () =>
        mind.knowledgeHistoryGet({
          document_ref: { collection: 'primary', entry_id: 'doc' },
          revision: 1,
        }),
      refused,
    );
    await assert.rejects(
      () =>
        mind.knowledgeDeleteDocument({
          document_ref: { collection: 'primary', entry_id: 'doc' },
          request_id: 'req-scoped',
        }),
      refused,
    );
    await assert.rejects(() => mind.knowledgeWriteReceipt({ request_id: 'req-scoped' }), refused);
    await assert.rejects(() => mind.assembleFrame({ mind_id: mind.id }), refused);
  });

  it('treats every standard entry id as one opaque string', async () => {
    // The binding parses no v1 id: a bare, malformed or foreign-Mind id reaches the facade
    // untouched and answers the facade's refusal, never one this addon invented.
    const client = await open('opaque');
    const mind = await client.createMind({ displayName: 'Opaque' });
    for (const entryId of ['doc', 'v1::doc', 'v1:another-mind:doc', 'v1:a:doc']) {
      await assert.rejects(
        () => mind.knowledgeView(entryId, ['l0']),
        (error) => {
          assert.ok(error instanceof MindcoreError);
          assert.equal(error.code, 'NOT_AUTHORIZED', entryId);
          return true;
        },
      );
    }
  });

  it('decodes the scoped arguments by the shared wire rules', async () => {
    const client = await open('scoped-decode');
    const mind = await client.createMind({ displayName: 'Decoded' });

    await assert.rejects(
      () => mind.knowledgeView('v1:a:doc', ['l3']),
      (error) => {
        assert.ok(error instanceof MindcoreError);
        assert.equal(error.code, 'INVALID_INPUT');
        assert.match(error.message, /layers/);
        return true;
      },
    );

    // The container selection belongs to the facade's wire adapter, after admission: an
    // unauthenticated handle answers the facade refusal before any path or layer is parsed.
    await assert.rejects(
      () => mind.knowledgeContainerView({ path: '', layers: ['l2'] }),
      (error) => {
        assert.ok(error instanceof MindcoreError);
        assert.equal(error.code, 'NOT_AUTHORIZED');
        assert.equal(error.details, undefined);
        return true;
      },
    );

    // An unknown member is still the binding's own shape refusal, before any facade call.
    await assert.rejects(
      () => mind.knowledgeContainerView({ path: '/a', layers: ['l0'], scope_id: 'another-mind' }),
      (error) => {
        assert.ok(error instanceof MindcoreError);
        assert.equal(error.code, 'INVALID_INPUT');
        assert.match(error.message, /scope_id/);
        return true;
      },
    );

    // Unknown members are refused, never ignored: a second Mind cannot ride in the input.
    await assert.rejects(
      () => mind.knowledgeWriteReceipt({ request_id: 'req-scoped', scope_id: 'another-mind' }),
      (error) => {
        assert.ok(error instanceof MindcoreError);
        assert.equal(error.code, 'INVALID_INPUT');
        assert.match(error.message, /scope_id/);
        return true;
      },
    );
  });

  it('serves one tenant through a host-trusted authenticated client', async () => {
    // The host names the authority root, the principal and the tenant once, at open. Every Mind
    // the client opens is then admitted by that principal and served from that tenant.
    const client = await MindcoreClient.openAuthenticated({
      authorityRoot: scratchDirectory('mindcore-authority-'),
      callerId: CALLER,
      tenant: 'acme',
      journalDir: join(root, 'authenticated-journal'),
    });
    const first = await client.createMind({ id: 'scoped_a', displayName: 'A' });
    const second = await client.createMind({ id: 'scoped_b', displayName: 'B' });

    const listedFirst = await first.knowledgeViewList(['l0']);
    const listedSecond = await second.knowledgeViewList(['l0']);
    assert.deepEqual(
      listedFirst.map((entry) => entry.entry_id),
      ['v1:scoped_a:ke_carrier'],
      'the standard list speaks the opaque v1 id of this Mind',
    );
    assert.deepEqual(
      listedSecond.map((entry) => entry.entry_id),
      ['v1:scoped_b:ke_carrier'],
      'the second Mind answers its own id for the same local carrier',
    );

    const view = await first.knowledgeView(listedFirst[0].entry_id, ['l0']);
    assert.equal(view.entry_id, 'v1:scoped_a:ke_carrier');
    assert.equal(typeof view.revision, 'number');

    // The other Mind's id is the facade's named refusal: no scope matches it, and the binding
    // neither rewrites nor strips it.
    await assert.rejects(
      () => first.knowledgeView(listedSecond[0].entry_id, ['l0']),
      (error) => {
        assert.ok(error instanceof MindcoreError);
        assert.equal(error.code, 'INVALID_INPUT');
        assert.deepEqual(error.details, {
          field: 'entry_id',
          reason: 'ENTRY_ID_SCOPE_MISMATCH',
        });
        return true;
      },
    );

    // An authorized lookup of a request id nobody wrote is the decider's `unknown`.
    const receipt = await first.knowledgeWriteReceipt({ request_id: 'never-written' });
    assert.equal(receipt.request_id, 'never-written');
    assert.equal(receipt.state, 'unknown');
    assert.deepEqual(receipt.outcomes, []);

    // The old direct-store reads keep answering on the same authenticated handle.
    const carrier = await first.knowledgeGet('ke_carrier');
    assert.equal(carrier.entry_id, 'ke_carrier');
    assert.deepEqual(
      (await first.knowledgeList()).map((entry) => entry.entry_id),
      ['ke_carrier'],
    );
  });

  it('mirrors the generated SPOKE 0.20 wire types', () => {
    const compiler = conformanceCompiler();
    assert.ok(
      compiler,
      'the generated-type conformance check requires bindings/node devDependencies; ' +
        'install them with `npm install` before running this suite',
    );
    const here = dirname(fileURLToPath(import.meta.url));
    const checked = spawnSync(
      process.execPath,
      [
        compiler,
        '--noEmit',
        '--strict',
        '--target',
        'es2022',
        '--module',
        'nodenext',
        '--moduleResolution',
        'nodenext',
        join(here, 'conformance.ts'),
      ],
      { cwd: here, encoding: 'utf8' },
    );
    assert.equal(checked.status, 0, `${checked.stdout}${checked.stderr}`);
  });
});

/**
 * The shared M25 parity fixture on the binding form: one freshly seeded tenant per vector, the
 * fixture's tokens, preludes and expectations, and every operation through the authenticated
 * binding. The Rust harness drives the in-process and SPOKE forms over the same file.
 */
describe('the M25 parity fixture on the binding form', () => {
  const spec = readParityFixture();

  it('declares the documented format and all twenty vectors', () => {
    assert.equal(spec.format, 'mindcore.parity.v1');
    assert.deepEqual(
      spec.vectors.map((vector) => vector.id),
      Array.from({ length: 20 }, (_, index) => `P${index + 1}`),
      'the fixture declares P1-P20 in order',
    );
    assert.equal(spec.execution.mode, 'fresh-fixture-per-vector');
  });

  it('releases the scratch parent when fixture setup fails', async () => {
    // The parent is acquired before the seeder runs. A refused seed root, a failed report
    // verification and a failed Mind open (a caller with no grant) must all leave no temp
    // directory behind.
    const parents = [];
    const scratchParent = () => {
      const parent = mkdtempSync(join(tmpdir(), 'mindcore-n2-'));
      parents.push(parent);
      return parent;
    };

    // The seeder refuses a used root.
    const refused = scratchParent();
    mkdirSync(join(refused, 'seed'), { recursive: true });
    writeFileSync(join(refused, 'seed', 'occupied'), 'not a seed root');
    await assert.rejects(() => openFixture(spec, { scratchParent: refused }));

    await assert.rejects(() =>
      openFixture({ ...spec, tenant: 'not-acme' }, { scratchParent: scratchParent() }),
    );
    await assert.rejects(() =>
      openFixture({ ...spec, owner: 'prn_stranger' }, { scratchParent: scratchParent() }),
    );
    for (const parent of parents) {
      assert.equal(existsSync(parent), false, `${parent} is released after setup failure`);
    }
  });

  it('fails the reference comparison on a wrong value or an unknown identity', () => {
    const reference = readParityReference();
    const expected = reference.answers.P1[0];
    assert.equal(expected.kind, 'ok');

    // A binding frame carries the seeded snapshot; the report says which value that is.
    const snapshot = 'a'.repeat(64);
    const frame = structuredClone(expected.value);
    frame.watermark.grant_snapshot = snapshot;
    const identities = new Map([[snapshot, '<grant-snapshot>']]);
    assertReferenceAnswer(reference, 'P1', 0, { kind: 'ok', value: frame }, identities, 'identity');

    const wrongValue = structuredClone(frame);
    wrongValue.m0 = 'spc_other';
    assert.throws(
      () =>
        assertReferenceAnswer(
          reference,
          'P1',
          0,
          { kind: 'ok', value: wrongValue },
          identities,
          'wrong value',
        ),
      /not the Rust reference/,
    );

    // An identity the report does not name is not substituted, so the answer fails.
    assert.throws(
      () =>
        assertReferenceAnswer(
          reference,
          'P1',
          0,
          { kind: 'ok', value: frame },
          new Map(),
          'unknown identity',
        ),
      /not the Rust reference/,
    );

    assert.throws(
      () =>
        assertReferenceAnswer(
          reference,
          'P3',
          0,
          { kind: 'reject', code: 'INVALID_INPUT', details: undefined },
          new Map(),
          'wrong refusal',
        ),
      /reference refusal code/,
    );
  });

  for (const vector of spec.vectors) {
    it(`${vector.id}: ${vector.title}`, async () => {
      const runs = await runParityVector(spec, vector.id);
      const answers = runs.get(vector.id).answers;
      assert.equal(
        answers.length,
        vector.steps.length,
        `${vector.id} ran every declared step on the binding form`,
      );
    });
  }
});

/** The compiler and the generated package this package's conformance check reads, when installed. */
function conformanceCompiler() {
  try {
    const manifest = require.resolve('typescript/package.json');
    require.resolve('@42ch/spoke-schemas');
    return join(dirname(manifest), 'lib', 'tsc.js');
  } catch {
    return undefined;
  }
}

/** The carrier with one current-view cognition record appended, as the facade example builds it. */
function withRecord(carrier, carrierEntryId, mindId, recordId) {
  const holder = { kind: 'knowledge_entry', namespace: 'mindcore', id: carrierEntryId };
  return {
    ...carrier,
    modules: {
      ...(carrier.modules ?? {}),
      cognition: {
        records: [
          {
            kind: 'belief',
            order: 1,
            record_id: 'cog_north_gate',
            holder,
            target: { carrier: holder, target_id: 'prop_north_gate_shut', kind: 'proposition' },
            assessor: { kind: 'principal', namespace: 'mindcore', id: CALLER },
            assessor_role: 'holder_self_report',
            basis: {
              kind: 'evidence',
              evidence: [{ kind: 'memory_record', namespace: 'mindcore', id: recordId }],
            },
            assessment_context: { context_id: mindId },
            assessed_at: '2026-01-01T00:30:00Z',
            effective_at: '2026-01-01T00:30:00Z',
            view: 'current',
            q: {
              value: 0.8,
              assertion: 'belief_attribution',
              method: 'two_witness_reports',
              calibration: 'uncalibrated',
            },
            extensions: {},
          },
        ],
        world_facts: [],
        extensions: {},
      },
    },
  };
}
