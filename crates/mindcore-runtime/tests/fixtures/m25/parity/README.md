# M25 parity fixtures (`mindcore.parity.v1`)

The shared fixture set for the three-form parity contract
(`.mstar/iterations/m25-s10-standardisation/specs/scoped-parity.md` §4). It is
plain JSON with no Rust, JavaScript or SQL in it: one harness per language seeds
the described fixture state, drives its own form and compares canonical answers.

`vectors.json` is the whole contract. `crates/mindcore-runtime/tests/scoped_parity.rs`
is the Rust reference harness; `bindings/node/test.mjs` consumes the same file for the
binding form.

## Top level

| Member | Meaning |
|--------|---------|
| `format` | Must be `mindcore.parity.v1`. A harness reads no other shape. |
| `now` | The fixed RFC 3339 assembly instant. Every frame request sends it; replay sends the same one. |
| `tenant`, `owner`, `subject`, `foreign_owner` | The tenant, the authenticated principal, its subject, and the owner of the Mind the caller is not admitted to. |
| `shared_collection` | A collection admitted to Mind `a` beside its primary collection. |
| `minds` | Logical Mind names (`a`, `b`, `foreign`) mapped to the Mind ids a harness registers. |
| `seed` | Every other parity-relevant seed value and the construction order (below). |
| `documents` | The document state to seed before any vector runs. |
| `vectors` | The ordered P1–P20 declarations. |

`documents[]` entries are `{ mind, collection, entry_id, path, body, write? }`.
`collection` is `primary` (the Mind's registered collection, `mind:<mind-id>`) or
`shared`. `path` is the declared store path (`docs/…`; the default is
`docs/<entry_id>.md`), and `body` is the exact Markdown the harness publishes. `write`
is `direct` (default) or `gate`; the difference is stated in "Seed state". A harness
must seed every document before the first vector and must admit `shared_collection`
to `a`.

## Seed state

`seed` declares the rest of the state and, in `seed.construction`, the operation order
a consumer must reproduce. A harness must apply all of it before the first vector.

| Member | Value a harness must produce |
|--------|------------------------------|
| `seed.carrier` | The carrier row the registry create path writes into `mind:<a>`: `{ body: {}, canonical_name: "ke_carrier carrier", entry_id: "ke_carrier", entry_type: "character", extensions: {}, revision: 1, schema_version: 1, status: "confirmed" }`. A harness asserts the seeded row equals this value; it is the P20 bare-list item. |
| `seed.owner_grant` | The create path's one space-wide grant for the Mind's owner, `subject_id` null, `shared_access` false, with the declared capability list (`recall`, `capture`, `review`, `records_write`, `knowledge_read`, `knowledge_write`, `admin`). Asserted against the seeded row. |
| `seed.foreign_grant` | A second live grant for `owner` on the `foreign` Mind (capability `recall` only). It makes the Mind visible at the registry read, so P16 opens it and the view answers the generic `NOT_AUTHORIZED`. A registry-invisible Mind would answer `NOT_FOUND` at open. |
| `seed.shared_collection_access` | One `shared_collection_access (collection = shared_collection, space_id = a)` row, admitting the shared collection to `a`. |
| `seed.activation` | `after-direct-documents-before-gate-documents`: activate the tenant once, after the direct documents and before the gate document. |
| `seed.reflections` | The reflection basis record, personality profile, `reflect`/`records_read`/`records_write` grant, generation and capture identities (below). |

`seed.construction` restates the exact operations, in order:

1. Create each Mind through the registry create path: one `memory_spaces` row, one
   `knowledge_entries` carrier row in `mind:<mind-id>`, one `minds` registry row and
   one default capability grant for the Mind's owner.
2. Register `subject` on Mind `a` through the memory adapter's `ensure_subject` with
   the owner principal.
3. Write every `write: "direct"` document: stage `path` with `body`, publish the head,
   write its disclosure entry (`entry_type "spec"`, `canonical_name` = `entry_id`,
   `status "confirmed"`, `schema_version 1`, empty `body` and `extensions`, revision
   omitted so the store assigns 1), commit, then run the projection walk for the
   collection. The disclosure `canonical_name` is test data only: the card's name and
   path come from the compiled front matter.
4. Admit the shared collection (above).
5. Activate the tenant's knowledge claims.
6. Write every `write: "gate"` document through the knowledge write gate with
   `expected_base_revision` omitted. The entry carries `entry_type "spec"`,
   `canonical_name` = `path`, empty `body`,
   `extensions.mindcore.request_id` (unique, value not asserted),
   `extensions.mindcore.document` = `body`, and a `source_anchor` whose `source_id` is
   `path` and whose `mindcore` namespace is empty. The gate requires the compiled
   document's canonical path to name the entry id (`path_entry_id_mismatch`
   otherwise), which is why `spec.delete` declares `docs/spec.delete`, not `.md`.
