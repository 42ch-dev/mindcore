# Knowledge layered read contract

## Scope

This contract defines the SPI admission boundary and the lifecycle rules for layered Knowledge reads, and names the served implementation that installs it. It does not define frame assembly or the protocol surface above the served read: the release checkpoint it names is a consumption-lifecycle rule that frame assembly calls at its boundary, not a description of how a frame is assembled.

## Current state

`AdmittedReadBinding` checks the host-supplied `ReadAdmission` before invoking a trusted `ReadBinding`. An absent scope is refused. Discovery is admitted before search; the admission port supplies a versioned candidate set to the provider before ranking and limiting, and each returned version is independently admitted. The host identifies the caller in its admission implementation; `ReadScope` is routing data, not proof of authority. `ReadCapabilities` describes available provider operations. A section handle identifies a collection-qualified document, version, section, half-open byte range and BLAKE3-128 digest. Hydration verifies the exact range and digest against the pinned version.

Current-view and findings requests carry the exact document version to admission and to the provider. A current-view provider refuses `ViewStale` if its head has moved, and `NotFound` if the requested version is ahead of the head or the document is a tombstone; findings must be read from the admitted version, never from a later head. The wrapper refuses a view or finding that names a different version.

Post-filtering alone cannot protect ranking or limits from hidden candidates. The host generates the admitted candidate set before retrieval: the Mind's registered collection plus only the shared containers a `shared_collection_access` row grants it, at their projected heads, minus every document whose own disclosure record is missing, retired, or declares `owner-private` to another viewpoint. A projected document with no disclosure record is absent-like, exactly as a hidden one is. The served binding ranks and limits inside that set, per collection, so a hidden candidate never takes a rank slot, and it repeats the facts pass after ranking: a reprojection that moved a version, tokens or span between the two reads refuses the search (`ViewStale`) instead of scoring one version under another version's handle. Candidate generation, ranking isolation and the projection-backed binding live in `mindcore-sqlite::knowledge` and `mindcore_runtime::spoke::served_knowledge`, outside this contract. The candidate derivation reads the grant, the read set and every disclosed head in one transaction, the ranking statement is bound to those admitted `(entry, version)` pairs so no row outside the set is read, and the admitted wrapper re-derives the complete set at the ranking boundary: a candidate that lost its grant, collection or disclosure after the set was built may have ranked, taken a limit slot or shaped the lexical statistics, so a moved set refuses the page (`ViewStale`) instead of answering one it decided.

