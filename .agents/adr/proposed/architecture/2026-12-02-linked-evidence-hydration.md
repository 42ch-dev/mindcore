# ADR: Linked evidence is hydrated one hop after a selection is validated, under the same live predicate — a post-selection step, never a retrieval channel

Status: proposed — the reverse edge and the layered read the hop needs do not exist before S6, Phase 1A has no start set for the walk, and both inputs place it inside the frame as pre-gate work
Date: 2026-12-02
Scope: What linked-evidence hydration is and is not — the zero-hop anchor round-trip Phase 1A owns, the one-hop walk from a selected item to its cited source, its prerequisites, the live predicate it runs under, its cap, dedupe and order, and why it is neither a frame stage nor a third retrieval channel
Related: `2026-12-02-active-recall-router-capability.md`, `2026-12-02-recall-envelope-short-id-validation.md`, `2026-12-02-provenance-anchors-across-kmc.md`, `2026-12-02-read-path-supersession-and-revocation.md`, `2026-12-02-mind-frame-deterministic-assembly.md`, `2026-12-02-mod-lifecycle-and-data-sovereignty.md`, `2026-12-02-egress-policy-and-late-result-revocation.md`, `2026-12-02-production-hardening-and-data-control.md`, `2026-11-27-layered-knowledge-retrieval.md`, `2026-11-27-hybrid-knowledge-index-strategy.md`, `2026-12-02-gated-knowledge-lifecycle-after-s5.md`, `2026-12-02-knowledge-production-and-admission.md`

## Problem

Both inputs want the same thing: when a selected item cites a source, fetch the source's bytes back into context, so that a turn with no lexical overlap with the underlying episode still gets it. Input B places the walk inside `assemble_mind_frame` as the first thing to build — a second candidate path that starts from the active `M1` slots' `provenance_refs`, follows a SQLite evidence edge backwards, re-checks `ACL-First + causal_cutoff + visibility_principal_id`, dedupes by `source_id`, orders by time and caps at 16. Input A places the same resolver after the route is validated, over the `provenance_refs` of the selected items.

Nothing it needs exists where it is placed. Phase 1A's `M1` holds hard rules only; Zero-Mod has no state slots and no `CognitiveMod`, so the frame has no start set to walk from. No "source → citing record" edge exists. `causal_cutoff` has no home in the kernel; visibility and withholding exist under other names. `ReadBinding::hydrate` and `HydratedSpan` are delivered — pinned span hydration with a digest check — and S6's L2 handle is the shape they serve (`2026-11-27-layered-knowledge-retrieval.md`).

Phase 1A already owes a hydration: U1's anchor round-trip, where every packed item's own `quote_span` hydrates to bytes that hash to its `span_digest` (`2026-12-02-provenance-anchors-across-kmc.md`). That is zero hops. The inputs' walk is one. And the retrieval channel is lexical and optional vector only; "a third channel is a new decision, not a degrade" (`2026-11-27-hybrid-knowledge-index-strategy.md`).

## Proposal

**Three things are named apart and never share a path.**

| | Hops | Start set | When | Owner |
|---|---|---|---|---|
| Anchor round-trip | 0 — an item's own span | every packed item | Phase 1A, U1 | `2026-12-02-provenance-anchors-across-kmc.md` |
| Linked-evidence hydration | 1 — a selected item to its cited source | the items a validated selection names | post-gate, after S6 | this record |
| Retrieval channels | — | the query | always | `2026-11-27-hybrid-knowledge-index-strategy.md` |

**Linked-evidence hydration is a post-selection step.** After a route is validated (`2026-12-02-recall-envelope-short-id-validation.md`) — or after any post-gate selection that names an item carrying `provenance_refs` — the kernel will resolve each referenced anchor **one hop** to the citing source's bytes, through the delivered hydration shape: a pinned handle (collection, document, version, section id, byte range, digest) answered with exactly those bytes or not found. The hop adds items to the pack only because an already-selected item points at them; it never widens the set a retrieval channel ranks, never scores, and is reachable from no query path. It is not a channel.

**Prerequisites — both post-gate.** S6's layered read with hydration handles and the admitted read set (`2026-12-02-gated-knowledge-lifecycle-after-s5.md`), and a **reverse edge** no boundary writes today: `(source anchor) → citing records`, a kernel index written when a record carrying `provenance_refs` enters through one of the four production boundaries — the anchor carriers of the provenance record gain a forward reference list, and the same boundaries write the edge; no fifth boundary and no Mod write (`2026-12-02-knowledge-production-and-admission.md`). The edge from a record to the derived state it supersedes, which Input A's example implies, is not walked: the backward pointer is rejected, the Memory instance is the Phase 1B validity row, and a record-to-derived-state dependency is the Mod lifecycle's dependency mask (`2026-12-02-read-path-supersession-and-revocation.md`, `2026-12-02-mod-lifecycle-and-data-sovereignty.md`). The hop goes from a selected item to its **cited source** and nowhere else.

