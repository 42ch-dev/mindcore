# ADR: Every Knowledge, Memory and Cognition write carries a source anchor, and the frame refuses unanchored items
Status: implemented — sole standing record after proposed twin removal under 2026-12-26 scope pruning
Date: 2026-12-02
Related: `2026-12-02-zero-mod-core-kernel-boundary.md`, `2026-12-02-mind-frame-deterministic-assembly.md`, `2026-12-02-stage-1-paired-benchmark-and-stop-or-go-gate.md` (rejected), `2026-11-27-dual-store-knowledge-boundary.md`, `2026-11-21-knowledge-lifecycle.md`, `2026-11-27-stable-section-identity-and-drift.md`, `2026-11-27-spoke-knowledge-protocol-gaps.md`

## Problem

A frame item a model relies on must be checkable against the bytes it came from. The delivered storage layers separate the three record families physically and on a composed read (`2026-11-27-dual-store-knowledge-boundary.md`), tie drift findings to a document section and version, and give adoption one anchor builder and one reader. Originally, a document was served as a card with `source_anchor: None` (`served_document`, `crates/mindcore-runtime/src/spoke/served_knowledge.rs`), a Fact's `source_anchor` was optional, a memory record's `provenance_json` was free-form text (`crates/mindcore-sqlite/migrations/0001_init.sql`), a Cognition record cited memory records by id and revision (`Judgment.evidence[]`, `crates/mindcore-spi/src/lib.rs`), and `SectionHandle` named a section without its byte range.

Without a decision an anchor-less record packs silently, the first invariant cannot be tested at the frame level, and each record family grows its own notion of provenance. If automatic extraction is ever enabled, a second failure follows: knowledge discarded at extraction time disappears with no record that it was ever there.

## Decision

Fact writes require source_anchor.extensions.mindcore and Memory capture requires source_id and quote_span. Existing anchor-less records are reported through unanchored rather than packed. Hydrated quote spans verify their digest, tampering fails, and migrations do not rewrite existing payloads or provenance.

Packed items carry provenance fields under `I-000254` (`FrameItem::Knowledge` and `RetrievalCandidate`, with `mindcore-reference` reporting truthful `anchor_status`). Only the frozen Track U fixture result remains unshipped and is not marked complete here.

### Implementation evidence

- `crates/mindcore-sqlite/src/knowledge.rs::source_anchor_required`
- `crates/mindcore-runtime/src/spoke/content.rs::capture_anchor`
- `crates/mindcore-spi/src/frame.rs` (`FrameItem::Knowledge`) and `crates/mindcore-spi/src/retrieval.rs` (`RetrievalCandidate`)
- `crates/mindcore-reference/src/lib.rs` (`anchor_status`)
- `crates/mindcore-runtime/tests/frame_anchor_verifiers.rs`

## Alternatives considered

- **Mandate the anchor on the frame item only, with no write-boundary change.** No wire change. Rejected: a frame-level check can refuse what arrives, it cannot stop anchor-less data entering the ledgers; the product decision is that the write boundary refuses.
- **Migrate legacy rows to carry anchors.** A complete corpus. Rejected: no migration is assumed, and an anchor reconstructed after the fact is a guess wearing a digest.
- **Pack an unanchored item with a flag.** Keeps more context. Rejected: a flag is invisible to the model reading the frame; the item would still be relied on without a source.
- **Extend `SectionHandle` with the byte range now.** One handle for everything. Rejected: the seam trait is delivered and the narrow reader needs no handle; S6 decides with its layers.
- **Exempt Cognition.** It cites by id already. Rejected: the decision covers all three families, and a judgment whose evidence has no source is exactly the case the invariant targets.
- **A new `anchors` table beside every record.** Uniform storage. Rejected: each family already has a carrier, and the `sections` row already is the span; a parallel table is a second home for the same fact.
- **Close the whole `provenance_json` schema.** Strict validation. Rejected: wider than the requirement; two keys are required and the rest stays the host's.

## Consequences

- **Existing anchor-less memory records become unpackable.** Mitigation: the Stage 1 assets are written through the boundaries above, existing fixtures assert `unanchored[]`, and the gap is named rather than hidden.
- **Anchors in extension maps are not validated in depth by the wire.** Mitigation: the frame verifies the digest before packing; an unverifiable anchor is treated as absent.
- **A Fact's anchor names a document section that later changes.** Mitigation: the anchor pins a version and a digest, which per-document versioning keeps readable (`2026-11-27-per-document-versioning.md`).
- **The Memory and Fact carriers are a wire change for writers.** An old client that sends no anchor is refused by name; stated, with no compatibility layer, because the requirement is the refusal.
- **Cognition enforcement rides proposal validation, not storage.** A record written by another path could bypass it; Phase 1A has one write path for Cognition, and a second one would owe the same check.

The former proposed twin was deleted under `.agents/adr/implemented/process/2026-12-26-v03-scope-pruning-and-adr-cleanup.md`; unshipped criteria remain incomplete and are not marked done here.
