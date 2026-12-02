# ADR: Every Knowledge, Memory and Cognition write carries a source anchor, and the frame refuses unanchored items

Status: proposed — the anchor carriers are named but no write boundary enforces them yet, the frame that refuses unanchored items does not exist before the Phase 1A kernel, and no legacy row is migrated
Date: 2026-12-02
Scope: The anchor shape and the carrier for each record family, the write boundaries that refuse an anchor-less write, what the frame does with an item that carries no verifiable anchor, and the discarded-knowledge recall obligation if automatic extraction is ever enabled
Related: `2026-12-02-zero-mod-core-kernel-boundary.md`, `2026-12-02-mind-frame-deterministic-assembly.md`, `2026-12-02-stage-1-paired-benchmark-and-stop-or-go-gate.md`, `2026-11-27-dual-store-knowledge-boundary.md`, `2026-11-21-knowledge-lifecycle.md`, `2026-11-27-stable-section-identity-and-drift.md`, `2026-11-27-spoke-knowledge-protocol-gaps.md`

## Problem

A frame item a model relies on must be checkable against the bytes it came from. The delivered substrate separates the three record families physically and on a composed read (`2026-11-27-dual-store-knowledge-boundary.md`), ties drift findings to a document section and version, and gives adoption one anchor builder and one reader. It does not make an anchor a requirement. A document is served as a card with `source_anchor: None` (`served_document`, `crates/mindcore-spoke/src/served_knowledge.rs`). A Fact's `source_anchor` is optional. A memory record's `provenance_json` is free-form text (`crates/mindcore-sqlite/migrations/0001_init.sql`). A Cognition record cites memory records by id and revision (`Judgment.evidence[]`, `crates/mindcore-spi/src/lib.rs`) — a pointer, not a quote. And `SectionHandle` names a section without its byte range, although the range and digest exist in `Section.span` and in the delivered `sections` rows.

Without a decision an anchor-less record packs silently, the first invariant cannot be tested at the frame level, and each record family grows its own notion of provenance. If automatic extraction is ever enabled, a second failure follows: knowledge discarded at extraction time disappears with no record that it was ever there.

## Proposal

**One anchor shape for all three families.** An anchor is a `source_id` and a `quote_span`.

- `source_id` names the artefact the bytes come from: a Knowledge document by `document_ref {collection, entry_id}`, or a Memory record by its record id.
- `quote_span` names the exact bytes inside it: the `version` (or record revision), the `section_id` when the source is a document, the half-open `byte_start` / `byte_end` range and the `span_digest`. For a document source every field is present and equals the delivered `sections` row; a source that has no sections leaves `section_id` empty and the range covers the whole artefact at that revision.

**The carrier is the one each family already has.**

| Family | Write boundary | Carrier | Refused without |
|---|---|---|---|
| Knowledge — document section | the controlled write gate (`2026-11-27-machine-owned-knowledge-writes.md`) | the section itself: `document_ref`, `version`, `section_id`, `byte_start`, `byte_end`, `span_digest` from the `sections` row | nothing new; the gate already proves the section exists at that version |
| Knowledge — Fact | `MindKnowledgePort::put` | `source_anchor.extensions.mindcore` = `{document_ref, version, section_id, byte_start, byte_end, span_digest}`; the SPOKE `SourceAnchor` is closed, so the extension bag is the receiver (`2026-11-27-spoke-knowledge-protocol-gaps.md` names it) | an anchor-less put |
| Memory — record | `capture` | `provenance_json` must carry the two keys `source_id` and `quote_span`; other keys stay free | a capture whose `provenance_json` lacks either key |
| Cognition — record | `deliberate`'s proposal validation | every `Judgment.evidence[]` entry `(record_id, revision)` must resolve to a memory record that carries an anchor; the record's anchors are its evidence's anchors | a record that cites an anchor-less or missing memory record |

