# ADR: Production hardening — the composite watermark cache, the Pre-Execution Guard, pinning and waivers, source freshness and reconnect, take-over and exit, pause learning — is Phase 1B and never a Stage 1 prerequisite
Status: proposed — evidence-gated post-`v0.3`; the delivered subset is recorded in the same-name implemented record, and unfinished hardening remains here
Date: 2026-12-02
Related: `2026-12-02-generic-core-and-consumer-boundary.md`, `2026-12-02-zero-mod-core-kernel-boundary.md`, `2026-12-02-host-profile-contract.md`, `2026-12-02-egress-policy-and-late-result-revocation.md`, `2026-12-02-quarantined-restore-and-external-forgetting.md`, `2026-12-02-stage-2-transfer-validation.md` (rejected), `2026-12-02-stage-1-paired-benchmark-and-stop-or-go-gate.md` (rejected), `2026-12-02-gated-knowledge-lifecycle-after-s5.md` (rejected), `2026-12-02-mind-frame-deterministic-assembly.md`, `2026-12-02-mindframe-consumption-and-delivery-contract.md`, `2026-12-02-hard-constraint-reserve-and-rule-overflow.md`, `2026-12-02-read-path-supersession-and-revocation.md`, `2026-12-02-knowledge-production-and-admission.md`, `2026-12-02-batch-production-and-capability-degrade.md`, `2026-12-02-mod-lifecycle-and-data-sovereignty.md`, `2026-12-02-end-to-end-knowledge-lifecycle.md`, `2026-12-02-consumption-acceptance-and-evaluation.md` (rejected), `2026-11-21-knowledge-lifecycle.md`, `2026-11-25-mind-is-one-memory-space.md`, `2026-11-28-create-outcome-uncertain-after-commit.md`

## Problem

The product direction draws one line and forbids crossing it. Phase 1A builds only what makes Stage 1 runnable; Phase 1B — the guard, pinning and waivers, the composite watermark cache, the full hardening set — is built only once Stage 1 shows a net increment. Its revision list names the earlier failure: hardening built before the premise was tested thickened a layer that might be cancelled.

The mechanisms live in the earlier design input — the composite watermark tuple and its cache key, the guard's live checks, the waiver tokens, the settlement id's one-reversal rule, the seventeen pilot journeys — and nowhere tracked. Recovered, not delivered. Without a record, three failures follow. A Phase 1A change "needs just one" of them and the line moves. The Stage 1 harness is asked to pass a Phase 1B gate. Or the Branch B plan rebuilds them from memory and loses the conditions that made each one safe.

The kernel boundary record lists the excluded items as a grep-able list and names no home for any of them; the gated lifecycle says they are "recorded by its own decisions". Egress and quarantine restore now have theirs; the rest — the guard, pinning, the cache, freshness, take-over and exit, pause, the pilot — had none.

## Proposal

The standing decision and implementation evidence for the delivered subset are in
`../../implemented/architecture/2026-12-02-production-hardening-and-data-control.md`. That record is authoritative for what runs now. This record retains only the unfinished proposal and acceptance below.

## Alternatives considered

- **Build the hardening before Stage 1**. Production-ready at the gate. Rejected: the direction's own revision — do not thicken a layer whose premise is unproven; it delays the experiment that decides whether the layer survives.
- **Let the guard into Arm 2 as a shared component.** Every arm gets it. Rejected: it is the state-machine advantage the benchmark exists to deny the treatment arm, and the `host_ext` red line records why.
- **The composite cache in Phase 1A, for latency.** Meet the 15 ms bound with headroom. Rejected: a revoked rule survives at a cache unless the tuple exists, and the tuple needs the Phase 1B revisions; U5 measures without it and the bound is stated without it.
- **Pin everything for a work order.** Perfect reproducibility. Rejected: authorization, tombstones, hard rules and egress are always live; a frozen grant would outlive its revocation, which invariant 3 forbids.
- **Waive inside the kernel.** One fewer host step. Rejected: the kernel never resolves an overflow and never waives; a waiver is a host decision with a host record.
- **A reusable waiver.** Fewer approvals. Rejected: `APPROVE_WAIVER_ONCE` and the basis hash exist so a changed artifact or rule demands re-review; a reusable waiver is an exception that outlives its basis.
- **Pause learning as a kernel switch.** One flag. Rejected: there is no kernel learning to pause; a kernel switch over learning would be the learning rule the production record refuses.
- **Backfill coverage as the autonomy gate.** Import done means ready. Rejected: orthogonal by design; coverage raises confidence, never permission.
- **Freeze the space as the per-Mind exit.** Reuse the delivered deactivation. Rejected: a frozen Mind is still readable by any granted caller and still re-reads live state; the exit must return that Mind to the base path while keeping its human-written assets.
- **A Mind-wide sync watermark.** One version per Mind. Rejected: the per-document-versioning record rejects a Mind-wide counter for writes, and a source that did not change would invalidate every other source's freshness.
- **A shadow bus for propagation.** Push to every stage. Rejected: undefined in every source; the pull-through-predicate rules meet the bound; defined out above.
- **A new kernel state for the correction lifecycle.** `PENDING`, `ACTIVE`, `EXPIRED` as stored states. Rejected: each maps onto the ordinary Memory lifecycle plus a term; a second state machine beside the candidate and the marker would drift from them.
- **A closed `provenance_json` key for the term.** Payload-owned and the smallest change. Rejected: the candidate predicate would rely on a value the submitted payload sets and clears, and the lifecycle rule forbids that for every marker; a term is a marker, and a payload-owned term is a bound the writer can undo.
- **An `expires_at` column on `memory_records`.** One table fewer. Rejected: most records carry no bound, so the column is null on nearly every row, and it puts a sparse bound on a published base table for nothing the keyed row does not give; the validity row leaves the base table's shape and its statement-count contracts untouched.
- **The Factory terminal ledger as a kernel table.** Rejected: a terminal state is an episode; the Memory boundary already admits it, and the settlement id is its idempotency key; a table the kernel reads at rank time would be the learning rule the production record refuses.
- **Carry the pin or a waiver as an `host_ext` key.** Audited anyway. Rejected: the allowlist is non-decision context by definition and the kernel refuses decision-bearing keys by name; a pin that must affect a frame is a host value enforced at the host seam, and smuggling it past the audit is the recorded failure.
- **Judge expiry on the caller's `now` alone.** One clock. Rejected: elapsed time is not a tuple member — `auth_seq` moves on an explicit permission change, not on time — so a caller presenting an old `now` would hit an entry whose authorization has expired; the cache reads a clock the caller cannot set.
- **Reuse the settlement id as every terminal event's idempotency key.** One key per round. Rejected: a reversal and the acceptance it reverses are different payloads; under one key the reversal is a rejected duplicate, and the reversal applies once only when it has its own replay-safe identity — settlement id, round, event kind and payload digest.
- **Let each reversal kind decide on its own.** One decision per event kind. Rejected: a revoke and a rollback racing on one settlement could each decide it had reversed — reversing twice, or neither consistently; the decision belongs to the settlement and is taken once by compare-and-set, and the event kinds only contend for it.
- **Let journey 15 depend on the Phase 2 preview-then-recompute.** One correction flow. Rejected: the pilot gates autonomy level 2 in Phase 1B and must run on the mechanisms Phase 1B has; the optional Phase 2 engine is not a dependency of autonomy.