7. Seed the reflection basis record and profile, and the `reflect` grant (below).

### Reflection state

`seed.reflections` is seeded in **both** settings, so the only difference between the
two fixtures is the enablement:

- `basis`: one live `memory_records` row (`record_id`, `space_id` = `a`, `subject_id` =
  `subject`, `kind`, `content_json` = `{ "text": basis.text }`, `scope_visibility
  "shared"`, `scope_context_id` null, `provenance_json` =
  `{ "source_context_ids": [], "anchors": [], "captured_by": "adapter", "captured_at":
  now }`, `import_ref_json` null, `occurred_at` null, `tombstone_json` null,
  `revision` 1, `created_at` = `updated_at` = `now`).
- `profile`: one `memory_profiles` row of `profile.kind` with `profile.document`,
  `updated_by "adapter"`, revision 1.
- `grant`: one live grant for `owner` on `a` with `grant` capabilities.

The harness generates one reflection through the production two-phase path
(`get_reflection_state` → `generate_reflection` → `complete_reflection` with
`generate.idempotency_key`) and captures the rendered body as a memory record
through the production capture + promote review (`capture.source_id`,
`capture.idempotency_key`, `capture.review_idempotency_key`) in **both** settings,
before constructing the selected serve. The serve setting never changes the
seeded database.

Under `reflections = false`, the harness then asserts `get_reflection_state`
refuses with `CAPABILITY_PORT_MISSING` on that same populated state; the
already-generated reflection record and captured body remain present.

The frame reaches memory only through its version vector: the runtime frame
session supplies no memory anchor verifier, so recalled records are named by
`watermark.memory_snapshot` identity/revision and listed in
`completeness_flags.unanchored`, never packed into `m2`. Both frames therefore
carry the same reflection-derived record identity in their watermarks; the
setting changes access to reflection state, not the frame bytes. The reflection
body itself is asserted at capture time and is not a frame member.

## Vectors

```json
{ "id": "P6", "title": "...", "requires": ["P1"], "prelude": { }, "steps": [ { "op": "...", "mind": "a", "args": {}, "expect": {} } ] }
```

