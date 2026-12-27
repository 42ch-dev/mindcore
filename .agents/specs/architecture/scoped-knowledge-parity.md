# Architecture: Scoped Knowledge and three-form parity

## Scope

This page covers the shared in-process scoped Knowledge entry, its `Mind` facade,
the SPOKE surface, the `mindcore-nshm` Native Shell module, and the parity coverage
that compares the facade, SPOKE and nshm forms.

It leaves out new retrieval semantics, a Mindcore SDK generator, baseline serving,
release policy and cross-runtime federation of v1 ids.

## Current state

### Shared in-process entry

`ScopedKnowledge` wraps `MindKnowledgePort` and owns the standard view/list/span
reads plus the retained container, history, delete and write-receipt operations.
The SPOKE tool handlers and `Mind` facade delegate to this implementation; the
nshm module delegates to `Mind` facade methods and constructs no second admission
path.

`Mind` exposes eight scoped facade methods:

- `knowledge_view`, `knowledge_view_list`, `knowledge_hydrate`
- `knowledge_container_view`, `knowledge_history_get`,
  `knowledge_delete_document`, `knowledge_write_receipt`
- `assemble_frame`

Each method resolves the opened Mind's own scope. `knowledge_container_view_wire`
is a wire-facing adapter over `ScopedKnowledge::container_wire`; it preserves
path-first validation and one layer-selection pass without adding a semantic face.
`assemble_frame` uses the authenticated `FrameComposition` the handle opened,
including its trusted clock. The direct-store `knowledge_get`,
`knowledge_put`, `knowledge_put_carrier` and `knowledge_list` methods remain
unchanged and outside the P1–P20 parity surface.

### Form surfaces

The three current delivery forms over one kernel are:

- **Facade:** the in-process Rust `Mind` handle, which exposes the eight scoped
  methods above alongside the direct-store and keyed write methods.
- **SPOKE:** the composed responder (`mindcore-runtime` serving surface, served by
  `mindcore-daemon` or an embedding host), which exposes the standard Knowledge
  view, hydration and scoped tools to remote peers.
- **nshm:** `crates/mindcore-nshm`, the single typed `"mindcore"` Native Shell module
  and the only in-process TypeScript-host form. `MindcoreClient.open` opens an
  authority-owned client for a host-supplied tenant and principal; `openMind` and
  `openMind` and `openMindAs` open `MindHandle`s. Its exported scoped-adjacent reads are
  `knowledgeGet`, `knowledgeListPage`, `listCandidates`, `assembleMindFrame`, and `cognitionRead`
  (plus Memory `recall`, `recordsList`, and `recallContext`), and its writes are the keyed write
  methods including `supersedeKnowledge` and `revokeKnowledge`. Raw-JSON `assemble_frame` and the
  `knowledge_view*` methods stay on the facade and SPOKE forms. Refusals cross the nshm boundary as
  structured errors carrying `code`, `message` and optional `details`, read back by
  `MindcoreClient.parseRefusal` (`native-shell-module.md`).

### Parity oracle and fixtures

`crates/mindcore-runtime/tests/scoped_parity.rs` verifies the P1–P20 canonical
reference (`rust-results.json`) over `vectors.json` for the facade and the composed
SPOKE responder (with `frame_tool::assemble` under `reflections = true` compared
alongside them). Full canonical success values, or refusal `code` and canonical
`details`, are compared; local fixture expectations are additional checks, not
the oracle. These `assemble_frame` / `knowledge_view*` vectors are covered by the
facade and SPOKE forms only; nshm exports none of those methods and there is no
compatibility shim.

nshm write/read parity lives in `crates/mindcore-nshm/tests/parity.rs`. It drives
the nshm surface against a facade reference on the same authority state and asserts
matching canonical answers for:

- success values (Knowledge entries, Memory candidate/record outcomes and receipt provenance
  matched against the facade reference);
- idempotent replay (`replayed: true`, one persisted record, original receipt);
- refusal `code` and `details` (`IDEMPOTENCY_CONFLICT`, `NOT_AUTHORIZED`,
  `INVALID_INPUT`).

Fixture state is seeded through test-only Rust entrypoints using production paths,
preserving direct-document, admission, activation, gate-write and reflection
order. Each vector starts from a fresh fixture; transitive prerequisites run
first, and a prelude runs once before the forms.

The P1–P20 vectors cover:

- P1–P5: fresh frame, complete replay, replay conflict and `host_ext`
  admission/refusal.
- P6–P11: standard view, hydration, never-issued handle, `l2` refusal and
  container views.
- P12–P17: qualified history, missing revision, delete/replay, unknown receipt,
  foreign Mind and two collections.
- P18–P20: two Minds with the same local id/revision, identity refusals and
  old-cohort bare reads.

Every refusal carries no value. Generated Rust types decode and re-encode the
committed V1–V4 and V21 wire vectors at runtime; Native Shell generates the nshm
TypeScript declarations from its Rust exports, and Mindcore adds no second
TypeScript runtime parser.

### Frame reflection settings

Current frame bytes are independent of the reflections setting. The Rust parity
harness seeds equivalent reflection-bearing state, compares canonical frame
answers under both settings, and proves the setting active on the same pool: the
enabled adapter lists the generated reflection and the disabled adapter refuses
the same operation.

## Invariants

- One `ScopedKnowledge` implementation and one admission path serve all forms.
- The opened Mind is the only facade identity; a request cannot select another
  Mind through an argument.
- Standard ids stay opaque strings across every boundary.
- Every nshm refusal preserves the facade's `code` and `details`.
- The parity oracle for a compared surface is complete; partial field checks
  cannot replace it.
- Fixture state is production-seeded and isolated per vector.
- Old direct-store `Mind` methods keep their existing behavior.

## Where it lives

- `crates/mindcore-runtime/src/scoped_read.rs`,
  `crates/mindcore-runtime/src/mind.rs`, `crates/mindcore-runtime/src/frame_tool.rs`
  — shared scoped implementation, facade and frame entry.
- `crates/mindcore-nshm/src/types.rs`, `crates/mindcore-nshm/src/reads.rs`,
  `crates/mindcore-nshm/src/write.rs`, `crates/mindcore-nshm/src/error.rs` — nshm
  client/handles, typed reads, keyed writes and refusal mapping.
- `crates/mindcore-nshm/tests/parity.rs` — nshm vs facade success, replay and
  refusal `code`+`details` parity test.
- `crates/mindcore-runtime/tests/scoped_parity.rs` — Rust facade and SPOKE parity,
  production seeder, reference generation and verification.
- `crates/mindcore-runtime/tests/fixtures/m25/parity/` — shared vectors and
  canonical reference.
- `.agents/specs/architecture/native-shell-module.md` — nshm surface contract.
- `.agents/specs/architecture/spoke-standardisation-cohort.md` — standard cohort,
  identity and retained-extension contract.

## Change obligations

- A changed facade scoped signature updates the SPOKE mapping, the facade mapping
  and the parity vectors in the same change.
- A changed nshm write/read signature or refusal mapping updates the nshm parity
  test and `native-shell-module.md` in the same change.
- A changed wire type updates the generated Rust round trips and any affected
  parity vectors together.
- A changed refusal shape updates the reference comparator and the nshm refusal
  assertions together.
- A changed fixture construction updates the production seeder and every compared
  form's seed verification; direct host-language seeding is not a substitute.
- A changed frame-setting behavior updates the equivalent-state experiment and
  this page together.