**The same live predicate.** A hydrated item is admitted exactly as a retrieval candidate would be: `admit_mind` → live grants → coverage before any read; the read-path suppression rule — retired, revoked, superseded or undecidable items are absent; the anchor rule — a span whose bytes do not hash to its digest is refused; and from Phase 1B the memory validity row and the `egress_rev` compare at release (`2026-12-02-production-hardening-and-data-control.md`, `2026-12-02-egress-policy-and-late-result-revocation.md`). A hidden source answers exactly as an absent one, by count and error alike. `causal_cutoff` is **not adopted as a kernel concept**: a timeline cutoff is a Profile's rule or a Mod's (`mod-pov-filter`), supplied as lens text or enforced host-side; the kernel's only time is the explicit `now` input. `visibility_principal_id` is not adopted either: the delivered entry-visibility rule and withholding already decide per item and per version.

**Cap, dedupe, order.** One hydration cap per call, a kernel constant frozen in the pre-registration of the introducing stage; both inputs name 16 and that is the candidate value, adopted by the freeze and not here. Items are deduplicated by anchor — `source_id` plus `quote_span` — so two spans of one source are two items, and an item the pack already carries is not added again. A hydrated item follows the item that cites it; within one citing item the order is document position, then stable id. The pack never carries a time axis, so "time order" is not available and not invented.

**Budget and release.** Hydrated items are packed after the selected items under the pack's remaining budget, whole or skipped and named in `truncated[]` — the frame's existing rule, never a cut. Hydration completes before the operation's release re-verification in the `settle_recall` shape: a moved snapshot answers `REVISION_CONFLICT`, and a late result is discarded before any of it reaches a pack — a route stamped with an older `egress_rev` is dropped as `egress_revoked` and the un-routed pack is answered (`2026-12-02-egress-policy-and-late-result-revocation.md`).

**Position.** Post-gate, Branch B, after S6. Phase 1A builds the anchor round-trip and nothing of this record; the kernel boundary's exclusion list gains the reverse edge and the resolver.

## Alternatives considered

- **Inside `assemble_mind_frame` as the first build (Input B).** Zero added model calls. Rejected: Phase 1A has no start set; the frame's `M2` is one ranked candidate list and a hop that injects items outside the rank is a second `M2` source inside the layer under test.
- **A third retrieval channel beside lexical and vector.** One funnel. Rejected (hybrid-index record): a third channel is a new decision, not a degrade; linked evidence is keyed by an already-selected item, never by a query.
- **Walk from a record to the state it supersedes (Input A's example).** Richer. Rejected: the backward pointer is rejected and the dependency mask already owns record-to-derived-state edges.
- **Adopt `causal_cutoff` in the kernel (both inputs).** Matches the inputs' gate. Rejected: a timeline rule belongs to a Profile or a Mod; the kernel's only time is `now`.
- **A new visibility field (Input A's `visibility_principal_id`).** Explicit. Rejected: the delivered entry-visibility rule and withholding already decide per item and per version; a second spelling drifts from them.
- **Dedupe by `source_id` (both inputs).** Fewer items. Rejected: two spans of one document are two evidences; dedupe by anchor.
- **Time order (both inputs).** Natural reading. Rejected: Knowledge has no single time axis across documents and the frame carries order, not time.
- **N hops.** More recall. Rejected: unbounded cost, and the inputs cite one hop with the paper's ablation as the only evidence; a second hop is a new decision.
- **Hydrate inside the validator, or before it.** One pass, or earlier. Rejected: the validator is pure and hydration is a read under admission; an unvalidated selection's references are model output, so the hop runs only on handles the table resolved.

## Acceptance criteria

- Phase 1A: only the anchor round-trip exists; no reverse-edge index and no resolver exist in the build (grep-able); the reverse edge and the resolver appear in the kernel boundary's exclusion list.
- After S6: a selected item with `provenance_refs` yields its cited sources' bytes, each hashing to its `span_digest`; a cited source that is suppressed, revoked or outside the admitted read set yields nothing and no count or error discloses it.
- An item the pack already carries is not duplicated; two spans of one source are both kept.
- The cap holds; items beyond it are named in `truncated[]`; no item is cut.
- A revocation committing between the hop and release refuses the pack with `REVISION_CONFLICT`.
- The hop consults no retrieval index: with the lexical and vector indexes emptied a hop still resolves; with the reverse edge emptied it resolves nothing.
- No `causal_cutoff` and no new visibility field appears in any kernel signature (grep).
- These rows appear in the acceptance matrix of `2026-12-02-consumption-acceptance-and-evaluation.md` with this record as owner, at position post-gate (S6 consumer).

## Risks

- **The reverse edge is a new kernel index with a write on every anchored write.** Mitigation: it stores anchors the boundary already requires, and it is written in the boundary's own transaction.
- **A hop can pull a large source.** Mitigation: the cited span is hydrated, not the whole source; whole-or-skip under the remaining budget.
- **The cap may be too small to matter or too large to fit.** Mitigation: it is frozen by measurement in the introducing stage's pre-registration, as `B_min_reserve` is.
- **The two inputs place the walk differently** — in the frame as pre-gate work, or after validation. Resolved here as post-selection, post-gate; the frame's zero-provider claim is untouched either way.
