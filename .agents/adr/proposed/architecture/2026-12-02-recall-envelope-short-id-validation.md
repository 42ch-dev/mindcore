# ADR: The router speaks a consumer-neutral envelope with ephemeral short IDs, and a kernel validator refuses every decision that steps outside it

Status: proposed — the two inputs disagree on field names, quotas and where domain hints travel, no short-ID codec or decision validator exists, and the contract is exercised only once a router is built after the gate
Date: 2026-12-02
Scope: The request and decision shapes the router speaks — which input's names win, how host state and domain hints enter, the ephemeral short-ID lifecycle and its resolution to stable ids, what the validator checks, abstention, the capability advertisement and the named degrade reasons; the trait and operation are `2026-12-02-active-recall-router-capability.md`'s
Related: `2026-12-02-active-recall-router-capability.md`, `2026-12-02-generic-core-and-consumer-boundary.md`, `2026-12-02-zero-mod-core-kernel-boundary.md`, `2026-12-02-mod-lifecycle-and-data-sovereignty.md`, `2026-12-02-router-model-selection-and-benchmark-program.md`, `2026-12-02-routing-trajectory-data-sovereignty.md`, `2026-12-02-action-oriented-evidence-rendering.md`, `2026-12-02-hard-constraint-reserve-and-rule-overflow.md`, `2026-12-02-mindframe-consumption-and-delivery-contract.md`, `2026-11-20-spi-capability-boundary.md`

## Problem

The inputs specify the router's input and output twice, differently. Input B sends `(utterance, scene_summary, active_holder, addressed_to)`, a compressed state directory, top candidates and `already_injected_manifest`, and receives `thinking_brief`, `selected_slots` and `selected_candidates`. Input A — the later rewrite — sends `current_input`, `recent_turns`, `mind_vitals`, `already_injected`, three host-state groups and a per-call `budget`, and receives `intent`, `epistemic`, `directives`, `slots`, `loops`, `cands`. Abstention is "empty arrays" in one and an explicit `epistemic = abstain` in the other. Only Input A has a short-ID codec and a capability advertisement. The sub-item quota is 8 in one and 6 in the other.

Three of Input A's choices leak or collide. `DomainLensHeader.domain_id` puts a consumer identifier into a core data model the capability layer reads and keys behaviour on — the leak the generic-core record bans (`2026-12-02-generic-core-and-consumer-boundary.md`). Its three host-state groups are named after one consumer's layer model; those nouns have no home in the kernel and belong in the anti-corruption grep, not in a schema. Its `L*` prefix for one group collides with the read-layer names `L0`–`L2` the kernel boundary record fixes.

Input B sends real ids to the model, as the delivered `reasoner_permutation` does. Input A's own JSON schema is internally loose: its per-array `maxItems` sum to more than `max_total_items`, so a schema-valid decision can violate the budget, and the total is checkable only in Rust.

## Proposal

**Input A v1.1 is the protocol baseline; Input B is a mechanism source.** Where they disagree, the rule is stated here and nothing is merged silently.

**The shapes.**

```text
ActiveRecallRequest (operation input, host → kernel)
  active_holder_label, addressed_to_label?, mind_vitals[(key, value)], already_injected[],
  groups[(prefix, kind: text | structured, record_ids[])],
  recent_turns[], current_input,
  budget: RecallSelectionBudget { max_total_items, max_subitems_per_group, max_directives }, timeout

Envelope (kernel → router): the request with every record_id replaced by a short ID
  and every item reduced to its summary; the ranked soft candidates are the last group;
  hard rules never enter it — they are the frame's fixed, non-selectable part

ActiveRecallDecision (router → kernel)
  intent, epistemic: grounded | tentative | abstain,
  directives[], selections[{ id: short ID, items?: [sub-item index] }]
```

