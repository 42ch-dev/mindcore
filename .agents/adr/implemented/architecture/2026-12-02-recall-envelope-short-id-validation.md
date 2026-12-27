# ADR: The router speaks a consumer-neutral envelope with ephemeral short IDs, and a kernel validator refuses every decision that steps outside it
Status: implemented — sole standing record after proposed twin removal under 2026-12-26 scope pruning
Date: 2026-12-02
Related: `2026-12-02-active-recall-router-capability.md`, `2026-12-02-generic-core-and-consumer-boundary.md`, `2026-12-02-zero-mod-core-kernel-boundary.md`, `2026-12-02-mod-lifecycle-and-data-sovereignty.md`, `2026-12-02-router-model-selection-and-benchmark-program.md`, `2026-12-02-routing-trajectory-data-sovereignty.md` (rejected), `2026-12-02-action-oriented-evidence-rendering.md`, `2026-12-02-hard-constraint-reserve-and-rule-overflow.md`, `2026-12-02-mindframe-consumption-and-delivery-contract.md`, `2026-11-20-spi-capability-boundary.md`

## Problem

The inputs specify the router's input and output twice, differently. Input B sends `(utterance, scene_summary, active_holder, addressed_to)`, a compressed state directory, top candidates and `already_injected_manifest`, and receives `thinking_brief`, `selected_slots` and `selected_candidates`. Input A — the later rewrite — sends `current_input`, `recent_turns`, `mind_vitals`, `already_injected`, three host-state groups and a per-call `budget`, and receives `intent`, `epistemic`, `directives`, `slots`, `loops`, `cands`. Abstention is "empty arrays" in one and an explicit `epistemic = abstain` in the other. Only Input A has a short-ID codec and a capability advertisement. The sub-item quota is 8 in one and 6 in the other.

Three of Input A's choices leak or collide. `DomainLensHeader.domain_id` puts a consumer identifier into a core data model the capability layer reads and keys behaviour on — the leak the generic-core record bans (`2026-12-02-generic-core-and-consumer-boundary.md`). Its three host-state groups are named after one consumer's layer model; those nouns have no home in the kernel and belong in the anti-corruption grep, not in a schema. Its `L*` prefix for one group collides with the read-layer names `L0`–`L2` the kernel boundary record fixes.

Input B sends real ids to the model, as the delivered `reasoner_permutation` does. Input A's own JSON schema is internally loose: its per-array `maxItems` sum to more than `max_total_items`, so a schema-valid decision can violate the budget, and the total is checkable only in Rust.

## Decision

Route is a consumer-neutral task kind. The router speaks an ephemeral short-ID envelope: stable ids and hard rules do not cross the boundary, handles are call-local, schema and budget violations refuse the decision, and each validator refusal maps to one degrade reason. RouterIdentity and RouterCapabilities carry neutral identities and limits, with no profile key.

`I-000256` closes the authorization revalidation check for invisible host-named records: `FrameSnapshot::revalidate_host_selections` runs fail-closed revalidation inside `route_session` before any selection leaves the kernel.

### Implementation evidence

- `crates/mindcore-spi/src/routing/{codec,validator}.rs`
- `crates/mindcore-spi/src/frame.rs` (`FrameSnapshot::revalidate_host_selections`, `route_session`)
- `crates/mindcore-runtime/src/frame.rs` (`revalidate_host_selections`)
- `crates/mindcore-spi/src/routing/tests.rs`
- `crates/mindcore-spi/src/routing/route/tests.rs`

## Alternatives considered

- **Input B's field names.** Fewer fields. Rejected: Input A is the later rewrite and a superset; `epistemic`, `directives` and the budget have no Input B spelling to adopt.
- **Sub-item selection by stable key — Input B's `{ slot_id, item_keys[] }`.** Self-describing picks. Rejected: a key is a long identifier, so it either puts stable ids into the envelope and the decision — the leak the per-call table exists to prevent — or duplicates every sub-item's identifier in an ephemeral mapping the positional index needs neither of; an index is bounded by the instantiated schema and range-checked by the validator. The contract is unchanged: positional `items[]` over the per-call short-ID table.
- **`DomainLensHeader { domain_id, routing_hints }` as a request field (Input A).** Self-describing. Rejected: a consumer identifier in core data that the capability layer keys on is a Profile switch by data.
- **An opaque capability key instead of `domain_id`.** Hides the name, keeps the switch. Rejected: the kernel would still read a key to choose behaviour; with hints on the lens nothing keys on anything.
- **Keep Input A's three group names as fixed schema.** Matches the protocol. Rejected: two of the three are one consumer's layer-model nouns; the anti-corruption rule keeps them out of every core signature and data model.
- **Real ids in the envelope (Input B; the delivered rerank leg).** No codec. Rejected: long ids cost output tokens, and a model can reproduce an id it guessed; a handle makes an out-of-set id unspellable under constrained decoding and trivially detectable without it.
- **A fixed locked schema with static `maxItems` (Input A).** Stable across domains. Rejected: its arrays sum past the total, so schema validity does not imply budget validity; a per-call instance bounds each array by what was sent, and the template stays domain-free.
- **Enforce the budget only in the schema, or only in Rust.** One check. Rejected: a provider may ignore a schema; a static schema cannot express a per-call budget. Both halves are needed.
- **Salvage the valid ids of a partly refused decision.** More recall. Rejected: partial success is the silent degrade the consumer contract forbids.
- **Trust grammar-constrained decoding and skip the validator.** Cheaper. Rejected: the validator is the authorization boundary's witness — the table is the set of ids the caller was admitted to — and a provider's constraint is a convenience.
- **`profile_id` in `RouterCapabilities` (Input A).** Version pinning by profile. Rejected: a profile key the kernel reads routes by data; a provider's identity is its serving identity — `RouterIdentity`, as `EmbeddingIdentity` is for the embedder — and it names no consumer.
- **Persist the short-ID table.** Debugging. Rejected: a persisted table is a stable-id ledger by another name, and it would outlive the admission it was built under.
- **Input B's sub-item cap of 8, or Input A's 6, as a kernel constant.** One number. Rejected: neither is adopted; the budget is a per-call input and the benchmark pre-registration freezes the values it runs with (`2026-12-02-router-model-selection-and-benchmark-program.md`).
- **Empty arrays as abstention (Input B).** Fewer fields. Rejected: an explicit marker makes "the model chose nothing" checkable against "the model returned nothing because it failed"; the validator requires the two to agree.

## Consequences

- **A per-call schema instance costs a grammar compilation per call** on providers that compile constraints. Mitigation: the template compiles once; an instance differs only in enum values and bounds, and `supports_grammar_constrained_json` lets a host decline the instance.
- **Host-named groups mean two hosts can mean different things by one prefix.** Kept: the kernel interprets no key; the lens carries the meaning as text.
- **Refusing the whole decision on one bad handle wastes a mostly good route.** Kept: a retry is the host's trigger policy's decision; a salvage is a partial success with no flag for it.
- **Vitals keys are consumer-chosen and the kernel must never read them.** Mitigation: the anti-corruption grep covers the kernel crates, and the envelope treats the list as opaque pairs.
- **The input disagreements this record resolves** — field names, the sub-item cap, abstention spelling, the `L*` collision, where hints travel — are resolved by rule here; a later reconciliation of the two inputs into one source does not change this record without a revision.

The former proposed twin was deleted under `.agents/adr/implemented/process/2026-12-26-v03-scope-pruning-and-adr-cleanup.md`; unshipped criteria remain incomplete and are not marked done here.
