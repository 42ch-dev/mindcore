# Knowledge layered read contract

## Scope

This contract defines the SPI admission boundary and the lifecycle rules for layered Knowledge reads. It does not assert served integration.

## Current state

`AdmittedReadBinding` checks the host-supplied `ReadAdmission` before invoking a trusted `ReadBinding`. An absent scope is refused. Discovery is admitted before search; the admission port supplies a versioned candidate set to the provider before ranking and limiting, and each returned version is independently admitted. The host identifies the caller in its admission implementation; `ReadScope` is routing data, not proof of authority. `ReadCapabilities` describes available provider operations. A section handle identifies a collection-qualified document, version, section, half-open byte range and BLAKE3-128 digest. Hydration verifies the exact range and digest against the pinned version.

Current-view and findings requests carry the exact document version to admission and to the provider. A current-view provider refuses `ViewStale` if its head has moved, and `NotFound` if the requested version is ahead of the head or the document is a tombstone; findings must be read from the admitted version, never from a later head. The wrapper refuses a view or finding that names a different version.

Post-filtering alone cannot protect ranking or limits from hidden candidates. The host must generate the admitted candidate set before retrieval, and a search provider must rank and limit only that set. The contract defines those obligations; production candidate generation and ranking isolation are not implemented here.

The host's authority must require a live `knowledge_read` grant for the named Mind and admit the Mind's own collection plus only its explicitly authorized shared collections. Each requested item and version must pass disclosure. A hidden item is indistinguishable from an absent one; no scope is inferred from a shared collection. The host must install the boundary on every served read and revalidate live authority in the frame release transaction. Neither served installation nor release revalidation is implemented by this SPI contract.

## Invariants

- Every read is admitted before bytes are served; a caller without `knowledge_read` reaches neither
  `search` nor `hydrate`.
- Admission and the read are bound to the same admitted document version; a head move before the
  read refuses with no content from the moved version.
- A missing scope is refused; there is no default scope.
- Post-filtering of an already-ranked result is not a substitute for an authorized candidate set.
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
  `ProcedureHandle`, `MindFrame.m1_proc`).
- `crates/mindcore-spoke/src/frame_reader.rs` — the procedure read beside the rules, with head and
  span proof and `unanchored` naming.
- `crates/mindcore-spi/tests/knowledge_contract/` — contract and admission/version-binding tests.
- Served-path wiring, candidate-set generation and release revalidation are wp2 work outside SPI.

## Lifecycle

The six stages are production, storage, projection, consumption, feedback and reproduction. Facts take 1→2→4; documents take 1→2→3→4. Feedback re-enters through production, never by writing backwards. A refused write stores nothing; document projections are disposable and never fence writes. Consumption admits before reads, suppresses revoked candidates, verifies anchors before packing and revalidates at release. Reproduction is deterministic from named inputs and time; no cross-document snapshot isolation is promised.

A revocation committed before admission excludes the item. One committed between admission and the release check refuses the frame. After release the consumer must reassemble; at most one in-flight frame is the bound. Fact revision replay, document version replay, projection rebuild, frame reproduction and set reproduction have distinct scopes and do not imply a cross-document snapshot.

## Interfaces

The provider is a trusted internal seam; only the admitted wrapper is suitable for a host-facing path. A versioned handle is not a capability and does not resolve to a newer version. `ViewStale` belongs to current views, not pinned hydration. Provider capabilities do not confer authority.

## Constraints

There is no pipeline object, event bus, seventh stage or new shared-collection copy. Phase 1B egress, quarantine and cache behavior and peer carriers are outside this contract.

## Change obligations

- A change to admission, the authorized candidate set, the LKR handle fields or refusal codes updates
  this spec and the owning ADR together — `2026-11-27-layered-knowledge-retrieval.md` for the layer
  contract, `2026-12-02-read-path-supersession-and-revocation.md` for suppression and revocation,
  and `2026-12-02-soft-procedure-slot.md` for the procedure part — and adds a contract test for
  every binding.
- No change may alter `recall_context` public bytes; the masked golden is the guard.
- A new provider capability updates `ReadCapabilities` and the refusal tests; capabilities never confer
  authority.
- Supersession, revocation or replay changes follow
  `2026-12-02-read-path-supersession-and-revocation.md` and require its contract and replay tests.
- Served-path wiring and release revalidation land with the served-read owner, not in this SPI contract.