The host's authority requires a live `knowledge_read` grant for the named Mind and admits the Mind's own collection plus only its explicitly authorized shared collections. Each requested item and version passes disclosure — collection membership, the document's own entry-level disclosure, and the projected head at or ahead of the pinned version — before ranking, at hydration, and again when a version set is released. A hidden item is indistinguishable from an absent one; no scope is inferred from a shared collection. History, log and diff are the separate cold path: keyed by document and version, read only on request, and answered from the version chain rather than the projection, so no historical blob is indexed or ranked. Every cold read is qualified by the request scope's Mind and each endpoint's own document reference — the collection in that Mind's admitted read set and the document's own disclosure record — and a diff admits both endpoints before either is read, so a hidden side answers the one absence and never discloses the visible one. The served path installs the boundary on every read and exposes three served surfaces beyond search and hydration, each admitted through the same port and read from the projection only, never carrying body prose: the L0 document cards (`node_kind: "document"`, document kind, canonical path, title, tags, summary, id, version, section count and size), ranked from the document-level index rather than row order; the container L1 answer — the container's own derived card (`node_kind: "collection"`, path, parent, name, depth, the agreed `kind`, the child count and a summary of that count, bounded independently of the corpus) plus its one-level direct children (each carrying `node_kind`, currently `"document"`) from the existing path derivation, in `(canonical_path, entry_id)` order — bounded by `B_L1` with a continuation carrying both ordering fields; and the document L1 outline, in position order, each entry carrying its complete pinned handle and byte size, bounded by `B_L1` with an omitted count and a continuation position, and answering the fixed oversized descriptor (entry id, kind, byte size, `oversized`, handle) plus a continuation past the skipped entry when a first entry alone cannot fit. A caller's budget is clamped to `B_L1` and charges the whole serialized page — envelope, flags, omitted count, continuation and entries — so no answer exceeds the declared budget, and a page whose envelope cannot fit refuses even when no entry remains. No page reports truncation without a continuation: one that cannot carry its first child refuses the same way, because a container child is navigation with no body to hydrate and no descriptor to emit. The fit is incremental: each entry is encoded once and only the small envelope is re-encoded per candidate count. A layer card is served only from a ready projection: an admitted document whose cursor is missing, not ready, or naming another version, commit or compiler refuses the read (`ViewStale`) instead of serving the migration's defaults, and the owning catch-up reindexes it before the caller retries. A budget below even the descriptor refuses as the caller's budget, never as the document's size. The served path also exposes two re-admission primitives, one for a frame's complete version set and one for a releasing frame's read set. The release checkpoint is `FrameSnapshot::revalidate_release`, which `mindcore_spi::frame::revalidate` runs after content, rules, memory and document heads and before assembly returns. The runtime's `FrameSnapshot` implementation reaches the served admission port, which re-derives the Mind's admitted collections and re-checks the `knowledge_read` grant at the host clock in one transaction; a grant revoked, expired or narrowed between admission and release refuses the frame with no rule body. The default `FrameSnapshot` refuses, so a second `FrameSnapshot` implementer cannot inherit an accept; only a snapshot that overrides the checkpoint releases a frame.

The served read exposes the vector-aware admitted search beside the existing lexical
`reader().search`, with the exact public signature:

```rust
pub async fn ServedLayeredRead::search_with_vector(
    &self,
    scope: Option<&ReadScope>,
    query: &str,
    vector: Option<&mindcore_spi::VectorQuery>,
    limit: usize,
) -> Result<Vec<SearchHit>, KnowledgeError>
```

It performs the same discovery admission, candidate derivation, per-collection pinned ranking,
candidate-set re-derivation and per-hit re-authorization as `AdmittedReadBinding::search`.
`ProjectionReadBinding`'s admitted search accepts the optional `VectorQuery` and sets
`RetrievalInput.query = vector.cloned()` for `SqliteRetrieval::search_admitted`, so the lexical and
vector channels fuse only over the admitted visible set and pinned `(entry, version)` pairs.
The candidate statement joins `vectors` on the query identity's canonical `identity_hash`, and the
vector channel reports `Served` only when at least one admitted candidate's stored row matches that
exact identity and ranks. `vector = None` preserves the lexical ranking unchanged. A vector row
under another identity never matches; a grant revocation, withheld document, moved projection or
deauthorized candidate keeps the same refusal as the lexical path.

## Invariants

- Every read is admitted before bytes are served; a caller without `knowledge_read` reaches neither
  `search` nor `hydrate`.
- Admission and the read are bound to the same admitted document version; a head move before the
  read refuses with no content from the moved version.
- A missing scope is refused; there is no default scope.
- Post-filtering of an already-ranked result is not a substitute for an authorized candidate set.
- History is a cold path: a historical version never enters the lexical or vector index, never takes a
  rank slot, and answers only under the admitted read set and the document's own disclosure.
- Superseded and revoked entry rows never enter layered search, list, page or cold history reads.
  They are reachable only through the kernel-native retired reads (`Mind::knowledge_list_retired`
  and `Mind::knowledge_history_chain`), which admit live `knowledge_read`, apply the same
  disclosure predicate, bound lineage walks at 32 edges with cycle/truncation reporting, and drive
  read-only transactions that are safe under `ReadOnly` and `SharedSqlite`. The SPOKE wire
  `HistoryPort` continues to answer `NOT_FOUND` for retired rows and exposes neither retired-read
  operation.
