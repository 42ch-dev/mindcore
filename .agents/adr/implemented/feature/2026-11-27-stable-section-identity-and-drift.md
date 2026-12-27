# ADR: Stable section ids with declared lineage, and drift as a fingerprint

Status: implemented — `crates/mindcore-runtime/src/knowledge/digest.rs` gives each section a `span_digest` and a drift `fingerprint`, `validator.rs` classifies retained/replaced/removed/added ids and refuses the gate list against a declared manifest, and `crates/mindcore-runtime/src/knowledge/store/lineage.rs` retains the cross-document binding record at `refs/mindcore/lineage/<op_id>`
Date: 2026-11-27
Scope: How a section is identified across versions, which edits need declared lineage, how validated lineage is persisted, and how drift between a document version and an anchored Fact is detected
Related: `2026-11-27-canonical-knowledge-format.md`, `2026-11-27-per-document-versioning.md`, `2026-11-27-derived-knowledge-indexes.md`, `2026-11-27-layered-knowledge-retrieval.md`, `2026-11-27-machine-owned-knowledge-writes.md`

## Problem

Anchoring a Fact or a Belief to a whole document makes every local edit invalidate every anchor in the file. Anchoring to a byte range breaks as soon as an earlier section grows. Anchoring to a hash of the heading breaks on a heading rename even when the section is unchanged, and a hash of the raw span changes when a child section is edited or a line is re-indented, so a parent drifts because of its child.

The reverse error is worse. A hash can say "same" or "different"; it cannot say "renamed", "moved" or "split". If the system infers intent from similarity, a copied block and a renamed section look alike, and a Fact may be re-anchored to text it never described.

The first draft then conflated cases that need different answers. It treated a heading rename as a lineage event even though the section id did not change, and it promised zero drift for whitespace changes that the format gate would reject outright — a document with that whitespace can never become a version, so it cannot produce a finding. It also left open how a validated lineage survives a crash before projection.

Today there is no section model at all: only whole-entry revision preimages. Every question above is unanswered, and the layered read has nothing to hydrate by.

## Decision

A section's identity is its id, not its heading text, its level or its position. Edits are classified by whether the id is retained, replaced, removed or added, and intent is declared only where identity changes.

| Case | Condition | Lineage needed | Classification |
|---|---|---|---|
| Retained id, heading text, level or position changed | id in old and new, fingerprint equal | No | No event; the section is the same section |
| Retained id, body changed | id in old and new, fingerprint different | No | `section_modified` |
| Id replaced, body equal | old id absent, new id present, fingerprints equal | Yes: `rename {from, to}` | `section_deleted` on the old id with a published successor and `auto_repairable: true` |
| Id replaced, body changed | as above, fingerprints different | Yes: `rename {from, to}` | `section_deleted` with a published successor, `auto_repairable: false` |
| Section moved to another document | `from` id absent in the source, a distinct `to` id present in the target document, fingerprints equal | Yes: `move {from, to}` | `section_deleted` in the source document with the published target as successor, `auto_repairable: true` |
| Split | old id absent, two or more new ids present, each named as a target | Yes: `split {from, to[]}` | `section_split` with every published successor |
| Declared delete | old id absent, declared `delete {from}` | Yes: `delete` | `section_deleted` with `intentional: true` |
| Undeclared removal | old id absent, no lineage | No | `section_deleted` |
| Addition | new id present, not a lineage target, not previously used | No | `section_added`; index only, no finding |
| Duplicate id | same id twice in one candidate | — | Rejected at the gate |
| Reused id | id absent from the parent but present in the document's recorded lineage history | — | Rejected at the gate |

Successors are attached only to a target that is **published** — its commit is the target document's head or an ancestor of it — and publication order does not matter.

