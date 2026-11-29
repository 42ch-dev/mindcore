# ADR: The Knowledge seams are object-safe traits over DTOs with no storage types

Status: implemented — `crates/mindcore-spi/src/knowledge/` holds the three Knowledge traits, a closed error taxonomy and two reference providers; `rg -n -e sqlx -e gix -e 'std::fs' -e Transaction -e Connection -e '\btype\s+[A-Z]\w*\s*[:=]' crates/mindcore-spi/src/knowledge/` returns no match
Date: 2026-11-27
Class: architecture
Related: `2026-11-27-bare-git-knowledge-store.md`, `2026-11-27-derived-knowledge-indexes.md`, `2026-11-27-per-document-versioning.md`, `2026-11-27-layered-knowledge-retrieval.md`

## Problem

The capability traits in `mindcore-spi` are object-safe, `Send + Sync`, and tested for external implementability (`crates/mindcore-spi/tests/mock_adapter.rs:199`). A Knowledge seam that leaks `gix::Repository`, an `sqlx` transaction, a file handle or an associated transaction type breaks that test, makes `dyn` composition impossible, and ties every consumer to one driver.

The deployment goal makes this urgent rather than stylistic: an edge runtime has no POSIX filesystem and no Git binary, only an object store with conditional writes and a read-only index. If the contract assumes refs and reflogs, that deployment cannot be served without a fork of the engine. If the contract assumes a working tree, it is the design the refactor forbids.

The existing storage surface does not help: the store is one SQLite file with a single connection and synchronous transaction borrows, and the serve path takes concrete ports. Nothing in the Knowledge path is implementable against an object store without a contract that names only data and versions.

## Decision

Three traits in `crates/mindcore-spi/src/knowledge/mod.rs`, all object-safe and `Send + Sync`, every parameter and return a DTO declared in that module:

- **`DocumentStore`** — twelve async methods plus a synchronous `capabilities()`: `begin_attempt`, `head`, `blob`, `stage`, `publish`, `publish_batch(operation_id, attempt, candidates, lineage, require_atomic)`, `discard`, `lineage`, `write_lineage`, `changes`, `log`, `diff`.
- **`Compiler`** — synchronous and pure: `version()` and `compile(&[u8])`. Rule violations arrive as `Compilation.violations` data; `Err` is reserved for `ProviderFailed`.
- **`ReadBinding`** — six async methods: `ensure_view`, `search`, `hydrate`, `anchored` and `findings` carry a `ReadScope`; `revalidate` does not. The scope is a routing input, not proof of admission — see the trusted-only consequence below. A current view is pinned to a head and a compiler version; `revalidate` answers `ViewStale` when either moves, while `hydrate` answers the bytes of the version its handle names and never `ViewStale`.

`KnowledgeError` is a closed `thiserror` taxonomy of nine variants — `CapabilityUnavailable(&'static str)`, `ViewStale`, `NotFound`, `StagingExpired`, `AttemptRevoked`, `StaleBase`, `AlreadyExists`, `InvalidDocument`, `ProviderFailed`. `CapabilityUnavailable` is the variant both composition and runtime read, so an unsupported operation is a distinguishable answer rather than a mis-typed success.

The compilation surface is `Compilation { metadata: Option<MetadataCard>, sections: Vec<Section>, outline: Vec<String>, digest: String, violations: Vec<Violation> }`. `MetadataCard { canonical_path, summary, kind: Option<String>, tags: Vec<String>, canonical_path_span }` is the declared metadata block, and `None` when the block is missing, unrecognised or unparsable (including invalid UTF-8) as well as when it parsed but broke a key rule. `Section { id, heading, level: u8, kind, span, span_digest, fingerprint, id_span }` carries two proofs rather than one: `span_digest` hashes the span's exact bytes, so a hydration can prove it returned the bytes the handle names, and `fingerprint` hashes the normalised body after the heading line under the full document's fence context, so drift is decided over the section's content as the canonical grammar sees it — an edit that reclassifies body lines as fenced or unfenced (for example de-indenting a list-item heading) changes the fingerprint even with identical body bytes, because the canonical content changed. `span_digest` changes whenever the span bytes change, heading text or attribute edits included; `fingerprint` changes only when the direct body changes outside the normaliser's equivalence.

