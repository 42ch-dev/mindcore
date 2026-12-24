# ADR: The SPOKE gaps are filled additively first, then standardised as upstream capability
Status: proposed — the delivered subset is recorded in the same-name implemented record; unfinished acceptance remains here
Date: 2026-11-27
Related: `2026-11-27-layered-knowledge-retrieval.md`, `2026-11-27-canonical-knowledge-format.md`, `2026-11-27-per-document-versioning.md`, `2026-11-27-machine-owned-knowledge-writes.md`, `2026-12-02-gated-knowledge-lifecycle-after-s5.md`, `2026-12-02-provenance-anchors-across-kmc.md`, `2026-12-02-mind-frame-deterministic-assembly.md`

## Problem

A peer can neither ask for a cheaper view nor receive one. `AssembleRequest` carries only `scope`, `max_entries` and `extensions`, and its own description calls `max_entries` an entry limit hint "not enforced by protocol" (`spoke-schemas` at the version declared in `Cargo.toml` and locked in `Cargo.lock`; the crate ships the generated type `src/generated/ops/assemble_request.rs`, whose `//! Source:` header names `ops/assemble-request.schema.json`). A knowledge entry's `body` is closed to summary, tags, attributes and computable maps (`spoke-schemas` (version in `Cargo.lock`), `src/generated/data/knowledge_entry.rs`, source `data/knowledge-entry.schema.json`), so there is no skeleton and no span. `SourceAnchor` is closed with `additionalProperties: false` — `deny_unknown_fields` on the generated type (`spoke-schemas` (version in `Cargo.lock`), `src/generated/data/source_anchor.rs`, source `data/source-anchor.schema.json`) — so a document version, a section id or a digest cannot be named on an anchor. The history face serves `get` and `prune` only — the two generated requests `src/generated/ops/history_revisions_get_request.rs` and `history_revisions_prune_request.rs` (`spoke-schemas` (version in `Cargo.lock`)), answered through the two-method `HistoryPort` (`spoke-operations` at the version declared in `Cargo.toml` and locked in `Cargo.lock`, `src/adapter/ports.rs`; its result type and canonical comparison in `src/history.rs`) — with an open `entity_kind` (core vocabulary `knowledge_entry` and `relation`), so there is no log, no diff and no attribution. No `view_level`, `span_handles`, `hydrate`, `read_container_view`, `knowledge_history_get` or receipt lookup exists in the pinned schemas or crates. Every SPOKE citation in this record refers to the package version the workspace locks in `Cargo.lock`; the published crates carry the generated types and not the schema JSON, so the generated file and its `//! Source:` header are the pinned locator.

The first draft listed those gaps but did not close the receiver: it did not say which request returns L0 and L1, how a pinned handle differs from a stale current view, or how the local assembly and the native binding receive the new shapes. A gap list without a receiver is not fillable, and a peer cannot tell a host's omission from a refusal.

Some of the original gaps are no longer gaps. The write entry carries `entry.extensions.mindcore.{document_ref, request_id, dependencies, document}` and answers `write_receipt` (`crates/mindcore-spoke/src/entry/split.rs:61-77`, `2026-11-27-machine-owned-knowledge-writes.md`); a put whose `document` is absent appends a tombstone (`split.rs:64`, `entry/gate.rs:129`). Tenant is derived by admission and selects the tenant's repository and authority database before any lookup (`specs/architecture/knowledge-tenant-authority.md`, `2026-11-27-dual-store-knowledge-boundary.md`). S5 delivered the projection rows and the container derivation with its cache identity (`2026-11-27-derived-knowledge-indexes.md`). What S5 did **not** deliver is the read side: get and list resolve only the primary collection, there is no admitted read set of shared collections and no collection-qualified read resolution — those remain S6 and extension-phase work and stay proposals below. A proposed record must not carry implemented facts as proposals, so this record points at what shipped and keeps the rest as open rows.

One gap is new. The deterministic frame assembly (`2026-12-02-mind-frame-deterministic-assembly.md`) is an in-process kernel path before the gate; Stage 1 runs in-process on purpose, because a peer round trip would add channel variance and invite `host_ext` leakage. A peer still needs the frame after the gate, and no operation carries it.

These are absences in the library and protocol surface, not a demand signal. A consumer cannot ask for a carrier that does not exist, so deferring the work until two consumers appear leaves the target read model unexpressible on the wire and invites each product to invent its own field.

## Proposal