- `id` — `P1` … `P20`.
- `requires` — vector ids that must run first on the same form (the referenced
  answers are the *same form's*, so each form resolves its own dependencies).
- `prelude` — a fixture-state operation applied **once per fixture**, after the
  required vectors have run and before the vector's first step on any form. Only
  `advance_document` exists: `{ op, mind, entry_id, path, body }` stages `body` at
  `expected_base_revision 1` and re-projects the collection. P3 uses it to advance a
  document after P1's watermark was captured, so P3 replays a genuinely stale
  watermark rather than a fabricated one.
- `steps[].mind` — the logical Mind the step addresses, default `a`.
- `steps[].op` — one of the operations below.
- `steps[].argsChecks` — JSON pointer → expected value on the **resolved request**
  (tokens already resolved). It proves what the step sent, not only what came back; it
  is the check that makes P2's replay request provably carry P1's watermark.
- `steps[].expect` — omitted means "compare across forms only". Present means the
  assertions below.

## Execution model (one deterministic order)

Each vector is executed against its **own freshly seeded fixture**. On that fixture the
harness first executes the vector's transitive `requires` (through the same forms),
then applies the vector's `prelude` once, then runs the vector's steps on every form
and compares them. `requires` exists only to make same-fixture data available (P1's
watermark for P2/P3, P6's handles for P7); file order is declaration order and carries
no hidden state.

Consequences a Node consumer must reproduce:

- P3's `advance_document` prelude moves a document only in P3's fixture. P4 and every
  later vector start from a fresh seed, so P4 still compares its frame to a fresh P1.
- Within one fixture, the same `requires` vector's earlier step answers are visible to
  the target (`$ref`/`$args` resolve against the current form's runs).
- P14 is the only vector that needs one fixture **per form**: each form performs its
  own fresh delete, so sharing one database would turn the second form's step 0 into a
  replay.

## Operations

Each operation names a value the form can produce; a harness maps it to its own
surface (the facade method, the SPOKE tool or the binding function).

| `op` | `args` | Answer |
|------|--------|--------|
| `assemble_frame` | The complete replay request (`mind_id`, `memory`, `counterparty_id`, `scene_ctx`, `collection`, `retrieval`, `budget`, `now`, optional `host_ext`/`watermark`). | The frame value. |
| `knowledge_view` | `{ entry_id, layers }`. | `KnowledgeViewEntry`. |
| `knowledge_view_list` | `{ layers }`. | `Vec<KnowledgeViewEntry>`. |
| `knowledge_hydrate` | `{ handles }`. | `KnowledgeHydrateResponse`. |
| `knowledge_container_view` | `{ collection?, path, layers, after? }`. | The wire container value: the declared `layers` plus `card`/`children`/`truncated`/`omitted`/`continuation` for the selected layers. |
| `knowledge_history_get` | `{ document_ref: { collection, entry_id }, revision }`. | The history value. |
| `knowledge_delete_document` | `{ document_ref, request_id }`. | The tombstone value. |
| `knowledge_write_receipt` | `{ request_id, digest? }`. | The receipt value (`digest`, `outcomes`, `request_id`, `state`). |
| `bare_list` | none. | `Vec<KnowledgeEntry>` on the old-cohort list. |
| `bare_get` | `{ entry_id }`. | `KnowledgeEntry` on the old-cohort get. |

`knowledge_container_view` over SPOKE takes `scope_id` from the step's Mind; the
harness adds it. The facade returns the typed view, so the in-process harness reduces
it with the same wire projection (`mindcore_spoke::carrier::container_value`) before
comparison. The delete and receipt are reduced with `DeletedDocument::to_value` and
`write_receipt_value`. No other reduction exists.

## Tokens

Any JSON value may be a token object (exactly one `$` key). Tokens resolve before the
step runs, and in `expect` values too.

| Token | Resolves to |
|-------|-------------|
| `{ "$mind": "a" }` | The registered Mind id. |
| `{ "$primary": "a" }` | Mind `a`'s registered collection. |
| `{ "$shared": true }` | `shared_collection`. |
| `{ "$subject": true }` | `subject`. |
| `{ "$now": true }` | `now`. |
| `{ "$v1": ["a", "x"] }` | The canonical v1 id `v1:<enc(mind)>:<enc(entry)>` (the store codec is the oracle). |
| `{ "$args": { "vector": "P1", "set": { ... } } }` | The resolved `args` of that vector's step 0 on the current form, with `set` members replaced. |
| `{ "$ref": { "vector": "P1", "path": "/watermark", "step": 0, "set": { ... } } }` | That step's answer value at the JSON pointer, with `set` replacing top-level members. `step` defaults to 0. The step may be earlier in the same vector. |

## Expectations

Canonical encoding is key-sorted compact JSON (`serde_json::to_string` of a
`serde_json::Value` in Rust, the same sort in the JavaScript harness). Every number is
an integer below `2^53`.

| Member | Assertion |
|--------|-----------|
| `kind` | `ok` or `reject`. A refusal is never an `ok`. |
| `canonical` | The answer's canonical value equals this value exactly. |
| `sameAs` | The answer's canonical value equals the referenced vector's step 0 answer, after `ignore`. |
| `ignore` | JSON pointers removed from both sides of `sameAs`. |
| `checks` | JSON pointer → expected value. An expected `{ "startsWith": "…" }` asserts a string prefix. |
| `excludes` | The answer's canonical bytes do not contain this substring. |
| `code` | The refusal code (`SpokeRejectCode::as_str`, e.g. `INVALID_INPUT`). |
| `details` | The refusal's `details` equals this value. |
| `detailsAbsent` | The refusal carries no `details`. |
| `messagePrefix` | The refusal's message starts with this string. |
| `canonicalFile` | A file in this directory holding the answer's complete canonical value. P20 uses it for the `1a036ae` bare-list baseline. |

Every step, expect or not, is compared across forms: both forms must classify alike
(ok/reject), `ok` answers must canonical-equal, refusals must carry the same `code`
and canonical `details`, and a refusal holds no value. `message` is compared only
through `messagePrefix`, because the served faces deliberately generalise some
messages.

## P1–P20

| # | Steps | What it proves |
|---|-------|----------------|
| P1 | `assemble_frame` | Fresh frame; `host_ext_keys` is `[]`. |
| P2 | `assemble_frame` (P1 + watermark) | Complete replay at the same `now` equals P1. |
| P3 | `advance_document` prelude, then `assemble_frame` (P1's unchanged watermark) | The captured watermark is stale after a real revision advance: `REVISION_CONFLICT`, no value. |
| P4 | `assemble_frame` (P1 + admitted `host_ext`) | Equal to P1 except `host_ext_keys`. |
| P5 | `assemble_frame` (P1 + `scene`) | `INVALID_INPUT` named `HOST_EXT_DECISION_BEARING`, no value. |
| P6 | `knowledge_view` l0+l1 | The view bytes and handles. |
| P7 | `knowledge_hydrate` | P6's beta handle hydrates to its own text. |
| P8 | `knowledge_hydrate` | A valid never-issued handle answers `{ spans: [] }`. |
| P9 | `knowledge_view` l2 | `INVALID_INPUT`, details `{ reason: "unsupported_view_layer", layer: "l2" }`. The pinned `spoke-operations` 0.20.0 validator supplies exactly those two members; the cohort spec is corrected to the same pinned shape, and Mindcore implements no layer logic of its own. |
| P10 | `knowledge_container_view` | The container page bytes. |
| P11 | `knowledge_container_view` l2 | `INVALID_INPUT`, no page. |
| P12 | `knowledge_history_get` | The shared collection's copy, not the primary's. |
| P13 | `knowledge_history_get` revision 999 | The retained `NOT_FOUND`. |
| P14 | `knowledge_delete_document` ×2, one independent fixture per form | A fresh delete on each form (tombstone, revision 2), then the idempotent replay. |
| P15 | `knowledge_write_receipt` | The four-member unknown receipt, no receipt body. |
| P16 | `knowledge_view` foreign Mind | `NOT_AUTHORIZED`, no details. |
| P17 | `knowledge_history_get` ×2 | Same local id, two collections, two bodies. |
| P18 | view ×2, hydrate ×2 | Two Minds, same local id and revision, own bytes and handles. |
| P19 | view ×3 | `ENTRY_ID_BARE`, `ENTRY_ID_MALFORMED`, `ENTRY_ID_SCOPE_MISMATCH`. |
| P20 | `knowledge_view_list`, `bare_list`, `bare_get` | The complete bare list equals the `p20-bare-list.json` `1a036ae` baseline; bare ids only; the `v1:` string is an unknown local id. |

`p20-bare-list.json` is the complete canonical bare list for the declared state:
`[{ body: {}, canonical_name: "ke_carrier carrier", entry_id: "ke_carrier",
entry_type: "character", extensions: {}, revision: 1, schema_version: 1, status:
"confirmed" }]`. The `minds::create` carrier writer and the bare-list query are
unchanged since `1a036ae`, and the wp1 old-client recording
(`old-client/document-free-collection-list.json`) proves the same `KnowledgeEntry`
serialization shape at that baseline, so this is the `1a036ae` answer for equivalent
state.

## Frame settings

The reflection state is seeded identically in both serve settings: the fixture always
generates one reflection through the production path and captures its rendered body, so
enablement is never confused with state.

The frame contract is **setting-insensitive** (owner-confirmed 2026-12-07).
`frame_tool::assemble` receives the host's `reflections` flag, but
`SpiMindWorkflows::assemble_mind_frame` reads the injected frame session, and
`FrameComposition`'s recall binding is constructed with
`reflections = false`; reflections live in `memory_reflections` and are never recall
records. A focused experiment on one tenant database therefore compares five answers
for the same request: the facade (in-process default),
`frame_tool::assemble(…, false, …)`, `frame_tool::assemble(…, true, …)`, and the served
tool under a `reflections = false` and a `reflections = true` serve. All five must be
canonical-equal.

The setting is materially real and is proven on the same pool: the enabled
`MemoryAdapter` lists the generated reflection (`memory.reflections.state`) while the
disabled one refuses it with `CAPABILITY_PORT_MISSING`. The frame's version vector names
the reflection-derived record (`watermark.memory_snapshot`,
`completeness_flags.unanchored`), because the runtime exposes no memory anchor verifier
and therefore no `m2` memory body channel. The harness asserts the cross-form equality
as an invariant over equivalent state and records it here; packing reflection content
into the frame would be a production contract change outside this slice.

Frame vectors run one fresh reflection-bearing fixture per vector (P1, P2, P4, P5, P3),
so P3's prelude cannot contaminate P4.

## Rust reference answers (`rust-results.json`)

`rust-results.json` is the Rust harness's complete canonical answer for every P1–P20
step: `{ "kind": "ok", "value": … }` for a success, or
`{ "kind": "reject", "code": "…", "details": … }` for a refusal (`details` is absent
when the refusal carries none). It is generated from the harness, never hand-authored.
`the_canonical_reference_matches_every_vector` regenerates it on every run and fails on
any difference; `the_canonical_reference_declares_every_step` checks that the committed
file names every vector and step and that each answer is complete.

Three identity families are minted per fixture: Git head commits, the reflection-derived
memory record, and the frame's `grant_snapshot` hash over the volatile grant rows. Only
the **particular fixture's actual identity** is replaced, by a stable role label —
`<head:<collection>:<entry_id>>`, `<record:reflection>`, `<grant-snapshot>` — so one
reference survives independent constructions. A stale, wrong or unrelated snapshot is
not a known identity: it stays literal in the normalized answer and fails the
comparison, which is what catches divergent replay state. A consumer substitutes its own
seeded commits, reflection record id and the `grant_snapshot` recorded in its
`parity-seed.json`; nothing else is replaced.

Regenerate:

```
MINDCORE_PARITY_UPDATE=1 cargo test -p mindcore-runtime --test scoped_parity \
  -- the_canonical_reference_matches_every_vector --exact
```

## Binding-form seed entrypoint

The binding form does not construct the declared state itself. The test
`seed_parity_fixture_for_the_binding_form` builds it through the production paths in the
declared order — Minds and subject, direct documents with their disclosure rows, shared
admission, claim activation, the gate write, then reflection generation and capture —
and leaves it on disk:

```
MINDCORE_PARITY_SEED_ROOT=/tmp/parity-seed \
MINDCORE_PARITY_SEED_REFLECTIONS=false \
  cargo test -p mindcore-runtime --test scoped_parity \
    -- seed_parity_fixture_for_the_binding_form --exact
```

- `MINDCORE_PARITY_SEED_ROOT` must be fresh: the root is refused if it exists and
  holds any entry — `authority/`, `journal/`, `parity-seed.json` or anything else — and
  is never mixed into or overwritten. The entrypoint then claims the root exclusively
  with `.mindcore-parity-seed.lock` (`create_new`), so a second or concurrent invocation
  cannot reuse it; exactly one claim owns the root.
- `MINDCORE_PARITY_SEED_REFLECTIONS` is `false` (default) or `true`; the seeded state is
  equivalent in both, which
  `the_seed_entrypoint_builds_the_declared_state_in_both_settings` proves by comparing
  the rendered body and every setting-independent fact.
- The entrypoint writes `<root>/parity-seed.json` (`mindcore.parity-seed.v1`): the
  authority root, tenant/database/repository/journal paths, the stored carrier, the
  owner and foreign grants, the shared admission, the activation fact, the frame's
  actual `grant_snapshot`, each document's collection/entry/path/write/version/commit,
  and the reflection id, captured record id and rendered body. It asserts the same
  facts (`assert_seed_state`), including that a gate document's commit carries its write
  attribution and settled request intent while a direct document carries neither, and
  that the captured record holds the rendered body.
- The report's `documents[].commit`, `reflection.record_id` and `grant_snapshot` are
  the identities to substitute when comparing a binding answer against
  `rust-results.json`. A value that is not one of those identities stays literal.

## Binding-form consumption (Node)

`bindings/node/parity.mjs` constructs no fixture state itself. For each vector it:

1. builds the runtime test binary once
   (`cargo test -p mindcore-runtime --test scoped_parity --no-run --message-format=json`)
   and keeps the executable cargo reports;
2. creates a fresh root inside a throwaway parent and invokes
   `seed_parity_fixture_for_the_binding_form` on it, then verifies `parity-seed.json`
   against the fixture (carrier, grants, admission, activation, document heads and the
   generated/captured reflection);
3. opens `MindcoreClient.openAuthenticated` on the report's `authority_root` and reads
   the three Minds;
4. runs the vector's own transitive `requires`, then applies a declared prelude by
   invoking `apply_parity_prelude_to_the_seeded_fixture`, which advances the document
   through the production store and refreshes the advanced document's head and version in
   `parity-seed.json`;
5. compares every answer with `rust-results.json`: the full canonical success value, or
   the refusal `code` and canonical `details`. The only substitutions are the seed
   report's `documents[].commit`, `reflection.record_id` and `grant_snapshot`; any other
   value stays literal and fails. The fixture's own expectations remain additional
   assertions.

The prelude entrypoint accepts only a root carrying the seed lock and a valid
`parity-seed.json`; an unrelated directory is refused. The generated-TypeScript
conformance stays type-level (mutual assignability with `@42ch/spoke-schemas` 0.20.0);
the package has no runtime decoder and none is invented.