- The LKR `SectionHandle` always carries document, version, section id, byte range and span digest.
  `ReadScope` is an admission input and provider capabilities are declared by the binding, not held
  on the handle; a provider that cannot supply a required field refuses.
- `recall_context` public bytes are unchanged.

## Where it lives

- `crates/mindcore-spi/src/knowledge/mod.rs` — handle, `ReadScope`, admission port and candidate-set
  contract.
- `crates/mindcore-spi/src/knowledge/memory.rs` — in-crate `ReadBinding` implementation;
  `readonly.rs` — read-only `DocumentStore` provider, composed into a binding rather than implementing one.
- `crates/mindcore-spi/src/retrieval.rs` — the reserved `procedure` section kind
  (`PROCEDURE_KIND`) and its membership predicate (`is_reserved_kind`) beside `HARD_RULE_KINDS`.
- `crates/mindcore-spi/src/frame.rs` — `B_PROC` and the `M1` procedure part (`FrameProcedure`,
  `ProcedureHandle`, `MindFrame.m1_proc`); the release checkpoint `FrameSnapshot::revalidate_release`
  and its call from `revalidate`.
- `crates/mindcore-runtime/src/spoke/frame_reader.rs` — the procedure read beside the rules, with head and
  span proof and `unanchored` naming.
- `crates/mindcore-spi/tests/knowledge_contract/` — contract and admission/version-binding tests.
- `crates/mindcore-sqlite/src/knowledge.rs` — the admitted read set and its candidate versions.
- `crates/mindcore-runtime/src/spoke/served_knowledge.rs` — the SQLite admission port, the projection-backed
  binding, the served layered read (`search`, `search_with_vector`, `hydrate`, the `l0` cards, the
  bounded `container` L1 child navigation, the bounded document `outline`) and its release
  transaction. `Mind::search` in `crates/mindcore-runtime/src/mind.rs` embeds the query when an
  embedder with serving identity is configured and routes the resulting `VectorQuery` through
  `search_with_vector`; `Mind::search_with_vector` supplies the vector explicitly, and
  `Mind::reindex_vectors` fills the identity-partitioned document-section, Knowledge and memory
  vector caches through the host embedder. All keep the admitted set, live grant, digest
  revalidation and `SearchHit` ordering semantics.
- `crates/mindcore-sqlite/src/knowledge.rs` (`knowledge_list_retired`, `knowledge_history_chain`) and
  `crates/mindcore-runtime/src/mind.rs` (`Mind::knowledge_list_retired`,
  `Mind::knowledge_history_chain`) — the kernel-native retired-row and supersession-history reads.
- `crates/mindcore-runtime/src/spoke/served_history.rs` — the served cold path's document history, log and
  diff (`MindHistoryReads`) beside the grant-checking `HistoryPort`; `crates/mindcore-sqlite/src/knowledge.rs`
  holds its admission (`history_document_admitted_in`).
- `crates/mindcore-runtime/tests/history_cold_path.rs` — the cold-path acceptance tests.
- `crates/mindcore-sqlite/src/retrieval.rs` — the ranking channel; `search_admitted` binds the
  candidate statement to the caller's admitted pairs, so a hidden row is never read, its tokens
  move no statistic and its vector is never loaded.
- `crates/mindcore-sqlite/migrations/0014_document_metadata.sql` — the declared document `kind`,
  `tags` and `byte_size` a layer card reads from `document_index`; it marks every pre-existing
  cursor not ready, so the next catch-up reindexes those rows before a card is served.
- `crates/mindcore-runtime/src/spoke/entry/container.rs` — the deterministic container derivation
  (`Derivation::of`) the served container card and its one-level children are built from.
- `crates/mindcore-runtime/tests/layered_read.rs` — served-read acceptance tests.

## Lifecycle

The six stages are production, storage, projection, consumption, feedback and reproduction. Facts take 1→2→4; documents take 1→2→3→4. Feedback re-enters through production, never by writing backwards. A refused write stores nothing; document projections are disposable and never fence writes. Consumption admits before reads, suppresses revoked candidates, verifies anchors before packing and revalidates at release. Reproduction is deterministic from named inputs and time; no cross-document snapshot isolation is promised.