Input A's names win throughout, with three exceptions named here. Its three hard-coded host-state groups become **host-named candidate groups**: the host names each group with a one-letter prefix, a `kind` and the stable record ids it holds; the kernel admits every record under the live predicate before any short ID exists, drops the ones the caller may not see without disclosing that they existed, and never reads a group's meaning. What one consumer calls its overrides, its loops and its slots is that consumer's configuration of groups, not schema. Its decision arrays `slots`, `loops` and `cands` collapse into one `selections` list over those groups. And `max_subitems_per_slot` is `max_subitems_per_group`, because "slot" names a frame slot in this corpus — and it is a per-group sum: the sub-items a decision selects across one group's selections are counted together against it, never per selected item. Input B's `thinking_brief` is `intent`; its `selected_slots` and `selected_candidates` are `selections`.

**Domain hints ride the lens seam.** `DomainLensHeader` is not adopted. `CognitiveTaskKind` gains `Route`, and the host's `DomainLens::describe(Route)` returns `LensOutput` — `salience_criteria`, `redlines`, `evidence_bar`, `persona_and_stance` — as declarative text the workflow places in the fixed prompt skeleton (`crates/mindcore-spi/src/lib.rs`). A lens is synchronous, pure and host-supplied, the seam `absorb` and `deliberate` already use; `None` means the fixed skeleton alone. No `domain_id`, no `routing_hints` field and no profile key appears in the request, the decision, the validator, a refusal or any stored datum. `mind_vitals` stays an open key–value list; a Zero-Mod core leaves it empty, and the kernel treats every key as data and branches on none.

**Ephemeral short IDs.** An `EphemeralShortIdCodec` assigns handles per group (`<prefix><n>`, sub-items `0..j`) **after admission and only for this call**. The `ShortIdTable` maps each handle to the stable record id, its revision and its anchor; it is built in memory, never persisted, never logged, and dropped when the call returns. Real ids never leave the kernel in the envelope. Because prefixes are host-named per call, the core fixes none, and the read-layer names are never handles. Every returned handle is resolved back through the same table; a trajectory record stores handles and content, never stable ids (`2026-12-02-routing-trajectory-data-sovereignty.md`).

**The validator — `validate_recall_decision`.** Deterministic, in the kernel, run after the provider returns and before anything is released; the provider never validates itself. It refuses, by name, a decision that:

- is not complete valid JSON against the schema — no prose stripping, no retry, the delivered `PromptReasoner` rule;
- names a handle absent from this call's table, a sub-item index outside the named item's range, or `items` on a `text` group;
- exceeds the per-call `budget` — total selected items, the sub-items selected across any one group's selections summed against `max_subitems_per_group`, or directives;
- carries a directive outside `^(USE|AVOID|CHECK): .{2,80}$` (Input A's grammar; Input B specifies none);
- sets `epistemic = abstain` with a non-empty selection, or claims `grounded` or `tentative` with an empty one — abstain and empty selections are equivalent.

One failed check refuses the **whole** decision. Nothing is salvaged; the route is dropped with `route_degrade: invalid_output` or `decision_refused` (`2026-12-02-active-recall-router-capability.md`).

**Schema and budget.** The per-call `budget` is authoritative; no quota is a kernel constant, and the host's Profile sets the defaults it runs with. The JSON schema is one template instantiated per call from the envelope: each `id` pattern is the set of handles actually sent and each array is bounded by what was sent, so a grammar-constrained provider cannot spell an out-of-set handle. The validator runs regardless, because a provider may not honour the schema.

**Capability advertisement.** The advertisement is the router's `RouterIdentity` — returned by `identity()` on the trait and defined in `2026-12-02-active-recall-router-capability.md`: `provider_id`, `model_id`, `model_version` and `contract_digest` — plus Input A's `RouterCapabilities`, adopted without `profile_id`: `max_input_tokens` — the kernel trims the envelope deterministically before the call, dropping retrieval candidates first; if a host-named group alone exceeds it, or trimming empties the ranked candidate group, the route is dropped before the router is called and the un-routed authorized pack is answered with `route_degrade: envelope_over_budget`, hard-part parity and no router output (`2026-12-02-active-recall-router-capability.md`) — and `supports_grammar_constrained_json`. The `contract_digest` covers what this record owns: the routing prompt skeleton, the decision schema template and the validator version. A change to any of the three is a different router, *not yet ablated* again on every surface (`2026-12-02-active-recall-router-capability.md`, `2026-12-02-mod-lifecycle-and-data-sovereignty.md`), and the benchmark pre-registration pins the `RouterIdentity` of every arm's router as Stage 1 pins its models (`2026-12-02-router-model-selection-and-benchmark-program.md`). The kernel reads the identity to record and compare, never to branch, and never reads a profile key or any consumer identifier.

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

## Acceptance criteria

- `CognitiveTaskKind` has a `Route` variant; `DomainLens::describe(Route)` returns text fragments only and never replaces the prompt skeleton, schema, validation or authorization; with no lens the fixed skeleton alone is used.
- No field of `ActiveRecallRequest`, the envelope, `ActiveRecallDecision`, `RouterIdentity`, `RouterCapabilities`, any refusal or any stored datum carries a consumer identifier, a profile key or a consumer's layer-model noun (the anti-corruption grep, extended to this record's identifiers).
- No stable record id occurs in the serialized envelope: a test searches the envelope bytes for every record id the table holds and finds none.
- No hard rule enters the envelope: no reserved-spelling item and no `M1` id occurs in it; when the hard rules overflow, no envelope is built and the router is not called.
- A handle absent from the table, an out-of-range index, `items` on a `text` group, a quota over budget, a malformed directive, and `abstain` with a non-empty selection each refuse the whole decision by name; no part of a refused decision is applied.
- A decision valid against the instantiated schema but over the per-call budget is refused by the Rust check — on total selected items, on the sub-items selected across any one group's selections summed against `max_subitems_per_group`, even where each selected item's own sub-item list is within it, or on directives.
- The table is unreachable after the call returns: no store, cache or log line carries it (grep-able and tested).
- The capability advertisement carries a `RouterIdentity` — `provider_id`, `model_id`, `model_version`, `contract_digest` — and no profile key or consumer identifier; a change to the prompt skeleton, the schema template or the validator moves the `contract_digest` and leaves the router *not yet ablated* on every surface.
- `RouterCapabilities` carries `max_input_tokens` and `supports_grammar_constrained_json` and no profile key; an envelope over `max_input_tokens` is trimmed retrieval candidates first, and a host-named group that alone exceeds it, or trimming that empties the ranked candidate group, drops the route before the router is called — the un-routed authorized pack with `route_degrade: envelope_over_budget`, hard-part parity and no router output.
- A record the caller may not see gets no handle and its absence is not disclosed by count or error.
- Every validator refusal maps to exactly one `route_degrade` reason.
- These rows appear in the acceptance matrix of `2026-12-02-consumption-acceptance-and-evaluation.md` with this record as owner, at position post-gate.

## Risks

- **A per-call schema instance costs a grammar compilation per call** on providers that compile constraints. Mitigation: the template compiles once; an instance differs only in enum values and bounds, and `supports_grammar_constrained_json` lets a host decline the instance.
- **Host-named groups mean two hosts can mean different things by one prefix.** Kept: the kernel interprets no key; the lens carries the meaning as text.
- **Refusing the whole decision on one bad handle wastes a mostly good route.** Kept: a retry is the host's trigger policy's decision; a salvage is a partial success with no flag for it.
- **Vitals keys are consumer-chosen and the kernel must never read them.** Mitigation: the anti-corruption grep covers the kernel crates, and the envelope treats the list as opaque pairs.
- **The input disagreements this record resolves** — field names, the sub-item cap, abstention spelling, the `L*` collision, where hints travel — are resolved by rule here; a later reconciliation of the two inputs into one source does not change this record without a revision.