The standing decision and implementation evidence for the delivered subset are in
`../../implemented/architecture/2026-11-27-spoke-knowledge-protocol-gaps.md`. That record is authoritative for what runs now. This record retains only the unfinished proposal and acceptance below.

## Alternatives considered

- **Wait for two real consumers before defining anything.** Rejected by the owner, and unsound on its own terms: a capability that cannot be requested cannot accrue consumers, so the gate would never open. The gaps are derived from the target read model and the pinned surface.
- **Extend `Assemble` now and let it be the only receiver.** Fewer carriers. Rejected: a knowledge-only host serves no assemble, the packet is a closed object, and an assembly-only path would leave direct list and get unable to return a view.
- **Define the shapes and leave the receiver implicit.** The previous draft's gap list. Rejected: a peer cannot distinguish an unimplemented view from a refusal, and no conformance test can be written against "some request".
- **A Mindcore-private wire contract.** Rejected: it would create a second Mind-routing and selection vocabulary beside `scope_id`/`space_id`, duplicate every validator, and split discovery into two stories.
- **Add the standard members now and break the wire.** Rejected: both objects are closed and generated types exist in several languages, so a new required member is a cohort-wide break with no negotiation path.
- **Keep everything in extensions permanently.** Rejected: extension payloads are shape-checked only, so no peer can validate semantics; there is no conformance suite, no parity, and no deprecation path.
- **Treat a replayed put as the receipt.** Rejected: the responder pre-reads every put and refuses a repeated create or update before the store runs, so a replay cannot distinguish "my write landed" from "someone else's did".
- **Give the delete tool its own write path.** Rejected: the gate is the only head-moving path; a second writer would need its own fences, receipts and lineage and would drift from the put.
- **Reuse domain timeline events or forks for document history.** Rejected: document history is text authored against a document version, while a timeline event or fork is domain narrative; mixing them would make one concept answer two questions.
- **Serve layered views only through product tools.** Rejected: a peer would need Mindcore-specific knowledge to read a document, which is the private-contract failure with extra steps.
- **Ship the frame tool before the Stage 1 gate.** Rejected: Stage 1 runs in-process on purpose; a peer path adds channel variance and an opening for `host_ext` leakage into the benchmark.
- **Keep the delivered rows as proposals.** Rejected: a proposed record that proposes what already ships misleads a reader about what is open and hides the delivered record that owns the fact.

## Acceptance criteria

- Raw metadata will be reachable only through the admin/debug read, which a normal read scope cannot call; a scoped test proves the normal read scope receives no raw metadata.
- The later standardisation will exist as a written proposal with schema text, the assemble packet carrier, the scoped FFI path, conformance cases and SDK parity tests, tracked as planned work.
- The remaining raw-metadata and later-standardisation criteria above each name their receiver or planned artifact and closing test; no remaining row is gated on a consumer count, and no delivered row is listed as open work.
- No carrier in this record will be built before the Stage 1 gate; the gated lifecycle's S9 row is its only start condition.

## Risks

- **Extension payloads are unvalidated in depth.** Peers check the namespace key and that the value is an object; inner members are unchecked. Mitigation: a version key inside the namespace, a conformance suite, and promotion to a schema once the shape settles.
- **A peer may ignore a hint.** Mitigation: a required feature is declared, and a host that cannot honour it refuses with a named reason instead of returning something cheaper than asked.
- **The direct round trip needs two requests.** L0 to L2 is a list followed by a get. Mitigation: it is the extension-phase path by design; the assemble carrier is the later one-request path for hosts that compose it.
- **The native binding lags.** Mitigation: the extension phase does not touch the ABI and serves the same shapes through tools; the scoped face is a named stage with its own acceptance, not an assumption.
- **The later cohort may slip.** Mitigation: the extension phase already delivers the read model and the receipt lookup; standardisation is planned work with its own acceptance.
- **A host may define revision semantics differently.** Mitigation: the semantics are stated normatively, pinned by conformance, and a peer that needs them requires the later capability flag.
- **Namespace ownership disputes.** Mitigation: the manifest already has a `namespaces` member; Mindcore declares its namespace there and no other product may serve it.
- **Two delete entry points confuse peers.** Mitigation: both call the one gate, the acceptance pair asserts one tombstone and one history, and the tool is the only path documented to peers.
- **The scope-bag prerequisite is discovered late.** Mitigation: it is named here and settled with the first read-carrier implementation, before any read carrier ships.
- **A frame tool becomes a second operation surface with its own logic.** Mitigation: the tool carries the in-process inputs unchanged and adds no decision step; the audit rule is tested on the tool result as on the in-process frame.
