# Architecture: SPOKE knowledge standardisation cohort

## Scope

This page covers the served SPOKE knowledge view and hydration surface (version declared in `Cargo.toml`), the
v1 entry identity, request-scoped compact issuance, retained M24 extension
carriers, old-client compatibility and the conformance corpus.

It leaves out baseline serving, Phase 1B egress or quarantine implementation,
release policy and cross-runtime federation of v1 ids. Those are separate
contracts; this cohort composes no `spoke-baseline` face.

## Current state

### Adopted standard surface

| Carrier | Current contract |
|---|---|
| Capability | `spoke-knowledge-view` is advertised only when the standard face is composed |
| View | `knowledge_view { layers }` on `port.knowledge.get` and `port.scope.list_knowledge_entries` |
| Hydration | `knowledge.hydrate { handles }` over `KnowledgeHydrationPort` |
| Ports | `KnowledgeViewPort::get_knowledge_view_section_catalog` and `KnowledgeHydrationPort::read_knowledge_hydration_span` |
| Collection | The standard path serves the Mind's primary collection; shared-collection reads remain on `document_ref` extensions |
| Layers | `l0` and `l1` are view layers; `l2` is refused with `{ reason: "unsupported_view_layer", layer: "l2" }` |

Mindcore supplies identity, catalogs, pinned span text and admission. The pinned
SPOKE library owns layer validation, handle projection, digest construction and
the hydration walk.

### Standard entry identity and admission

Every standard request, response and handle carries
`v1:<enc(scope_id)>:<enc(entry_id)>`. `enc` is the store's injective
percent-encoding byte map. The wire bounds are 1–255 bytes for `scope_id`, 1–64
bytes for the local `entry_id`, and 6–961 bytes for the encoded id. Decode is
strict and canonical; SDKs and FFI treat the id as opaque.

The responder's Mind admission runs before v1 decoding. After admission, a bare
or malformed id is refused as `ENTRY_ID_BARE` or `ENTRY_ID_MALFORMED`; a get whose
id names another Mind is refused as `ENTRY_ID_SCOPE_MISMATCH`. An unadmitted Mind
keeps the generic `NOT_AUTHORIZED` priority. The id is authority-local, not an
authorization credential, and independent runtimes must namespace their Mind ids
before exchanging it.

### Request-scoped preparation and compact issuance

`ScopedKnowledge` separates request preparation from long-lived issuance. A view
builds and projects its complete answer before publishing handles. L0 builds no
L1 catalog. A failed projection or budget check publishes nothing from that
request. The triggering catalog is consumed after projection; deferred documents
remain active until consumed.

Long-lived state keeps identity, revision, issuing scope, exact handles and pinned
re-read coordinates, never section text. Per-session issuance is bounded at 1024
keys, 16,384 handles and 4 MiB. Over budget refuses the whole new L1 request with
`SESSION_ISSUANCE_BUDGET`, publishes nothing from it and never evicts old pins.
The daemon's per-session invoke gate holds admission, store call, projection and
signed response/refusal in one serialized lifecycle; different sessions remain
parallel.

### Carrier routing and old-client compatibility

One carrier classifier orders qualified, continuation, retired-primary and plain
requests. A peer that does not negotiate `spoke-knowledge-view` receives the
frozen `1a036ae` bytes for the old-client list, document-free collection list and
one-handle get. Its ids stay bare, and a bare get of a `v1:` string remains an
ordinary unknown local id.

A negotiating peer that sends the retired primary `view_levels` or
`span_handles` spellings receives `VIEW_CARRIER_RETIRED`; mixing a standard view
with a `document_ref` selector receives `MEMBER_UNSUPPORTED`. Retirement therefore
never changes a non-negotiating peer's answer.

### Retained extensions

Ten SPG rows remain on their M24 extension until an upstream minor standardizes
them. Each row has one upstream proposal item and the conformance vector set its
row lists below; the extension is an interim carrier with a re-point rule, not a
second permanent standard.

| Proposal | Retained row | Conformance |
|---|---|---|
| U1 | SPG 53 | V8/V9 |
| U2 | SPG 54 and 57 | V10 |
| U3 | SPG 55 | V11/V12 |
| U4 | SPG 58 | V34 |
| U5 | SPG 59 | V13 |
| U6 | SPG 60 | V14 |
| U7 | SPG 61 | V15 |
| U8 | SPG 62 | V16 |
| U9 | SPG 63 | V17 |

### Conformance corpus

V1–V7 and V18–V33 cover the adopted standard, identity, admission and old-client
boundary. V8–V17 and V34 freeze the retained-extension answers against
`1a036ae`. V21 proves the standard assemble packet with a test-only minimal
baseline port; it is not a served baseline face. V17 asserts the composed
capability set contains `spoke-knowledge-view` and never `spoke-baseline`.

Signed responder tests compare raw answer bytes. Generated Rust types decode and
re-encode the committed vectors. TypeScript consumers reach the store through the Native Shell
module's generated declarations (`native-shell-module.md`) or a SPOKE client, not through a
repository-owned TypeScript mirror of `spoke-schemas`.

### Phase 1B placeholders

| Operation | Reserved literal | State |
|---|---|---|
| Quarantined restore | `QUARANTINED_RESTORE` | Reserved, not implemented, not advertised |
| Egress refusal | None | Name deferred; no literal asserted |

## Invariants

- The standard path never falls back to an ambiguous bare read.
- A standard list includes every primary-collection entry, including non-document
  rows, and merges document cards in ascending v1-id ASCII order.
- Old-client bytes remain identical when the new capability is absent.
- Failed projection publishes no handles; successful L1 publication follows
  projection; old pins survive cleanup and budget refusal.
- Same-session standard and legacy invokes cannot sign one path's answer over the
  other path's store result.
- No `spoke-baseline` capability is composed, advertised or served.
- Retained extensions keep their frozen bytes until the upstream row and its
  conformance vector set move together.

## Where it lives

- `crates/mindcore-runtime/src/knowledge/standard_id.rs` — v1 encode/decode and
  wire bounds.
- `crates/mindcore-runtime/src/scoped_read.rs` — shared view, hydration, container,
  history, delete and receipt implementation.
- `crates/mindcore-runtime/src/spoke/served_knowledge.rs`,
  `crates/mindcore-runtime/src/spoke/carrier.rs` — standard face, carrier classification
  and retained extensions.
- `crates/mindcore-daemon/src/serve.rs` — per-session invoke gate and signed send.
- `crates/mindcore-runtime/tests/loopback.rs` — signed V1–V6/V18/V22–V24 and
  old-client conformance.
- `crates/mindcore-runtime/tests/fixtures/m25/` — old-client and retained-row goldens.
- `.agents/adr/implemented/architecture/2026-12-06-spoke-standardisation-cohort.md`
  — cohort decision and retained-extension rationale.

## Change obligations

- A changed SPOKE minor, port signature, capability or handle shape updates this
  page, the cohort ADR and the affected vectors in the same change.
- A changed identity bound, decode rule or admission order updates the codec,
  signed vectors and this page together.
- A changed issuance lifetime or budget updates the compact-index tests and the
  request-scoped contract here.
- A promoted upstream row moves its conformance vector set to the standard and
  retires the extension behind the same negotiated-capability gate; it does not
  add a second permanent vocabulary.
- A changed old-client answer requires a new compatibility decision; the frozen
  `1a036ae` promise is not rewritten silently.
