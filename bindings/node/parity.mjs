// The Node half of the M25 three-form parity harness: it consumes the shared `mindcore.parity.v1`
// fixture, opens each fixture through the approved Rust production seeder, drives the binding form
// and compares every answer with the Rust reference in `rust-results.json`. The fixture file and
// its README are the contract; the Rust harness in `crates/mindcore-runtime/tests/scoped_parity.rs`
// is the other consumer.
//
// No fixture state is constructed here: the seed entrypoint builds it through the production
// paths, writes `parity-seed.json`, and the binding opens that tenant. The only identity
// substitution is the exact set recorded in the seed report.

import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { existsSync, mkdtempSync, readFileSync, realpathSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

import { MindcoreClient, MindcoreError } from './index.js';

const here = dirname(fileURLToPath(import.meta.url));
const repositoryRoot = join(here, '../..');
/** The shared fixture directory, consumed read-only. */
const PARITY_DIRECTORY = join(
  repositoryRoot,
  'crates/mindcore-runtime/tests/fixtures/m25/parity',
);

/** The one fixture shape this harness reads. */
const PARITY_FORMAT = 'mindcore.parity.v1';
/** The Rust reference's format. */
const REFERENCE_FORMAT = 'mindcore.parity-results.v1';
/** The seed report the production seeder writes. */
const SEED_FORMAT = 'mindcore.parity-seed.v1';
/** The test names the runtime test binary runs for the binding form. */
const SEED_TEST = 'seed_parity_fixture_for_the_binding_form';
const PRELUDE_TEST = 'apply_parity_prelude_to_the_seeded_fixture';
/** The seed report's file name inside a claimed root. */
const SEED_REPORT = 'parity-seed.json';

/** The declared fixture, decoded. */
export function readParityFixture() {
  const spec = JSON.parse(readFileSync(join(PARITY_DIRECTORY, 'vectors.json'), 'utf8'));
  assert.equal(spec.format, PARITY_FORMAT, 'the fixture declares the parity format');
  return spec;
}

let cachedReference;
/** The Rust reference answers, decoded once. */
export function readParityReference() {
  cachedReference ??= (() => {
    const reference = JSON.parse(
      readFileSync(join(PARITY_DIRECTORY, 'rust-results.json'), 'utf8'),
    );
    assert.equal(reference.format, REFERENCE_FORMAT, 'the reference declares its format');
    assert.equal(reference.fixture, PARITY_FORMAT, 'the reference consumes this fixture');
    return reference;
  })();
  return cachedReference;
}

// ---------------------------------------------------------------------------------------------
// Identity and canonical encoding
// ---------------------------------------------------------------------------------------------

/** The store codec's one byte map: `a-z`, `0-9`, `-` and `_` literal; every other byte `%XX`. */
function encodeComponent(value) {
  let out = '';
  for (const byte of Buffer.from(value, 'utf8')) {
    out +=
      (byte >= 0x61 && byte <= 0x7a) ||
      (byte >= 0x30 && byte <= 0x39) ||
      byte === 0x2d ||
      byte === 0x5f
        ? String.fromCharCode(byte)
        : `%${byte.toString(16).toUpperCase().padStart(2, '0')}`;
  }
  return out;
}

/** The canonical v1 standard id the store codec produces for one `(Mind, local entry)` pair. */
function standardEntryId(mindId, entryId) {
  return `v1:${encodeComponent(mindId)}:${encodeComponent(entryId)}`;
}

/** Key-sorted compact JSON: the one canonical answer encoding the reference uses. */
function canonicalJson(value) {
  return JSON.stringify(sorted(value));
}

function sorted(value) {
  if (Array.isArray(value)) return value.map(sorted);
  if (value && typeof value === 'object') {
    const out = {};
    for (const key of Object.keys(value).sort()) out[key] = sorted(value[key]);
    return out;
  }
  return value;
}

function canonicalDetails(details) {
  return details === undefined ? 'null' : canonicalJson(details);
}

// ---------------------------------------------------------------------------------------------
// JSON pointers
// ---------------------------------------------------------------------------------------------

function at(value, pointer) {
  if (pointer === '') return value;
  let current = value;
  for (const segment of pointer.split('/').slice(1)) {
    if (current === null || current === undefined) return undefined;
    const key = segment.replaceAll('~1', '/').replaceAll('~0', '~');
    current = current[key];
  }
  return current;
}

function removeAt(value, pointer) {
  const cut = pointer.lastIndexOf('/');
  const parent = at(value, pointer.slice(0, cut));
  if (parent && typeof parent === 'object' && !Array.isArray(parent)) {
    delete parent[pointer.slice(cut + 1)];
  }
}

// ---------------------------------------------------------------------------------------------
// Tokens
// ---------------------------------------------------------------------------------------------

function mindId(spec, key) {
  const id = spec.minds[key];
  assert.ok(id, `the fixture declares no Mind ${key}`);
  return id;
}

function primaryCollection(spec, key) {
  return `mind:${mindId(spec, key)}`;
}

/** Resolve every token in `value` against one form's runs, as the fixture README states. */
function resolve(spec, runs, value) {
  if (Array.isArray(value)) return value.map((item) => resolve(spec, runs, item));
  if (value && typeof value === 'object') {
    const members = Object.entries(value);
    if (members.length === 1) {
      const [token, argument] = members[0];
      switch (token) {
        case '$mind':
          return mindId(spec, argument);
        case '$primary':
          return primaryCollection(spec, argument);
        case '$shared':
          return spec.shared_collection;
        case '$subject':
          return spec.subject;
        case '$now':
          return spec.now;
        case '$v1':
          return standardEntryId(mindId(spec, argument[0]), argument[1]);
        case '$args': {
          const run = runs.get(argument.vector);
          assert.ok(run, `$args needs ${argument.vector} to have run`);
          const args = run.args[0];
          assert.ok(args, `$args needs ${argument.vector}'s resolved arguments`);
          const base = structuredClone(args);
          for (const [key, member] of Object.entries(argument.set ?? {})) {
            base[key] = resolve(spec, runs, member);
          }
          return base;
        }
        case '$ref': {
          const run = runs.get(argument.vector);
          assert.ok(run, `$ref needs ${argument.vector} to have run`);
          const answer = run.answers[argument.step ?? 0];
          assert.ok(answer, `$ref needs ${argument.vector}'s step ${argument.step ?? 0}`);
          assert.equal(answer.kind, 'ok', `$ref needs ${argument.vector} to have answered`);
          const target = at(answer.value, argument.path ?? '');
          assert.notEqual(target, undefined, `$ref path ${argument.path} names nothing`);
          const resolved = structuredClone(target);
          for (const [key, member] of Object.entries(argument.set ?? {})) {
            assert.ok(
              resolved && typeof resolved === 'object' && !Array.isArray(resolved),
              `$ref path ${argument.path} names no object`,
            );
            resolved[key] = resolve(spec, runs, member);
          }
          return resolved;
        }
        default:
          break;
      }
    }
    return Object.fromEntries(members.map(([key, member]) => [key, resolve(spec, runs, member)]));
  }
  return value;
}

// ---------------------------------------------------------------------------------------------
// The Rust production seeder
// ---------------------------------------------------------------------------------------------

let seederBinary;
/**
 * The runtime test binary, built once: the seed and prelude entrypoints live there and need no
 * production export. Cargo reports the executable path in its JSON artifact messages.
 */
function paritySeeder() {
  if (seederBinary !== undefined) return seederBinary;
  const built = spawnSync(
    'cargo',
    [
      'test',
      '--locked',
      '-p',
      'mindcore-runtime',
      '--test',
      'scoped_parity',
      '--no-run',
      '--message-format=json',
    ],
    { cwd: repositoryRoot, encoding: 'utf8', maxBuffer: 256 * 1024 * 1024 },
  );
  assert.equal(
    built.status,
    0,
    `the parity seeder did not build:\n${built.stdout}\n${built.stderr}`,
  );
  const executable = built.stdout
    .split('\n')
    .filter(Boolean)
    .map((line) => {
      try {
        return JSON.parse(line);
      } catch {
        return undefined;
      }
    })
    .filter((message) => message && message.reason === 'compiler-artifact')
    .find((message) => message.target?.name === 'scoped_parity' && message.executable)
    ?.executable;
  assert.ok(executable, 'cargo reported the scoped_parity test binary');
  seederBinary = executable;
  return seederBinary;
}

/** Run one entrypoint test against a seed root; a refusal fails the whole run. */
function runEntrypoint(root, testName, environment = {}) {
  const result = spawnSync(paritySeeder(), [testName, '--exact', '--nocapture'], {
    encoding: 'utf8',
    env: { ...process.env, MINDCORE_PARITY_SEED_ROOT: root, ...environment },
    maxBuffer: 16 * 1024 * 1024,
  });
  assert.equal(
    result.status,
    0,
    `the parity entrypoint ${testName} failed:\n${result.stdout}\n${result.stderr}`,
  );
}

function readSeedReport(root) {
  return JSON.parse(readFileSync(join(root, SEED_REPORT), 'utf8'));
}

function headLabel(document) {
  return `<head:${document.collection}:${document.entry_id}>`;
}

/** The exact identities the seed report names: head commits, the reflection record, the snapshot. */
function seedIdentities(report) {
  const identities = new Map();
  for (const document of report.documents) identities.set(document.commit, headLabel(document));
  identities.set(report.reflection.record_id, '<record:reflection>');
  identities.set(report.grant_snapshot, '<grant-snapshot>');
  return identities;
}

function declaredCollection(spec, document) {
  return document.collection === 'shared'
    ? spec.shared_collection
    : `mind:${spec.minds[document.mind]}`;
}

/**
 * Verify the seeder's report against the fixture: the declared carrier and grants, the shared
 * admission, the activation fact, every document's declared identity and head, and the
 * generated/captured reflection. `advanced` is the one document a prelude moved.
 */
function verifySeedReport(spec, report, root, advanced = undefined) {
  assert.equal(report.format, SEED_FORMAT, 'the seeder wrote its report format');
  assert.equal(report.fixture, spec.format);
  assert.equal(report.tenant, spec.tenant);
  assert.equal(report.reflections, false);
  assert.equal(report.activation, true);
  assert.deepEqual(canonicalJson(report.carrier), canonicalJson(spec.seed.carrier));
  assert.deepEqual(
    [...report.owner_grant].sort(),
    [...spec.seed.owner_grant.capabilities].sort(),
    'the owner grant is the declaration',
  );
  assert.deepEqual(report.foreign_grant, spec.seed.foreign_grant.capabilities);
  assert.deepEqual(report.shared_collection_access, {
    collection: spec.shared_collection,
    space_id: spec.minds.a,
  });
  // The tenant directory is canonicalized by the authority layer (`/var` and `/private/var` on
  // macOS name one directory); the report's root paths echo the caller's spelling.
  const resolved = (path) => realpathSync(path);
  assert.equal(resolved(report.authority_root), resolved(join(root, 'authority')));
  assert.equal(resolved(report.journal), resolved(join(root, 'journal')));
  assert.equal(
    resolved(report.tenant_directory),
    resolved(join(root, 'authority', 'tenants', spec.tenant)),
  );
  assert.equal(resolved(report.database), resolved(join(report.tenant_directory, 'authority.sqlite3')));
  assert.equal(resolved(report.repository), resolved(join(report.tenant_directory, 'knowledge.git')));
  for (const path of [
    report.authority_root,
    report.database,
    report.repository,
    report.journal,
  ]) {
    assert.ok(existsSync(path), `${path} exists`);
  }
  assert.match(report.grant_snapshot, /^[0-9a-f]{64}$/);
  assert.ok(report.reflection.reflection_id, 'the reflection has an identity');
  assert.ok(report.reflection.record_id, 'the captured reflection record has an identity');
  assert.ok(report.reflection.body_text.startsWith('# Reflection'));

  assert.equal(report.documents.length, spec.documents.length);
  for (const document of spec.documents) {
    const collection = declaredCollection(spec, document);
    const seeded = report.documents.find(
      (candidate) =>
        candidate.collection === collection && candidate.entry_id === document.entry_id,
    );
    assert.ok(seeded, `${collection}/${document.entry_id} is seeded`);
    assert.equal(seeded.mind, document.mind);
    assert.equal(seeded.path, document.path ?? `docs/${document.entry_id}.md`);
    assert.equal(seeded.write, document.write ?? 'direct');
    const moved =
      advanced &&
      advanced.collection === collection &&
      advanced.entry_id === document.entry_id;
    assert.equal(seeded.version, moved ? advanced.version : 1);
    assert.match(seeded.commit, /^[0-9a-f]{40}$/);
  }
}

// ---------------------------------------------------------------------------------------------
// The binding form
// ---------------------------------------------------------------------------------------------

/**
 * Open one fresh fixture: a named root inside a throwaway parent, seeded by the production
 * entrypoint and then opened by the authenticated binding client. Any setup failure releases
 * the parent; a successful fixture keeps its own `close()`.
 *
 * `scratchParent` is a test-only seam: a caller may name the parent so a setup-failure
 * regression can observe that it was released.
 */
export async function openFixture(spec, { scratchParent } = {}) {
  const parent = scratchParent ?? mkdtempSync(join(tmpdir(), 'mindcore-parity-'));
  try {
    const root = join(parent, 'seed');
    runEntrypoint(root, SEED_TEST, { MINDCORE_PARITY_SEED_REFLECTIONS: 'false' });
    const report = readSeedReport(root);
    verifySeedReport(spec, report, root);
    const client = await MindcoreClient.openAuthenticated({
      authorityRoot: report.authority_root,
      callerId: spec.owner,
      tenant: spec.tenant,
      journalDir: report.journal,
    });
    return {
      spec,
      root,
      report,
      identities: seedIdentities(report),
      views: {
        a: await client.getMind(spec.minds.a),
        b: await client.getMind(spec.minds.b),
        foreign: await client.getMind(spec.minds.foreign),
      },
      close() {
        rmSync(parent, { recursive: true, force: true });
      },
    };
  } catch (error) {
    // Setup stopped before a fixture existed but after the parent was acquired: the parent is
    // test-owned from that moment, so it goes here rather than in a caller's `finally`.
    rmSync(parent, { recursive: true, force: true });
    throw error;
  }
}

/**
 * Apply the declared fixture-state operation through the Rust entrypoint, after the required
 * vectors have run, and refresh the seed report with the advanced document head.
 */
function applyPrelude(spec, fixture, prelude, vectorId) {
  assert.equal(
    prelude.op,
    'advance_document',
    `the fixture names an unknown prelude ${prelude.op}`,
  );
  const collection = primaryCollection(spec, prelude.mind);
  const before = fixture.report.documents.find(
    (document) =>
      document.collection === collection && document.entry_id === prelude.entry_id,
  );
  assert.ok(before, `the prelude advances a seeded ${collection}/${prelude.entry_id}`);
  assert.equal(before.version, 1, 'the prelude advances the seeded revision 1');

  runEntrypoint(fixture.root, PRELUDE_TEST, { MINDCORE_PARITY_PRELUDE: vectorId });
  const refreshed = readSeedReport(fixture.root);
  verifySeedReport(spec, refreshed, fixture.root, {
    collection,
    entry_id: prelude.entry_id,
    version: 2,
  });
  const after = refreshed.documents.find(
    (document) =>
      document.collection === collection && document.entry_id === prelude.entry_id,
  );
  assert.notEqual(after.commit, before.commit, 'the prelude publishes a new head');

  fixture.report = refreshed;
  // The prelude's head is new; the pre-prelude head stays known for the answers already taken.
  for (const document of refreshed.documents) {
    fixture.identities.set(document.commit, headLabel(document));
  }
}

function ok(value) {
  return { kind: 'ok', value };
}

async function applyStep(views, step, args) {
  const view = views[step.mind ?? 'a'];
  assert.ok(view, `the fixture names no Mind ${step.mind}`);
  try {
    switch (step.op) {
      case 'assemble_frame':
        return ok(await view.assembleFrame(args));
      case 'knowledge_view':
        return ok(await view.knowledgeView(args.entry_id, args.layers));
      case 'knowledge_view_list':
        return ok(await view.knowledgeViewList(args.layers));
      case 'knowledge_hydrate':
        return ok(await view.knowledgeHydrate(args.handles));
      case 'knowledge_container_view':
        return ok(await view.knowledgeContainerView(args));
      case 'knowledge_history_get':
        return ok(await view.knowledgeHistoryGet(args));
      case 'knowledge_delete_document':
        return ok(await view.knowledgeDeleteDocument(args));
      case 'knowledge_write_receipt':
        return ok(await view.knowledgeWriteReceipt(args));
      case 'bare_list':
        return ok(await view.knowledgeList());
      case 'bare_get':
        return ok(await view.knowledgeGet(args.entry_id));
      default:
        throw new Error(`the binding form does not serve ${step.op}`);
    }
  } catch (error) {
    if (!(error instanceof MindcoreError)) throw error;
    // A refusal holds no value: the one settle path answers code, message and details only.
    assert.equal(Object.hasOwn(error, 'value'), false, `${step.op} answered a refusal with a value`);
    return {
      kind: 'reject',
      code: error.code,
      message: error.message,
      details: error.details,
    };
  }
}

// ---------------------------------------------------------------------------------------------
// The Rust reference comparison
// ---------------------------------------------------------------------------------------------

/** Replace exactly the identities the seed report names; every other value stays literal. */
function normalizeIdentities(value, identities) {
  if (Array.isArray(value)) return value.map((item) => normalizeIdentities(item, identities));
  if (value && typeof value === 'object') {
    return Object.fromEntries(
      Object.entries(value).map(([key, member]) => [
        key,
        normalizeIdentities(member, identities),
      ]),
    );
  }
  if (typeof value === 'string' && identities.has(value)) return identities.get(value);
  return value;
}

/**
 * Compare one binding answer with the Rust reference's full canonical answer: the success value,
 * or the refusal's code and canonical details. Only the seed report's identities are substituted,
 * so a wrong value or an unknown identity fails.
 */
export function assertReferenceAnswer(
  reference,
  vectorId,
  stepIndex,
  answer,
  identities,
  context,
) {
  const expected = reference.answers?.[vectorId]?.[stepIndex];
  assert.ok(expected, `${context}: the reference names ${vectorId} step ${stepIndex}`);
  assert.equal(
    answer.kind,
    expected.kind,
    `${context}: the reference classifies the step as ${expected.kind}`,
  );
  if (expected.kind === 'ok') {
    assert.ok(expected.value !== undefined, `${context}: the reference answer carries a value`);
    assert.equal(
      canonicalJson(normalizeIdentities(answer.value, identities)),
      canonicalJson(expected.value),
      `${context}: the binding answer is not the Rust reference`,
    );
    return;
  }
  assert.equal(answer.code, expected.code, `${context}: the reference refusal code`);
  assert.equal(
    canonicalDetails(answer.details),
    expected.details === undefined ? 'null' : canonicalJson(expected.details),
    `${context}: the reference refusal details`,
  );
}

function assertExpectation(spec, runs, expectation, answer, context) {
  const kind = expectation.kind;
  if (kind === 'ok') {
    assert.equal(answer.kind, 'ok', `${context}: expected a value, got the ${answer.code} refusal`);
    const value = answer.value;
    if (expectation.canonical !== undefined) {
      assert.equal(
        canonicalJson(value),
        canonicalJson(resolve(spec, runs, expectation.canonical)),
        `${context}: canonical value differs`,
      );
    }
    if (expectation.canonicalFile !== undefined) {
      const expected = JSON.parse(
        readFileSync(join(PARITY_DIRECTORY, expectation.canonicalFile), 'utf8'),
      );
      assert.equal(
        canonicalJson(value),
        canonicalJson(expected),
        `${context}: the complete canonical answer is not the ${expectation.canonicalFile} baseline`,
      );
    }
    if (expectation.sameAs !== undefined) {
      const other = runs.get(expectation.sameAs)?.answers[0];
      assert.ok(other, `${context}: no ${expectation.sameAs} answer to compare`);
      assert.equal(other.kind, 'ok', `${context}: ${expectation.sameAs} did not answer`);
      const left = structuredClone(value);
      const right = structuredClone(other.value);
      for (const pointer of expectation.ignore ?? []) {
        removeAt(left, pointer);
        removeAt(right, pointer);
      }
      assert.equal(canonicalJson(left), canonicalJson(right), `${context}: not the same as ${expectation.sameAs}`);
    }
    for (const [pointer, expected] of Object.entries(expectation.checks ?? {})) {
      const actual = at(value, pointer);
      assert.notEqual(actual, undefined, `${context}: no value at ${pointer}`);
      const resolved = resolve(spec, runs, expected);
      if (resolved && typeof resolved === 'object' && typeof resolved.startsWith === 'string') {
        assert.equal(typeof actual, 'string', `${context}: ${pointer} is not a string`);
        assert.ok(
          actual.startsWith(resolved.startsWith),
          `${context}: ${pointer} does not start with ${JSON.stringify(resolved.startsWith)}`,
        );
      } else {
        assert.deepEqual(actual, resolved, `${context}: ${pointer} differs`);
      }
    }
    if (expectation.excludes !== undefined) {
      assert.ok(
        !canonicalJson(value).includes(expectation.excludes),
        `${context}: the answer carries the excluded ${expectation.excludes}`,
      );
    }
    return;
  }
  assert.equal(kind, 'reject', `${context}: unknown expectation kind ${kind}`);
  assert.equal(answer.kind, 'reject', `${context}: expected a refusal, got a value`);
  if (expectation.code !== undefined) {
    assert.equal(answer.code, expectation.code, `${context}: refusal code`);
  }
  if (expectation.details !== undefined) {
    const expected = resolve(spec, runs, expectation.details);
    assert.notEqual(answer.details, undefined, `${context}: expected details, the refusal carries none`);
    assert.equal(canonicalDetails(answer.details), canonicalJson(expected), `${context}: refusal details`);
  }
  if (expectation.detailsAbsent) {
    assert.equal(answer.details, undefined, `${context}: the refusal carries unexpected details`);
  }
  if (expectation.messagePrefix !== undefined) {
    assert.ok(
      answer.message.startsWith(expectation.messagePrefix),
      `${context}: the refusal message does not start with ${JSON.stringify(expectation.messagePrefix)}`,
    );
  }
}

/** The vector plus its transitive `requires`, in dependency order. */
function vectorOrder(spec, id) {
  const seen = new Set();
  const ordered = [];
  const visit = (vectorId) => {
    if (seen.has(vectorId)) return;
    seen.add(vectorId);
    const vector = spec.vectors.find((candidate) => candidate.id === vectorId);
    assert.ok(vector, `the fixture declares no vector ${vectorId}`);
    for (const required of vector.requires ?? []) visit(required);
    ordered.push(vector);
  };
  visit(id);
  return ordered;
}

/**
 * Run one vector on the binding form over its own Rust-seeded fixture: the transitive `requires`
 * first, then the vector's prelude through the Rust entrypoint, then every step with the
 * fixture's own expectation and the full Rust reference comparison.
 */
export async function runParityVector(spec, id) {
  const reference = readParityReference();
  const fixture = await openFixture(spec);
  const runs = new Map();
  try {
    for (const vector of vectorOrder(spec, id)) {
      if (vector.prelude) applyPrelude(spec, fixture, vector.prelude, vector.id);
      if (runs.has(vector.id)) continue;
      const run = { args: [], answers: [] };
      runs.set(vector.id, run);
      for (const [index, step] of vector.steps.entries()) {
        const context = `${vector.id} step ${index}`;
        const args = resolve(spec, runs, step.args ?? {});
        for (const [pointer, expected] of Object.entries(step.argsChecks ?? {})) {
          assert.deepEqual(
            at(args, pointer),
            resolve(spec, runs, expected),
            `${context}: the request's ${pointer}`,
          );
        }
        const answer = await applyStep(fixture.views, step, args);
        if (step.expect) {
          assertExpectation(spec, runs, step.expect, answer, context);
        }
        assertReferenceAnswer(
          reference,
          vector.id,
          index,
          answer,
          fixture.identities,
          context,
        );
        run.args.push(args);
        run.answers.push(answer);
      }
    }
    return runs;
  } finally {
    fixture.close();
  }
}
