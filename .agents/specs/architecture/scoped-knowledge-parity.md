# Architecture: Scoped Knowledge and three-form parity

## Scope

This page covers the shared in-process scoped Knowledge entry, its `Mind` facade,
the native binding and Node typings, and the parity harness that compares the
in-process, SPOKE and binding forms.

It leaves out new retrieval semantics, a Mindcore SDK generator, baseline serving,
release policy and cross-runtime federation of v1 ids.

## Current state

### Shared in-process entry

`ScopedKnowledge` wraps `MindKnowledgePort` and owns the standard view/list/span
reads plus the retained container, history, delete and write-receipt operations.
The SPOKE tool handlers and `Mind` facade delegate to this implementation; the
binding does not construct a second admission path.

`Mind` exposes eight facade methods:

- `knowledge_view`, `knowledge_view_list`, `knowledge_hydrate`
- `knowledge_container_view`, `knowledge_history_get`,
  `knowledge_delete_document`, `knowledge_write_receipt`
- `assemble_frame`

Each method resolves the opened Mind's own scope. `knowledge_container_view_wire`
is a wire-facing adapter over `ScopedKnowledge::container_wire`; it preserves
path-first validation and one layer-selection pass without adding a semantic face.
`assemble_frame` uses the authenticated `FrameComposition` the handle opened,
including its trusted clock. The existing direct-store `knowledge_get`,
`knowledge_put`, `knowledge_put_carrier` and `knowledge_list` methods remain
unchanged and outside the parity surface.

### Native binding and Node typings

The binding exports the eight corresponding napi functions. Each decodes its
request, calls the `Mind` facade and settles through the existing result object:
`{ ok: true, value }` or `{ ok: false, code, message, details? }`. A refusal carries
no `value` member before JavaScript projection.

`MindcoreClient.openAuthenticated` is the host-trusted composition path. It opens
the selected tenant's authority and repositories, performs the served activation
duty, creates a trusted principal from the host-supplied caller and tenant, and
opens each Mind through `Mind::open_authenticated` with its own
`ScopedKnowledge`. The unauthenticated `open` path keeps its existing behavior.

`bindings/node/index.d.ts` declares the eight methods and mirrored wire types.
Every standard `entry_id` is one opaque `string`; neither the binding nor the
typings parse it. `@42ch/spoke-schemas` (version owned by `bindings/node/package.json`) and
TypeScript are devDependencies of `bindings/node` only and are used only for conformance.

### Parity oracle and fixtures

The Rust harness emits and verifies the complete canonical reference for every
P1–P20 step. The Node harness compares each binding answer with that reference:
full canonical success values, or refusal `code` and canonical `details`. Local
fixture expectations are additional checks, not the oracle.

A test-only Rust entrypoint seeds the binding form through production paths,
preserving direct-document, admission, activation, gate-write and reflection
order. Each vector starts from a fresh fixture; transitive prerequisites run
first, and a prelude runs once before the forms. Destructive P14 uses an
independent fixture per form. Node normalizes only the exact per-fixture commit,
reflection record id and grant snapshot strings; unknown identities fail.

The vectors cover:

- P1–P5: fresh frame, complete replay, replay conflict and `host_ext`
  admission/refusal.
- P6–P11: standard view, hydration, never-issued handle, `l2` refusal and
  container views.
- P12–P17: qualified history, missing revision, delete/replay, unknown receipt,
  foreign Mind and two collections.
- P18–P20: two Minds with the same local id/revision, identity refusals and
  old-cohort bare reads.

Every refusal has no value on every form. P18–P20 are ordinary three-form
vectors; no parity exception remains.

### Generated-type conformance

Generated Rust types decode and re-encode the committed V1–V4 and V21 wire
vectors at runtime. TypeScript evidence is type-level mutual assignability with
the types-only `@42ch/spoke-schemas` package whose version is owned by
`bindings/node/package.json`. Mindcore adds no generator and no second TypeScript runtime parser.

### Frame reflection settings

Current frame bytes are independent of the reflections setting. The parity
harness seeds equivalent reflection-bearing state, compares canonical frame
answers under both settings, and proves the setting active on the same pool: the
enabled adapter lists the generated reflection and the disabled adapter refuses
the same operation.

## Invariants

- One `ScopedKnowledge` implementation and one admission path serve all forms.
- The opened Mind is the only facade identity; a request cannot select another
  Mind through an argument.
- Standard ids stay opaque across the binding and Node boundary.
- Every binding refusal preserves the facade's `code` and `details` and carries
  no value.
- The parity oracle is complete; partial field checks cannot replace it.
- Fixture state is production-seeded and isolated per vector.
- TypeScript conformance is type-level; Rust owns runtime wire round trips.
- Old direct-store `Mind` methods keep their existing behavior.

## Where it lives

- `crates/mindcore-runtime/src/scoped_read.rs`,
  `crates/mindcore-runtime/src/mind.rs`, `crates/mindcore-runtime/src/frame_tool.rs`
  — shared scoped implementation, facade and frame entry.
- `crates/mindcore-binding/src/lib.rs` — napi exports and authenticated client
  composition.
- `bindings/node/index.js`, `bindings/node/index.d.ts`,
  `bindings/node/conformance.ts` — JavaScript wrappers, declarations and type
  conformance.
- `crates/mindcore-runtime/tests/scoped_parity.rs` — Rust forms, production
  seeder, reference generation and verification.
- `crates/mindcore-runtime/tests/fixtures/m25/parity/` — shared vectors and
  canonical reference.
- `bindings/node/parity.mjs`, `bindings/node/test.mjs` — binding-form fixture
  lifecycle and full-reference comparison.
- `.agents/specs/architecture/spoke-standardisation-cohort.md` — standard cohort,
  identity and retained-extension contract.

## Change obligations

- A changed facade or napi signature updates the binding, declarations, facade
  mapping and parity vectors in the same change.
- A changed wire type updates the generated Rust round trips, TypeScript mutual
  assignability and the mirrored declaration together.
- A changed refusal shape updates the raw-envelope no-value assertion and the
  reference comparator.
- A changed fixture construction updates the production seeder and every form's
  seed verification; direct host-language seeding is not a substitute.
- A changed frame-setting behavior updates the equivalent-state experiment and
  this page together.