- **A same-document target is implicit.** A rename or split whose target section is in the same document as the source resolves against the containing commit itself. The manifest stores no commit id for it, so a commit never refers to itself.
- **A cross-document target is named by an operation id, never by a candidate commit id.** A move or split whose target is in another document puts one trailer on the source commit, `Lineage-Op: <op_id>`, minted before staging. The trailer contains no candidate commit id, so two documents that move sections into each other can be built in either publication order and neither commit depends on the other.
- **The bindings live in a retained lineage record.** The operation writes one lineage record at `refs/mindcore/lineage/<op_id>`: a commit whose tree holds the manifest, retained for the life of the store. Each binding names the binding id, source document, source version, source commit, target document, target section id, target base commit and target candidate commit. The record is written after staging and **before the batch decision ref is created**; a failure refuses the operation on the undecided path — no decision ref, no head move, staging discarded — rather than create an irreversible decision whose bindings cannot be reconstructed. After a successful decision, recovery reconstructs every binding from the durable batch and lineage records without the original request. Because the record is a commit on a real ref with a tree, garbage collection cannot prune it while the ref exists.
- **Resolution is deterministic and replayable.** The successor is the recorded candidate commit when that commit is published; otherwise it is the first commit on the target document's chain descending from the recorded base commit that contains the target section. A rebuild reads the source commit's `Lineage-Op`, the retained record and the target's chain; it needs no staging or batch ref and no publication-order memory.
- **Refresh happens on the target's projection or on a finding read of the source.** When a target document is projected, the projection consults its inbound-binding index and recomputes the affected source findings. A by-id read of a source finding first ensures each bound target document is projected to its head, then recomputes. The refresh updates the same finding key and does not recompile or rewrite the unchanged source document; `2026-11-27-derived-knowledge-indexes.md` owns the index and the read path.
- **No successor before then.** Until one of those commits is published, the deletion carries no successor and `auto_repairable: false`, and a `lineage_target_unpublished` finding names the declared target.
- **Human decisions survive the refresh.** The refresh uses the same finding key, so a decision already recorded stands. A split whose targets publish in part lists only the published successors and opens `lineage_target_unpublished` for each missing one.

Two rules make the table deterministic. A `move` requires an equal fingerprint in the published target; a move that also edits is two operations. An undeclared cross-document relocation appears as an undeclared removal in the source document and an addition in the target, with no successor link. And an id may be named by at most one lineage entry **per document** — the uniqueness pair is `(document, id)`, so the same id in two different documents is legal — each `from` must be old-only and each target new-only, with a split bounded to a small maximum.

- **Two proofs.** Each section carries a **span digest** over its exact bytes, used only to verify hydration, and a **drift fingerprint** over its normalised direct body, used to decide drift. The normaliser's equivalence set contains only compiler-recognised transforms, applied under unchanged projected fence membership: the length of interior blank-line runs outside fenced blocks (a run of one or more collapses to one) and leading/trailing boundary runs (dropped entirely), so inserting a blank line where there were zero interior blanks is still significant. Indentation is significant, because it can change block structure; everything inside a fence is verbatim content.
- **Trailing whitespace is a rejection, not drift.** The format gate refuses trailing whitespace outside fences (`2026-11-27-canonical-knowledge-format.md`), so such bytes never become a version and never produce a finding. The grammar provides an explicit hard-break marker, so rejecting two-space breaks loses no expressive power.
- **Lineage is persisted with the commit.** The validated manifest is written as an immutable blob referenced by the commit, so a crash before projection is replayed from the commit and a rebuild reproduces the same classification. The projection is not the only copy of a declared lineage.
- **Findings separate evidence from review state.** The classification above is recomputable evidence. A human dismiss, accept or acknowledgement is authoritative SQLite state keyed by a stable association, and survives a rebuild (`2026-11-27-derived-knowledge-indexes.md`). Nothing re-anchors automatically.
- **One rule set for gate and classification.** The gate rejects exactly: a duplicate id, a reused id, a lineage entry whose `from` is not old-only or whose target is not new-only, a section named twice, a split outside its bound, a move with an unequal fingerprint, a target in a document the operation did not name, a missing or malformed id attribute, and trailing whitespace outside a fence. A retained id with changed heading text or position is accepted without lineage. `2026-11-27-machine-owned-knowledge-writes.md` uses this same list.

The proof and classification mechanics are `crates/mindcore-runtime/src/knowledge/digest.rs` (both digests and the normaliser), `validator.rs` (`classify` and `validate_write` over the manifest DTOs in `lineage.rs`), and `store/lineage.rs` for the retained record and its publication-order-independent reads. The seam carries the result as `Section.span_digest` and `Section.fingerprint` in `crates/mindcore-spi/src/knowledge/mod.rs`.

### Verification

The criteria this record accepted; the digest, classification, gate and retained-record path is what `crates/mindcore-runtime/src/knowledge/` ships today, and the finding/projection clauses below take effect where the derived index and projection land.