**Revised in iteration 018.** The single `Section.digest` this record first froze could not serve both jobs: one value cannot change when a heading is edited (hydration must detect it) and stay equal when the same edit must not drift the section, as `2026-11-27-stable-section-identity-and-drift.md` requires. `Compilation` also had no carrier for the L0 metadata card `2026-11-27-canonical-knowledge-format.md` derives, so the block's declared keys had nowhere to land. `Section.digest` is split into `span_digest` and `fingerprint`, `Section` gains `level` and `kind`, and `Compilation` gains `metadata`. This is the output contract the S2 compiler must satisfy: S1 still ships no product `Compiler`, so the two reference providers and the contract suite carry the shape until `crates/mindcore-knowledge/` lands, and no alias for the old field survives in the meantime.

Two reference providers prove the contract in `crates/mindcore-spi/src/knowledge/`:

- `memory.rs` — `MemoryDocumentStore` implements all thirteen methods over one in-memory state with a single mutex, advertises `atomic_multi_publish: true`, derives `changes`/`log`/`diff` from its own version chain, persists lineage records, and carries a `#[cfg(test)]` `fail_next_lineage_write` hook that only its own test module uses to exercise the decision precondition. `MemoryReadBinding` takes an injected `Arc<dyn Compiler>` and holds no projection state; `ensure_view` pins the head and compiler version, `hydrate` compiles the pinned version and slices the named span.
- `readonly.rs` — `ReadOnlyDocumentStore` wraps a store and removes the write face: the six write methods answer `CapabilityUnavailable("knowledge.publish")`, the six read methods delegate, and `capabilities()` is all false. It holds neither a `Compiler` nor a vector channel; its read surface is answered by a composed `ReadBinding`.

`crates/mindcore-spi/tests/` holds one contract suite in three groups — `read_group`, `write_refusal_group`, `writable_publication_group`, each taking `&dyn` traits. `ExternalStore` implements all three traits outside the defining crate and binds each as `&dyn`. Both shipped providers pass the read and write-refusal groups; the read group reaches the read-only store through a `MemoryReadBinding` over it. The writable-publication group runs for three implementations: `MemoryDocumentStore`, `ExternalStore`, and the in-test `NonAtomicStore` wrapper, whose strict batch must be refused with `CapabilityUnavailable("knowledge.publish.atomic")` before any write. The read-only provider is never asked to execute a publication case.

The provider semantics that S1 fixes, left open by the design:

- **Tombstone is a zero-byte candidate.** `stage` with empty bytes records a version with `deleted = true` and an empty blob; `DocumentHead.deleted` and `ChangeEntry.deleted` both derive from it. A real store may express the same state as a commit trailer, which does not change the seam: `deleted` is the only outward signal.
- **Refusal precedence is revoked before expired**, checked in a fixed order in `stage`, `publish` and `publish_batch`, and no decision-before refusal creates a batch ref. `discard` writes the revocation marker before deleting staging credentials, so "revoked with the credential still present" is not reachable through seam calls; `memory.rs` asserts that state white-box, and the suite asserts the two reachable shapes — `begin_attempt → stage → discard → publish` answers `AttemptRevoked`, and publishing an already-consumed candidate on a live attempt answers `StagingExpired`.
- **Publication returns per-document outcomes, never one success for the set.** One staging credential publishes once; the same credential twice in one call is refused with `InvalidDocument("duplicate staging credential")` before the decision point. A batch-level refusal — revoked attempt, expired credential, duplicate credential, missing atomicity — answers `KnowledgeError` before any write, so only post-decision results reach `PublishOutcome`: `Published` (the named commit is the head or an ancestor of it, so "already committed" folds in) or `Unpublished { HeadMoved | RefBusy | NotFound }`. `require_atomic` on a provider without `atomic_multi_publish` answers `CapabilityUnavailable("knowledge.publish.atomic")` before any write. `publish` uses the parent recorded at staging time, never a value derived from the candidate's `version`, and rejects a candidate whose fields disagree with the staged record.
- **Lineage precedes the decision ref.** `publish_batch` with `lineage: Some` first requires a successful `write_lineage`; a failure leaves no batch ref, no moved head and no consumed credential, and a retry may use the same operation id once the cause of the failure is resolved.
- **S1 does not settle a batch.** After the decision ref exists, `publish_batch` keeps it and every staging credential, published ones included. The existing-ref check runs **before** the lineage write, so a replay under a decided operation id answers `AlreadyExists(operation_id)` without writing anything; an earlier pre-decision refusal (a moved parent, a missing credential) may still answer first, because those checks precede it. `discard` on a decided attempt answers `InvalidDocument("attempt decided a batch")` without freeing a credential. `BatchOutcome::is_committed()` carries the `committed`/`incomplete` verdict as data, and publication is then applied per document by compare-and-swap, so a non-strict batch over two staging credentials of one document publishes the first and reports the second `Unpublished { HeadMoved }`.
- **`diff` is keyed by ATX heading text.** `DocumentStore` holds no `Compiler`, so sections are compared by heading text, with levels 1–6 recognised, fenced code excluded and unclosed fences running to the end of the document.
- **`search`, `anchored` and `findings` return empty.** S1 has no projection, no anchor store and no drift engine, and the seam has no document enumeration; each of the three sites carries a `shortcut:` marker naming the stage that supplies its inputs.

