// The Node half of the M25 three-form parity harness: it reads the shared `mindcore.parity.v1`
// fixture, seeds the declared authority/document state, drives the binding form and asserts the
// shared expectations. The fixture file and its README are the contract; the Rust reference
// harness in `crates/mindcore-runtime/tests/scoped_parity.rs` is the other consumer.
//
// Seeding is test-only and direct (SQLite rows and bare-Git commits under the tenant directory)
// because the fixture state includes documents the production binding has no seed operation for.
// Every operation the vectors name goes through the authenticated binding.

import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { DatabaseSync } from 'node:sqlite';
import { fileURLToPath } from 'node:url';

import { MindcoreClient, MindcoreError } from './index.js';

const here = dirname(fileURLToPath(import.meta.url));
/** The shared fixture directory, consumed read-only. */
const PARITY_DIRECTORY = join(
  here,
  '../../crates/mindcore-runtime/tests/fixtures/m25/parity',
);

/** The one fixture shape this harness reads. */
const PARITY_FORMAT = 'mindcore.parity.v1';

/** The declared fixture, decoded. */
export function readParityFixture() {
  const spec = JSON.parse(readFileSync(join(PARITY_DIRECTORY, 'vectors.json'), 'utf8'));
  assert.equal(spec.format, PARITY_FORMAT, 'the fixture declares the parity format');
  return spec;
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

/** Key-sorted compact JSON: the one canonical answer encoding the fixture compares. */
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
// The bare document repository
// ---------------------------------------------------------------------------------------------

const DOCUMENT_IDENTITY = {
  GIT_AUTHOR_NAME: 'mindcore-knowledge',
  GIT_AUTHOR_EMAIL: 'knowledge@mindcore.invalid',
  GIT_COMMITTER_NAME: 'mindcore-knowledge',
  GIT_COMMITTER_EMAIL: 'knowledge@mindcore.invalid',
};

/** The tenant's bare repository, written with the store's own commit layout. */
class DocumentRepository {
  #path;

  constructor(path) {
    this.#path = path;
  }

  #git(args, input) {
    const result = spawnSync('git', [`--git-dir=${this.#path}`, ...args], {
      input,
      encoding: 'utf8',
      env: { ...process.env, ...DOCUMENT_IDENTITY },
    });
    assert.equal(result.status, 0, `git ${args.join(' ')}: ${result.stderr}`);
    return result.stdout.trim();
  }

  /** The document's head, or `undefined` when the ref names nothing. */
  head(collection, entryId) {
    const result = spawnSync(
      'git',
      [
        `--git-dir=${this.#path}`,
        'rev-parse',
        '--verify',
        '--quiet',
        `refs/mindcore/docs/${encodeComponent(collection)}/${encodeComponent(entryId)}/head`,
      ],
      { encoding: 'utf8', env: { ...process.env, ...DOCUMENT_IDENTITY } },
    );
    return result.status === 0 ? result.stdout.trim() : undefined;
  }

  /** The version and parent a head commit carries, read from its trailers. */
  version(collection, entryId) {
    const head = this.head(collection, entryId);
    if (!head) return 0;
    const message = this.#git(['cat-file', 'commit', head]);
    const match = /^Document-Version: (\d+)$/m.exec(message);
    assert.ok(match, `the head of ${collection}/${entryId} carries a version trailer`);
    return Number(match[1]);
  }

  /**
   * Publish one document version: the body tree, the store's trailer message and the head ref.
   * A version advance names its parent, exactly as a staged-then-published revision does.
   */
  publish(collection, entryId, path, body, { parent, version } = {}) {
    assert.ok(path && !path.split('/').some((segment) => segment === ''), `a path: ${path}`);
    const blob = this.#git(['hash-object', '-w', '--stdin'], body);
    const segments = path.split('/').reverse();
    let tree = this.#git(['mktree'], `100644 blob ${blob}\t${segments[0]}\n`);
    for (const segment of segments.slice(1)) {
      tree = this.#git(['mktree'], `040000 tree ${tree}\t${segment}\n`);
    }
    // `Attribution::none` composes no `Write-*` line: the fixture's seed writes carry none.
    const message =
      `mindcore document v${version}\n\nDocument-Version: ${version}\n` +
      `Document-State: live\nDocument-Address: ${encodeComponent(collection)}/` +
      `${encodeComponent(entryId)}\n`;
    const commit = this.#git(
      ['commit-tree', tree, ...(parent ? ['-p', parent] : []), '-F', '-'],
      message,
    );
    this.#git([
      'update-ref',
      `refs/mindcore/docs/${encodeComponent(collection)}/${encodeComponent(entryId)}/head`,
      commit,
    ]);
    return { commit, version };
  }
}