- A retained id with changed heading text, level or position, and an equal fingerprint, produces no finding and needs no lineage.
- A retained id with a changed body produces one `section_modified` per anchored owner.
- A declared id replacement with an equal body produces a deletion with a successor and `auto_repairable: true`; with a changed body, a successor and `auto_repairable: false`; undeclared, a deletion and an addition.
- A same-document rename or split resolves its successors from the containing commit and stores no commit id for them; no commit points at itself, and the manifest contains no self-reference.
- A cross-document binding replays from the source commit's `Lineage-Op` and the retained lineage record after a restart and after every staging and batch ref is removed and a garbage collection runs; the successor is unchanged.
- A lineage record write failure leaves no batch decision ref and no head move; after a successful decision, a restart reconstructs the bindings from the durable batch and lineage records without the original request.
- A mutual move between two documents builds both final commits in either publication order with neither commit naming the other's candidate commit; the retained record resolves both successors to the same commits after restart.
- A source caught up before its target, followed by the target's publication, updates the source finding's successor on the next target projection or source finding read, with the source document's section and outline rows byte-identical before and after.
- A declared cross-document move with an equal fingerprint produces a deletion in the source with the target as successor; undeclared, a deletion and an addition.
- A related operation that publishes the source deletion and fails to publish the target produces a deletion with no successor and `auto_repairable: false`, plus a `lineage_target_unpublished` finding; no evidence names the unpublished target commit.
- A target published before the source transition attaches as a successor exactly as one published after it; the match is the recorded cross-document candidate commit, or the containing commit for a same-document target, never the publication order.
- If the recorded cross-document candidate never publishes and a later commit descending from the recorded base commit contains the target section, the same key refreshes once to that commit, with `auto_repairable` true only on an equal fingerprint, and a decision already recorded on that key remains; before either publication there is no successor. A same-document target needs no refresh, because its containing commit either published with the source or did not publish at all.
- A declared split into three within one published document produces one split finding with three successors; a split whose targets publish in part lists the published ones and opens `lineage_target_unpublished` for each missing one; an undeclared split produces a deletion and additions.
- A declared delete produces a deletion with `intentional: true`; an undeclared removal produces a deletion without it.
- A duplicate id and a reused id are each refused at the gate with its rule and byte range.
- Lengthening or shortening an existing interior blank-line run outside a fence, or changing boundary runs, produces no finding (inserting a blank line where there were zero interior blanks is significant and classifies normally) — all under unchanged projected fence membership; trailing whitespace is refused by the gate; an indentation change that alters block structure is `section_modified`; a whitespace change inside a fence is `section_modified`.
- A crash after the commit and before projection is repaired by replaying the commit's lineage, producing the same classification.
- A dismiss or accept decision survives a projection rebuild, and no finding is resolved or re-anchored automatically.

## Alternatives considered

- **Hash-only identity (the researched first draft).** Simplest: one hash per section decides everything. Rejected because the hash changes on heading, child and whitespace edits, so structural edits would dominate the findings, and because a hash cannot distinguish a rename from a delete plus an add.
- **Whole-document anchors only.** No section model. Rejected: one edit invalidates every anchor in the document.
- **Lineage for every heading change, including a retained id.** The previous draft's rule. Rejected: it makes an ordinary heading edit a declared event, and it contradicts identity being the id.
- **Mandatory lineage on every write.** Strongest trail. Rejected: an ordinary edit or addition would need a manifest it does not need, and the table's conservative row gives the right answer without one.
- **Infer a rename by an equal fingerprint.** Tempting for a pure move. Rejected because a copied block is indistinguishable from a rename, and a wrong successor silently re-anchors a Fact to text it never described.
- **Infer a split by containment or a similarity threshold.** Rejected: no deterministic threshold decides which of three new sections "is" the old one, and a wrong successor is worse than a deletion a reviewer sees.
- **Declare lineage inside the document.** Rejected: the document would carry its own history, and removing the attribute later would itself be a modification the drift check must explain.
- **Normalise trailing whitespace instead of rejecting it.** Rejected: inside a fence trailing whitespace is content, and outside a fence two trailing spaces are a hard break; a normaliser would have to guess which. Rejection keeps the equivalence set exact.

## Consequences