## Alternatives considered

- **A concrete Git-backed store type behind a thin wrapper.** Fewer abstractions and faster to ship. Rejected: no in-memory tests without a repository, no edge deployment, and the wrapper becomes the contract every caller programs against.
- **An associated transaction type, as `MemoryRepository` uses.** Strong typing over a driver. Rejected: an associated type makes the trait unusable as `dyn`, which the serve composition requires, and it ties the seam to one driver.
- **Synchronous store methods.** Simpler to call. Rejected: a read-only edge provider answers from a remote store and is asynchronous; a synchronous seam would force a blocking wrapper into an async path.
- **Expose the Git repository or the SQL connection.** Maximum power for an implementer. Rejected: it breaks the crate's own boundary rule and the external-implementability test, and it lets a caller depend on loose-object behaviour the store may change.
- **A separate edge implementation of the engine.** No seam at all. Rejected: two engines drift, and the read model would be implemented twice with two sets of bugs.
- **One monolithic trait for store, compile and read.** Fewer names. Rejected: a read-only provider would have to implement writes it never performs, and the compiler would be entangled with storage.
- **A trait method that commits a set and returns one outcome.** Convenient for callers. Rejected: it forces every provider either to fake atomicity it cannot guarantee or to refuse a capability the caller cannot distinguish from a bug; the per-document outcome is the honest shape.
- **A trait per provider capability (history, search, write) with runtime discovery.** Flexible. Rejected as premature: it multiplies the `dyn` combinations before a second provider exists, and the provider suite would have to test a matrix.

## Consequences