// ---------------------------------------------------------------------------------------------
// The fixture
// ---------------------------------------------------------------------------------------------

/** Seed the declared document and authority state, then open the binding form over it. */
export async function openFixture(spec) {
  const root = mkdtempSync(join(tmpdir(), 'mindcore-parity-'));
  const tenantDirectory = join(root, 'tenants', spec.tenant);
  const databasePath = join(tenantDirectory, 'authority.sqlite3');
  const repository = new DocumentRepository(join(tenantDirectory, 'knowledge.git'));
  const journalDir = join(root, 'journal');
  const authenticated = { authorityRoot: root, tenant: spec.tenant, journalDir };

  // 1. Every Mind through the registry create path. `a` and `b` belong to the fixture owner;
  // `foreign` is created by its own owner so the caller's only grant on it is the declared
  // recall grant, seeded below.
  const client = await MindcoreClient.openAuthenticated({
    ...authenticated,
    callerId: spec.owner,
  });
  const created = {};
  for (const key of ['a', 'b']) {
    created[key] = await client.createMind({ id: mindId(spec, key) });
  }
  const foreignOwner = await MindcoreClient.openAuthenticated({
    ...authenticated,
    callerId: spec.foreign_owner,
  });
  created.foreign = await foreignOwner.createMind({ id: mindId(spec, 'foreign') });

  // 2. The subject on Mind `a`, through the memory adapter's own provisioning duty.
  await client.ensureSubject(mindId(spec, 'a'), spec.subject);

  const database = new DatabaseSync(databasePath);
  const heads = new Map();
  try {
    // 3. Every direct document: head commit, disclosure row, projection on the first read.
    for (const document of spec.documents.filter((doc) => (doc.write ?? 'direct') === 'direct')) {
      seedDirectDocument(spec, repository, database, heads, document);
    }

    // 4. The shared collection, admitted to Mind `a` when a document lives there.
    if (spec.documents.some((document) => document.collection === 'shared')) {
      assert.ok(
        spec.seed.shared_collection_access,
        'a shared document needs the declared shared_collection_access row',
      );
      database
        .prepare('INSERT INTO shared_collection_access (collection, space_id) VALUES (?, ?)')
        .run(spec.shared_collection, mindId(spec, 'a'));
    }

    // 5. The tenant's claims were activated by the authenticated open: the binding performs that
    // host duty before a client can serve a gate write, so it necessarily precedes these seeds.

    // 6. Every gate document: the same head commit, plus the disclosure row the gate writes.
    for (const document of spec.documents.filter((doc) => doc.write === 'gate')) {
      seedGateDocument(spec, repository, database, heads, document);
    }

    // 7. The reflection state the frame reads: the basis record, the personality profile and the
    // reflection grant. The binding exposes no reflection generator, so the image itself is not
    // produced here; no P1-P20 member reads reflection content, and the capture identity below
    // still runs through the production capture path.
    seedReflectionState(spec, database);
    seedGrant(database, mindId(spec, 'a'), spec.owner, spec.seed.reflections.grant, spec.now);
    // The foreign Mind is registry-visible to the caller through this recall-only grant, which
    // admits the open and still refuses every knowledge read.
    seedGrant(
      database,
      mindId(spec, 'foreign'),
      spec.owner,
      spec.seed.foreign_grant.capabilities,
      spec.now,
    );
  } finally {
    database.close();
  }

  // The fixture's capture identity runs through the binding's own capture + promote review. The
  // captured body is the declared basis text because the reflection generator has no binding
  // surface; the record is what the frame's version vector names as unanchored.
  const reflections = spec.seed.reflections;
  const bodyText = reflections.basis.text;
  const captured = await created.a.capture({
    subject: spec.subject,
    content: { text: bodyText },
    extensions: {
      mindcore: {
        source_id: reflections.capture.source_id,
        quote_span: { start: 0, end: Buffer.byteLength(bodyText, 'utf8') },
      },
    },
    idempotencyKey: reflections.capture.idempotency_key,
  });
  const candidate = captured.result.candidate_ids[0];
  assert.ok(candidate, 'the reflection capture stages one candidate');
  await created.a.review(
    candidate,
    { action: 'promote' },
    reflections.capture.review_idempotency_key,
  );

  const views = {
    a: created.a,
    b: created.b,
    foreign: await client.getMind(mindId(spec, 'foreign')),
  };

  const fixture = {
    spec,
    root,
    databasePath,
    repository,
    heads,
    views,
    close() {
      rmSync(root, { recursive: true, force: true });
    },
  };
  assertSeed(spec, fixture);
  return fixture;
}