- Section identity is now the declared id alone: a heading edit, a level change or a move within the document changes nothing for an anchor, and a body edit is `section_modified` against the fingerprint. The two proofs stay separate — `span_digest` for hydration, `fingerprint` for drift — so a heading edit is detected by hydration without drifting the section.
- The gate and the classification share one list, implemented in `crates/mindcore-runtime/src/knowledge/validator.rs`: a candidate is refused or classified by the same rules, and a declared manifest is persisted with the commit so a rebuild reproduces the classification instead of guessing.
- Cross-document lineage survives independently of staging and batch refs: the retained record at `refs/mindcore/lineage/<op_id>` is a commit on a real ref, so collection cannot prune it, and resolution reads the target's chain rather than any publication order.
- Findings, their keys, the inbound-binding index, the refresh on projection and the SQLite review state are not in this crate: the derived-index record and the projection stage own them, and the store supplies the chains and records they read.
- **Undeclared restructures are noisy.** Every replaced id without a manifest becomes a deletion and an addition. Mitigation: `auto_repairable` and successor fields make the mechanical cases cheap to review, and writer tooling proposes a manifest that the writer must still declare.
- **Writers can misdeclare intent.** The gate validates structure, not truth. Mitigation: a changed body makes a rename non-repairable, and a `move` with an unequal fingerprint is refused, so a misdeclaration surfaces as an ordinary deletion.
- **A successor may be delayed until its target publishes.** Mitigation: the deletion is still reported, the declared target is named by `lineage_target_unpublished`, and the later completion is deterministic on the same finding key with the human decision preserved.
- **Lineage records accumulate.** One retained ref and record commit per operation that crosses documents. Mitigation: records are small, packed with other refs, and needed for the store's life; an operation without cross-document lineage writes none.
- **A record write failure would leave an unresolvable binding.** Mitigation: the record is written before the batch decision ref and the operation refuses on the undecided path if it cannot be written, so no decision exists and no source publishes without its record.
- **Refresh adds work to a target projection and a finding read.** Mitigation: the inbound index is derived, the refresh touches only affected finding evidence rows, and it never recompiles the source document; the cost is measured with the projection.
- **The target may publish a different commit than the operation built.** Mitigation: the record holds the target's base and candidate commits, so a replacement is found deterministically by descending the target's chain from that base; the same key refreshes once, after it publishes, and the source document is not rebuilt.
- **Id reuse detection reads the document's own history.** A reused id is refused only if its earlier use is in the document's lineage history. Mitigation: the check is bounded by the document's versions, not the corpus; an id that never had a recorded section is a new id.
- **Lineage manifests add bytes.** Mitigation: a manifest exists only for a write that changes identity, and most writes carry none.
- **The equivalence set may surprise.** Only the length of interior blank-line runs and boundary runs outside fences are ignored; the interior presence of a blank line is significant. Mitigation: the grammar forbids the ambiguous cases, and the rule is stated where writers look.

## References

- `crates/mindcore-runtime/src/knowledge/digest.rs` — `span_digest`, `fingerprint`, the document digest and the drift normaliser
- `crates/mindcore-runtime/src/knowledge/validator.rs`, `lineage.rs` — `classify`, `validate_write` and the manifest DTOs
- `crates/mindcore-runtime/src/knowledge/store/lineage.rs` — the retained record at `refs/mindcore/lineage/<op_id>`
- `crates/mindcore-spi/src/knowledge/mod.rs` — `Section.span_digest`, `Section.fingerprint`, `LineageRecord`
- `.agents/specs/architecture/lineage-validator.md` — the iteration 018 lineage contract (control checkout)
- `.agents/specs/architecture/knowledge-grammar.md` — the sibling grammar contract
- `.agents/specs/architecture/git-store-layout.md` — ref namespaces and the retained records
- `2026-11-27-canonical-knowledge-format.md` — the grammar whose gate enforces the rule list
- `2026-11-27-per-document-versioning.md` — per-document chains, the batch decision and settlement
- `2026-11-27-bare-git-knowledge-store.md` — the store that holds the lineage and settled records
- `2026-11-27-storage-agnostic-knowledge-seams.md` — the frozen seam that carries the proofs

## Revisions

- **2026-11-29 — promoted from proposed to implemented (iteration 018 D27).** `## Proposal` becomes `## Decision` in present tense, the acceptance criteria are kept as `### Verification`, and `## Risks` folds into `## Consequences`; the identity table, the refusal list, the ref name and the two proofs are unchanged. No earlier D27 rewrite was embedded in this record.