A revocation committed before admission excludes the item. One committed between admission and the release check refuses the frame. After release the consumer must reassemble; at most one in-flight frame is the bound. Fact revision replay, document version replay, projection rebuild, frame reproduction and set reproduction have distinct scopes and do not imply a cross-document snapshot.

## Interfaces

The provider is a trusted internal seam; only the admitted wrapper is suitable for a host-facing path. A versioned handle is not a capability and does not resolve to a newer version. `ViewStale` belongs to current views, not pinned hydration. Provider capabilities do not confer authority. The served read declares `search` and `hydrate` as its provider operations, and exposes `ServedLayeredRead::search_with_vector` as an inherent method on the served read rather than a `ReadBinding` operation or `ReadCapabilities` field: anchor and drift surfaces refuse by name (`CapabilityUnavailable`), never an empty answer, and no refusal carries a table, cursor or authorization fingerprint. The vector-aware search accepts an optional `VectorQuery` and keeps lexical behavior when it is absent. The layer views are served-face methods over the projection and body-free. Both L1 answers are bounded by `B_L1` over the whole serialized page, with a continuation; L0 is the single unpaged document-card surface (canonical path, title, kind, tags, summary, id, version, section count and size), read in one answer with no budget or continuation. A container's own card is separate — the child count and the agreed declaration, never a per-child list — and travels with its container L1 answer. The budget-and-continuation rule is L1's, not every view's. A container named as a leaf section is absent-like, and a listed outline entry hydrates from its own handle without another read.

## Constraints

There is no pipeline object, event bus, seventh stage or new shared-collection copy. Phase 1B egress, quarantine and cache behavior and peer carriers are outside this contract.

## Change obligations

- A change to admission, the authorized candidate set, the LKR handle fields or refusal codes updates
  this spec and the owning ADR together —
  [`.agents/adr/implemented/feature/2026-11-27-layered-knowledge-retrieval.md`](../../adr/implemented/feature/2026-11-27-layered-knowledge-retrieval.md)
  for the layer contract,
  [`.agents/adr/implemented/architecture/2026-12-02-read-path-supersession-and-revocation.md`](../../adr/implemented/architecture/2026-12-02-read-path-supersession-and-revocation.md)
  for suppression and revocation, and
  [`.agents/adr/implemented/feature/2026-12-02-soft-procedure-slot.md`](../../adr/implemented/feature/2026-12-02-soft-procedure-slot.md)
  for the procedure part — and adds a contract test for every binding.
- `CompletenessFlags.suppressed_reasons` records typed per-item `SuppressionReason` values
  (`Superseded`, `Revoked`, `SupersededAndRevoked`, serialized `snake_case` and omitted on the wire
  when empty); `FrameItem::Knowledge` carries optional provenance anchors (`source_id`,
  `quote_span`, `version`). Changing either updates `crates/mindcore-spi/src/frame.rs` and
  `crates/mindcore-spi/src/frame_binding.rs` together.
- No layered-read change may alter `recall_context` public bytes; the only allowed contract
  change is the registered cognition carrier's exclusion from the Knowledge slot, and the masked
  golden is the guard.
- A new provider capability updates `ReadCapabilities` and the refusal tests; capabilities never confer
  authority.
- Supersession, revocation or replay changes follow
  [`.agents/adr/implemented/architecture/2026-12-02-read-path-supersession-and-revocation.md`](../../adr/implemented/architecture/2026-12-02-read-path-supersession-and-revocation.md)
  and require its contract and replay tests.
- The SPI contract owns the release checkpoint's shape (`FrameSnapshot::revalidate_release`, which
  `revalidate` runs last and refuses by default, and `FrameSnapshot::revalidate_host_selections` for
  host-selected item revalidation); the served-read owner owns its live-authority implementation and
  must override it. A change to either updates both.
