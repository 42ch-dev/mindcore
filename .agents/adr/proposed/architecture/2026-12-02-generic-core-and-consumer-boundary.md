# ADR: The core speaks no consumer's language — consumer-neutral Layer A and B primitives, an anti-corruption rule, and a second synthetic consumer that conforms without a core change
Status: proposed — the delivered subset is recorded in the same-name implemented record; unfinished acceptance remains here
Date: 2026-12-02
Related: `2026-12-02-zero-mod-core-kernel-boundary.md`, `2026-12-02-host-profile-contract.md`, `2026-12-02-knowledge-production-and-admission.md`, `2026-12-02-mindframe-consumption-and-delivery-contract.md`, `2026-12-02-mind-frame-deterministic-assembly.md`, `2026-12-02-hard-constraint-reserve-and-rule-overflow.md`, `2026-12-02-mod-lifecycle-and-data-sovereignty.md`, `2026-12-02-batch-production-and-capability-degrade.md`, `2026-12-02-egress-policy-and-late-result-revocation.md`, `2026-12-02-quarantined-restore-and-external-forgetting.md`, `2026-12-02-production-hardening-and-data-control.md`, `2026-12-02-stage-2-transfer-validation.md`, `2026-12-02-stage-1-paired-benchmark-and-stop-or-go-gate.md`, `2026-12-02-consumption-acceptance-and-evaluation.md`, `2026-11-25-create-default-grant-set.md`, `2026-11-25-three-delivery-forms.md`, `2026-12-02-active-recall-router-capability.md`, `2026-12-02-recall-envelope-short-id-validation.md`, `2026-12-02-routing-trajectory-data-sovereignty.md`, `2026-12-02-dual-speed-recall-orchestration.md`, `2026-12-02-action-oriented-evidence-rendering.md`

## Problem

The product is a generic mind core. The first consumer — the factory — is also the Stage 1 validation surface, which makes it the surface every Phase 1A record is written against. That is the risk: a core written in its first consumer's words is that consumer's product with a generic name. The product direction's own lineage records the failure — the first consumer's governance rules written into the universal layer, judged a fatal architectural deviation — and the answer was the three-layer split. The split moves *mechanisms* into Layer C. It does not fix the *vocabulary* Layers A and B speak.

The leak started at the edge: the initial Phase 1A draft of the assembly record named its `host_ext` allowlist's non-decision key `workorder_id`, and this record replaces it with `correlation_id`. The initial kernel boundary draft's exclusion list and disposition sentence named the first consumer's mechanisms; that record now cites the Profile and hardening records for them. None of these is a mechanism inside the core; each is a word, and a word in a signature or an allowlist is how a consumer's model enters a core.

Nothing defines the generic concepts a consumer maps onto — what the core calls an outcome, an approval, a settlement, an admission, a state update — so each Profile invents its own bridge, and the core grows a branch per consumer the first time two bridges disagree.

And the transfer claim has one kind of test: Stage 2A and 2B, both after the gate, both on real surfaces. Nothing cheap proves before then that a second consumer can compose the core without changing it.

## Proposal

The standing decision and implementation evidence for the delivered subset are in
`../../implemented/architecture/2026-12-02-generic-core-and-consumer-boundary.md`. That record is authoritative for what runs now. This record retains only the unfinished proposal and acceptance below.

## Alternatives considered

- **Let the first consumer's vocabulary stand, because it is the only consumer.** Pragmatic. Rejected: the product is a generic core by the owner's constraint; a core in one consumer's words is that consumer's product, and the cost of removing words grows with every record written in them.
- **Fix the leak by review alone.** No tooling. Rejected: a review misses an allowlist key — it already did; the banned-identifier grep is mechanical and runs with Track U.
- **Rename the words, keep the assumptions in core prose.** Cheaper. Rejected: a renamed assumption is still an assumption; the vocabulary table fixes what each generic word means so that a consumer maps onto it instead of the core mapping onto the consumer.
- **A `Consumer` trait the core calls.** Typed extension. Rejected: a trait the core invokes is a core branch per consumer; the extension points are operations and data, and the only callbacks are the declared seams.
- **A `HostProfile` contract interface in `mindcore-spi`.** The earlier design's layout. Rejected as a kernel trait: it would put every consumer's policy shape into the core's contract crate; the Profile stays host-side, and the recovered idea is kept only as the mapping table above.
- **A `DomainLensHeader { domain_id, routing_hints }` request field, a `profile_id` capability key or a LoRA key keyed on a profile (the router inputs).** Self-describing; version pinning by profile. Rejected: a consumer identifier the capability layer reads is a Profile switch by data — the same leak as the interface above; hints ride the lens seam and a provider is named by `RouterIdentity` (`2026-12-02-recall-envelope-short-id-validation.md`).
- **A consumer-to-generic registry in core data.** Lookups at runtime. Rejected: a registry is a core data model carrying consumer verbs, which is the leak in a table.
- **Allow `workorder_id` in the allowlist as "just a correlation key".** Already written. Rejected: the key's name is the consumer's model; `correlation_id` carries the same value and names no consumer.
- **Make the second consumer a real second surface before the gate.** Stronger evidence. Rejected: Stage 2A and 2B are after the gate by decision; a synthetic consumer proves the boundary now without thickening the layer under test.
- **Read the synthetic consumer's pass as transfer evidence.** Free claim. Rejected: composability is not utility — Track U's own lesson — and the transfer tests are the slices.
- **Ban the words `merge` and `rollback` mechanically.** Simpler grep. Rejected: both have delivered generic uses; their settlement-evidence sense is a review check with a named home.
- **Keep the first consumer's mechanisms in the core exclusion list by name.** Greppable. Rejected: the exclusion list names what the core must not contain in consumer-neutral terms, and the anti-corruption grep covers the verbs.

## Acceptance criteria

- The synthetic second consumer is composed from the extension points alone, and the kernel diff between the build without it and the build with it is empty.
- The synthetic consumer's run assembles a frame under its own `correlation_id`, writes each family singly and as a batch, supersedes and revokes, feeds an outcome back and reads it in a later `M_delta`, and disposes of a halt and a conflict without a core change.
- The synthetic consumer's result is reported as composability; no tracked text claims transfer before Stage 2A and Stage 2B run.
- The residual pre-gate criteria above appear in the acceptance matrix of `2026-12-02-consumption-acceptance-and-evaluation.md` with this record as owner. The router seam-signature row remains post-gate and is still owned by this proposed record; the implemented record's neutral signatures do not mark that gate row passed.

## Risks

- **A generic vocabulary can be too abstract to use.** Mitigation: each word names one primitive and the Profile mapping is concrete; a word no consumer maps onto is removed.
- **The banned list is the first consumer's.** Mitigation: a new consumer adds its verbs to the grep in the same change as its Profile record.
- **The synthetic consumer may pass while the core is still shaped by its first consumer in ways the test does not exercise.** Stated: it proves composability, not transfer; Stage 2A and 2B are the real tests and are not replaced.
- **Review must judge the settlement-evidence sense of two common words.** Mitigation: the sense is named, and the benchmark and Profile records are the only places it may appear.
- **Consumer-neutral wording reads as vaguer than the concrete first-consumer wording it replaces.** Kept: precision about a consumer belongs in that consumer's Profile record, where it is exact.