function resolvedPath(document) {
  return document.path ?? `docs/${document.entry_id}.md`;
}

function collectionOf(spec, document) {
  switch (document.collection) {
    case 'primary':
      return primaryCollection(spec, document.mind);
    case 'shared':
      return spec.shared_collection;
    default:
      throw new Error(`the fixture names an unknown collection ${document.collection}`);
  }
}

function disclosurePayload(document, { gated }) {
  const entry = {
    schema_version: 1,
    entry_id: document.entry_id,
    entry_type: 'spec',
    canonical_name: gated ? resolvedPath(document) : document.entry_id,
    status: 'confirmed',
    body: {},
    extensions: {},
    revision: 1,
  };
  if (gated) {
    const path = resolvedPath(document);
    entry.extensions = {
      mindcore: { request_id: `parity-seed-${document.entry_id}`, document: document.body },
    };
    entry.source_anchor = { schema_version: 1, source_id: path, extensions: { mindcore: {} } };
  }
  return entry;
}

function insertDisclosure(database, spec, entry, document) {
  const now = spec.now;
  database
    .prepare(
      'INSERT INTO knowledge_entries ' +
        '(collection, entry_id, revision, payload, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?)',
    )
    .run(
      collectionOf(spec, document),
      document.entry_id,
      1,
      JSON.stringify(entry),
      now,
      now,
    );
}

function seedDirectDocument(spec, repository, database, heads, document) {
  const head = repository.publish(
    collectionOf(spec, document),
    document.entry_id,
    resolvedPath(document),
    document.body,
    { version: 1 },
  );
  heads.set(`${collectionOf(spec, document)}\0${document.entry_id}`, head);
  insertDisclosure(database, spec, disclosurePayload(document, { gated: false }), document);
}

function seedGateDocument(spec, repository, database, heads, document) {
  const head = repository.publish(
    collectionOf(spec, document),
    document.entry_id,
    resolvedPath(document),
    document.body,
    { version: 1 },
  );
  heads.set(`${collectionOf(spec, document)}\0${document.entry_id}`, head);
  insertDisclosure(database, spec, disclosurePayload(document, { gated: true }), document);
}

function seedGrant(database, mind, principal, capabilities, now) {
  database
    .prepare(
      'INSERT INTO memory_grants ' +
        '(grant_id, space_id, subject_id, principal_id, capabilities_json, context_ids_json, ' +
        "shared_access, expires_at, revoked_at, revision, created_at) VALUES (?, ?, NULL, ?, ?, '[]', 0, NULL, NULL, 1, ?)",
    )
    .run(
      `grt_parity_${mind}_${principal}`,
      mind,
      principal,
      JSON.stringify(capabilities),
      now,
    );
}

function seedReflectionState(spec, database) {
  const reflections = spec.seed.reflections;
  database
    .prepare(
      'INSERT INTO memory_records ' +
        '(record_id, space_id, subject_id, kind, content_json, scope_visibility, scope_context_id, ' +
        'provenance_json, import_ref_json, occurred_at, tombstone_json, revision, created_at, updated_at) ' +
        "VALUES (?, ?, ?, ?, ?, 'shared', NULL, ?, NULL, NULL, NULL, 1, ?, ?)",
    )
    .run(
      reflections.basis.record_id,
      mindId(spec, 'a'),
      spec.subject,
      reflections.basis.kind,
      JSON.stringify({ text: reflections.basis.text }),
      JSON.stringify({
        source_context_ids: [],
        anchors: [],
        captured_by: 'adapter',
        captured_at: spec.now,
      }),
      spec.now,
      spec.now,
    );
  database
    .prepare(
      'INSERT INTO memory_profiles ' +
        '(space_id, subject_id, profile_kind, document_json, updated_by, revision, created_at, updated_at) ' +
        'VALUES (?, ?, ?, ?, ?, 1, ?, ?)',
    )
    .run(
      mindId(spec, 'a'),
      spec.subject,
      reflections.profile.kind,
      JSON.stringify(reflections.profile.document),
      'adapter',
      spec.now,
      spec.now,
    );
}

/**
 * The README's own assertions: the declared carrier, owner grant, foreign grant, shared
 * admission, reflection state and document heads are the state the vectors run over.
 */