## Acceptance criteria

- A cache hit is impossible after a revocation, a tombstone or a permission change, because a tuple member moved; a hit requires the presented `now` and the cache layer's own wall-clock reading both before `min_expiry_ts`, and a presented old `now` with the authoritative time past it misses; a call with a different `now`, `B_total`, query or host-state revision is never served from the entry, a replayed watermark never touches the cache, and the frame a hit serves is byte-identical to the pure path's for the same inputs; a revoked principal's cached frame is never served.
- A retracted source masks its derived items on the next read and in every in-flight order, before any recompute; a derived item with another live source is kept with an updated basis.
- An order on a Mind deactivated between frame and execution loses autonomy at the guard; the stale online result is rejected.
- An approval whose basis hash changed is void; the same `escalation_token` resumes exactly once across a restart and a concurrent click; a waiver for a rule not marked `rule.waivable` is refused.
- A source past its freshness threshold degrades to level 1 and names its orders; reconnect catches up idempotently and shows the diff.
- A paused Mind keeps running under its existing live rules at its current autonomy level.
- A revoke and a rollback racing on one settlement round reverse it exactly once through the one compare-and-set, the loser being recorded as reversing nothing, and a duplicate of either is rejected by its key; a reversal arriving before its acceptance is held, not applied; a retried acceptance inside one round reuses its settlement under the grant key `(workorder_id, artifact_sha, acceptance_round)`, and two rounds of one artifact never share a grant key or a settlement id; a re-opened artifact settles under the next round, a new grant key and a new settlement id, no event of the old round replays into the new one and no reversal of the old round reverses it; a cancellation closes its round and reinforces nothing.
- A correction past its term is excluded from the frame by the predicate; inside it, it rides `M_delta`; revoked, it carries the ordinary marker; a validity row never sets `CONFLICT_PENDING`, and a superseded chain with no live end suppresses its record.
- A Mind exited by its feature flag serves through the base path with its human-adopted assets intact and its derived state disabled.
- The pilot's seventeen journeys pass before autonomy level 2 opens on a real work order, once the owner confirms the list; journey 15 passes on the Phase 1B manual preview and correction with no Phase 2 engine loaded.
- No pin, waiver or egress value appears in `host_ext`: the audit log carries only `correlation_id` and `timestamp`, and a frame acted on after its pin moved is refused at the host seam.
- These criteria are evidence-gated post-`v0.3` and carry no dependency on the rejected Stage 1 or acceptance-matrix records.

## Risks

- **A Phase 1A need will appear to require one of these.** Mitigation: the rule comes first; such a need is a reported blocker, and the pre-registration is frozen by digest before any Phase 1A commit so the scope cannot drift silently.
- **Recovered input may be wrong or stale.** Stated: every mechanism names its source; the Phase 1B plan re-derives each against the then-current substrate before building.
- **The validity record is a new table in an appended migration.** Mitigation: it is optional and sparse — a record with no row is unbounded — and it is read only inside the candidate predicate, one keyed row per candidate.
- **The composite cache reintroduces the cache-revocation hazard.** Mitigation: the tuple carries `auth_seq`, `tombstone_seq` and `invalidation_rev`, and "a hit is impossible after a revocation" is an acceptance row.
- **The pilot list is recovered, not confirmed.** Mitigation: it is a scope candidate pending owner confirmation; the count is the plan's.
- **Two records share the Factory column.** Mitigation: the generic-core record owns the core-facing mapping table, the Profile record owns this consumer's values and policy over it, this record owns every mechanism and the gate side, and each cites the others by name.