**No legacy migration.** Existing rows stay exactly as they are and are unanchored. Nothing back-fills `source_id` or `quote_span`, because a fabricated anchor is worse than a named gap.

**The frame refuses an unanchored item.** An item whose anchor is missing, or whose hydrated bytes do not hash to its `span_digest`, is not packed. It is listed by id and domain in `completeness_flags.unanchored[]` (`2026-12-02-mind-frame-deterministic-assembly.md`). Every packed item carries its `source_id`, its `quote_span`, its domain label and its own version, so a reader can go from any frame line to the bytes.

**`SectionHandle` is unchanged in Phase 1A.** The narrow reader returns rule and section items that already carry the span. Whether a handle itself gains the byte range is S6's decision (`2026-11-27-layered-knowledge-retrieval.md`).

**Discarded-knowledge recall is registered, not built.** If `mod-mrs-longctx` or any automatic extraction is ever enabled, the practical recall rate of discarded knowledge is registered as a metric separate from anchor fidelity. That is a Phase 2 `DistillationMod` obligation; nothing in Phase 1A extracts or discards.

## Alternatives considered

- **Mandate the anchor on the frame item only, with no write-boundary change.** No wire change. Rejected: a frame-level check can refuse what arrives, it cannot stop anchor-less data entering the ledgers; the product decision is that the write boundary refuses.
- **Migrate legacy rows to carry anchors.** A complete corpus. Rejected: no migration is assumed, and an anchor reconstructed after the fact is a guess wearing a digest.
- **Pack an unanchored item with a flag.** Keeps more context. Rejected: a flag is invisible to the model reading the frame; the item would still be relied on without a source.
- **Extend `SectionHandle` with the byte range now.** One handle for everything. Rejected: the seam trait is delivered and the narrow reader needs no handle; S6 decides with its layers.
- **Exempt Cognition.** It cites by id already. Rejected: the decision covers all three families, and a judgment whose evidence has no source is exactly the case the invariant targets.
- **A new `anchors` table beside every record.** Uniform storage. Rejected: each family already has a carrier, and the `sections` row already is the span; a parallel table is a second home for the same fact.
- **Close the whole `provenance_json` schema.** Strict validation. Rejected: wider than the requirement; two keys are required and the rest stays the host's.

## Acceptance criteria

- A Fact put without `source_anchor.extensions.mindcore` is refused with a named reason; a memory capture whose `provenance_json` lacks `source_id` or `quote_span` is refused with a named reason; a Cognition record citing an anchor-less memory record is refused by proposal validation.
- An existing anchor-less record produces a frame whose `completeness_flags.unanchored[]` names it; the frame is not an error and the item is not packed.
- An anchor round trip: the bytes hydrated through a packed item's `quote_span` hash to its `span_digest`; a tampered range fails hydration.
- Every packed frame item carries `source_id`, `quote_span`, a domain label and its own version.
- Track U's provenance check passes 100% on the Stage 1 fixture set, and the existing anchor-less fixtures still assemble a frame with `unanchored[]` populated.
- No migration touches an existing row's payload or provenance.

## Risks

- **Existing anchor-less memory records become unpackable.** Mitigation: the Stage 1 assets are written through the boundaries above, existing fixtures assert `unanchored[]`, and the gap is named rather than hidden.
- **Anchors in extension maps are not validated in depth by the wire.** Mitigation: the frame verifies the digest before packing; an unverifiable anchor is treated as absent.
- **A Fact's anchor names a document section that later changes.** Mitigation: the anchor pins a version and a digest, which per-document versioning keeps readable (`2026-11-27-per-document-versioning.md`).
- **The Memory and Fact carriers are a wire change for writers.** An old client that sends no anchor is refused by name; stated, with no compatibility layer, because the requirement is the refusal.
- **Cognition enforcement rides proposal validation, not storage.** A record written by another path could bypass it; Phase 1A has one write path for Cognition, and a second one would owe the same check.