function assertSeed(spec, fixture) {
  const database = new DatabaseSync(fixture.databasePath);
  try {
    const carrier = database
      .prepare('SELECT payload FROM knowledge_entries WHERE collection = ? AND entry_id = ?')
      .get(primaryCollection(spec, 'a'), 'ke_carrier');
    assert.ok(carrier, 'the create path seeded the carrier row');
    assert.equal(
      canonicalJson(JSON.parse(carrier.payload)),
      canonicalJson(spec.seed.carrier),
      'the seeded carrier is the fixture declaration',
    );

    const ownerGrant = database
      .prepare(
        'SELECT capabilities_json, subject_id, shared_access FROM memory_grants WHERE space_id = ? ' +
          'AND principal_id = ? AND subject_id IS NULL AND revoked_at IS NULL ' +
          'ORDER BY grant_id LIMIT 1',
      )
      .get(mindId(spec, 'a'), spec.owner);
    assert.ok(ownerGrant, 'the create path seeded the owner grant');
    assert.deepEqual(
      JSON.parse(ownerGrant.capabilities_json).sort(),
      [...spec.seed.owner_grant.capabilities].sort(),
      'the seeded owner grant is the fixture declaration',
    );
    assert.equal(ownerGrant.subject_id, null);
    assert.equal(ownerGrant.shared_access, 0);

    const foreignGrant = database
      .prepare(
        'SELECT capabilities_json FROM memory_grants WHERE space_id = ? AND principal_id = ? ' +
          'AND subject_id IS NULL AND revoked_at IS NULL',
      )
      .get(mindId(spec, 'foreign'), spec.owner);
    assert.ok(foreignGrant, 'the foreign Mind carries the declared recall grant');
    assert.deepEqual(JSON.parse(foreignGrant.capabilities_json), spec.seed.foreign_grant.capabilities);

    if (spec.documents.some((document) => document.collection === 'shared')) {
      const admission = database
        .prepare('SELECT space_id FROM shared_collection_access WHERE collection = ?')
        .get(spec.shared_collection);
      assert.equal(admission?.space_id, mindId(spec, 'a'));
    }

    const basis = database
      .prepare('SELECT content_json, revision FROM memory_records WHERE record_id = ?')
      .get(spec.seed.reflections.basis.record_id);
    assert.deepEqual(JSON.parse(basis.content_json), { text: spec.seed.reflections.basis.text });
    assert.equal(basis.revision, 1);

    const profile = database
      .prepare(
        'SELECT document_json, updated_by FROM memory_profiles WHERE space_id = ? AND subject_id = ?',
      )
      .get(mindId(spec, 'a'), spec.subject);
    assert.deepEqual(JSON.parse(profile.document_json), spec.seed.reflections.profile.document);
    assert.equal(profile.updated_by, 'adapter');
  } finally {
    database.close();
  }

  for (const document of spec.documents) {
    const collection = collectionOf(spec, document);
    assert.ok(
      fixture.repository.head(collection, document.entry_id),
      `${collection}/${document.entry_id} has a published head`,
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

// ---------------------------------------------------------------------------------------------
// The binding form
// ---------------------------------------------------------------------------------------------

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

/**
 * Run one vector on the binding form over its own fresh fixture: the transitive `requires`
 * first, then the vector's prelude once, then every step with its expectation.
 */
export async function runParityVector(spec, id) {
  const fixture = await openFixture(spec);
  const runs = new Map();
  try {
    for (const vector of vectorOrder(spec, id)) {
      if (vector.prelude) applyPrelude(spec, fixture, vector.prelude);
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
        } else {
          // No per-form expectation exists; the step must still classify as an answer here.
          assert.equal(answer.kind, 'ok', `${context}: the fixture declares no refusal`);
        }
        run.args.push(args);
        run.answers.push(answer);
      }
    }
    return runs;
  } finally {
    fixture.close();
  }
}

/** Apply the one declared fixture-state operation, once per fixture. */
function applyPrelude(spec, fixture, prelude) {
  assert.equal(prelude.op, 'advance_document', `the fixture names an unknown prelude ${prelude.op}`);
  const collection = primaryCollection(spec, prelude.mind);
  const head = fixture.repository.head(collection, prelude.entry_id);
  assert.ok(head, `the prelude advances a published ${collection}/${prelude.entry_id}`);
  const version = fixture.repository.version(collection, prelude.entry_id);
  assert.equal(version, 1, 'the prelude advances the seeded revision 1');
  fixture.repository.publish(collection, prelude.entry_id, prelude.path, prelude.body, {
    parent: head,
    version: version + 1,
  });
}