- Every later stage adds an implementation behind these traits without editing them: S2 the compiler, S3 the Git store and batch settlement, S5 the projection, S6 the runtime read binding. A contract change is a revision of this record, not a patch to a signature.
- The three-group suite is the admission test for a provider, so contract drift is caught by adding a case rather than by review. The registered capability is still self-declared in S1 — `capabilities()` is the advertisement and the suite is run per provider; deriving admission from a group result, and rejecting a non-conforming provider at composition, belongs to S3/S6.
- `async_trait` boxes a future on every call. Calls are per document version rather than per byte, and the cost is measured in the read path at S6.
- **The read binding is trusted-only in S1.** `ReadScope` is a routing input, not a proof of authorization: `ensure_view` and `hydrate` resolve a caller-supplied address without consulting it, and `revalidate` carries no scope at all. The S6 serve path admits every read before the binding sees it; a provider assembled without that boundary must enforce the scope itself. A caller must not read a `CurrentView` or a staged credential as evidence of admission.
- **`atomic_multi_publish` means "honours the requested atomicity", not "always all-or-none".** An advertising provider is all-or-none under `require_atomic = true` and may return per-document outcomes under `require_atomic = false`. Both hold for `MemoryDocumentStore`.
- `MemoryDocumentStore` is a proof vehicle: one mutex, in-memory state lost on drop, no clock, no crash recovery, no quota. It proves the contract is implementable; it is not a concurrency model or a durability claim.
- **S1 is not a working store.** A reader must not take the seam for one: there is no durable or Git-backed provider (S3), no product `Compiler` — the suite uses ATX-heading fixtures (S2), no projection, anchor store or drift engine, so `search`, `anchored` and `findings` answer empty (S5/S7), no settlement sweep, garbage collection or TTL, so a decided batch keeps its ref and every credential for the provider's lifetime (S3), no composition-time admission gate (S3/S6), and no runtime wiring. The existing SQLite knowledge path is untouched and no crate was added. The proposal's read-your-write obligation on a remote provider is neither expressed nor tested, because S1 has no remote provider to refuse a publish (S3).
- Capabilities the proposal promised that S1 does not provide, each with the stage that owns it:
  - **Publish-phase failure after the decision ref exists and one head has moved** — under S1's single mutex the parent checks before the decision point exclude this for every candidate the batch inspects; a non-strict batch over two distinct staging credentials of one document reaches `Unpublished { HeadMoved }` only because the batch's own first write moved that head. A genuine injected failure between the decision and a per-document compare-and-swap needs a real store. Owned by **S3**.
  - **A provider that advertises publication but fails the writable-publication group is refused at composition** — the seam offers `capabilities()` and `CapabilityUnavailable("knowledge.publish.atomic")`, but nothing registers or rejects a provider in S1. Owned by **S3/S6**.
  - **A decided batch whose credential is older than the TTL still publishes** — the S1 provider has no clock and no TTL parameter; it proves the stronger invariant that a decision never invalidates a credential. The TTL itself is **S3** provider configuration.
  - **A lineage record is readable after every staging and batch ref is removed and a garbage collection runs** — S1 never removes a batch ref and has no sweeper; the observable equivalent is readability after `discard` removes all staging credentials. Owned by **S3**.
  - **A read-only provider answers every read-binding method without a compiler** — the store is compiler-free and advertises nothing, but its read surface is answered by the composed `MemoryReadBinding`, which needs a `Compiler` to produce sections and spans. A compiler-free stored projection is **S5**.
- Residual risks and their mitigation: the seam settling on the lowest common denominator of Git and object storage (optional behaviour is advertised through `StoreCapabilities`, and Git-only behaviour is tested with the Git provider at S3); a provider claiming a group it cannot pass (the suite is the admission test, and each provider's group call site is explicit); an untested corner in a new provider (the suite grows with each provider-specific bug that generalises); the single-connection SQLite store constraining the read binding (no seam method performs store I/O inside a database transaction, and the projection engine owns the transaction boundary at S5/S6).

## References

- `crates/mindcore-spi/src/knowledge/mod.rs` — the three traits, `KnowledgeError`, the DTOs
- `crates/mindcore-spi/src/knowledge/memory.rs`, `readonly.rs` — the reference providers
- `crates/mindcore-spi/tests/knowledge_contract/` — the three groups, `ExternalStore`, `LineCompiler`

## Revisions

- **2026-11-29 — `Section.id_span` and `MetadataCard.canonical_path_span`.** `Section` gains
  the id token's byte range and `MetadataCard` the `canonical_path` value's. The lineage
  validator cannot produce honest spans without them: three of its candidate rules refuse a
  named document or a path, and before this revision the compiler computed both ranges and
  discarded them, so a refusal could point only at a whole heading line or a whole block.
  Both are deterministic outputs of the same input bytes and participate in `PartialEq` —
  same bytes, same spans; a differing span means the inputs differed. Adding a field changes
  the output shape for the same bytes, so `CanonicalCompiler::version()` moves to
  `canonical-knowledge/2`. The grammar page and both of its copies record the same fields, and
  every construction site in this crate and `mindcore-knowledge` fills them.
