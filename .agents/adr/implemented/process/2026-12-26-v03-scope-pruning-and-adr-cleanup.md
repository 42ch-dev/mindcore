# ADR: Prune proposed ADR backlog to match the core closed-loop runtime scope

Status: implemented — Owner scope pruning keeps the ADR corpus aligned with shipped runtime behavior and genuine deferred work
Date: 2026-12-26

## Problem

Twenty-nine records accumulated under `.agents/adr/proposed/`, mixing three distinct populations:

- Speculative Active Recall Router, trajectory-flywheel, delta-sensor, Stage 1 Stop-or-Go gate ceremony, and Stage 2 transfer-validation proposals that are frozen outside the core closed-loop runtime direction.
- Sixteen partial-promotion `proposed/` twin files whose same-name `implemented/` records already own the shipped behavior, leaving only frozen ceremony, Router, Mod, long-context, or transfer criteria in `proposed/`.
- Seven genuine deferred records covering Phase 1B compliance and hardening, hybrid retrieval and layered-retrieval follow-ons, SPOKE protocol gaps, and MindFrame consumption readiness.

Leaving all twenty-nine in `proposed/` obscures what is genuinely open work versus what has already shipped or been frozen out of scope.

## Decision

Mindcore prunes `.agents/adr/proposed/` strictly using the three existing lifecycle buckets (`proposed/`, `implemented/`, `rejected/`) defined in `.agents/adr/README.md`, with no fourth status:

- **Six pure-proposed frozen records move to `.agents/adr/rejected/<class>/`**, preserving their original filenames, dates, and proposed bodies, with `Status:` rewritten to `rejected — 2026-12-26 Owner scope pruning (...)`.
- **Sixteen partial-promotion `proposed/` twins are deleted.** Their same-name `implemented/` records remain the sole authoritative records for the shipped decisions.
- **Seven genuine deferred records stay under `.agents/adr/proposed/`** until evidence justifies promoting or rejecting them.

### Disposition of all 29 `proposed/` ADRs

| # | Original file | Fate | Rationale |
| --- | --- | --- | --- |
| 1 | `architecture/2026-12-02-routing-trajectory-data-sovereignty.md` | rejected | Moved to `rejected/architecture/`; Active Recall Router and trajectory flywheel frozen. |
| 2 | `architecture/2026-12-02-write-path-delta-sensor.md` | rejected | Moved to `rejected/architecture/`; speculative delta sensor write channel frozen. |
| 3 | `process/2026-12-02-consumption-acceptance-and-evaluation.md` | rejected | Moved to `rejected/process/`; heavy Stage 1 Stop-or-Go ceremony and master matrix frozen. |
| 4 | `process/2026-12-02-gated-knowledge-lifecycle-after-s5.md` | rejected | Moved to `rejected/process/`; heavy Stage 1 Stop-or-Go gating of S6–S12 frozen. |
| 5 | `process/2026-12-02-stage-1-paired-benchmark-and-stop-or-go-gate.md` | rejected | Moved to `rejected/process/`; heavy Stage 1 paired four-arm Stop-or-Go gate frozen. |
| 6 | `process/2026-12-02-stage-2-transfer-validation.md` | rejected | Moved to `rejected/process/`; speculative Game/Narrative transfer slices frozen. |
| 7 | `architecture/2026-12-02-active-recall-router-capability.md` | proposed twin deleted — implemented record stands | Same-name `implemented/` record owns shipped behavior; remaining criteria are frozen Router/Stage 1 work. |
| 8 | `architecture/2026-12-02-batch-production-and-capability-degrade.md` | proposed twin deleted — implemented record stands | Same-name `implemented/` record owns shipped behavior; remaining criteria are frozen ceremony/long-context work. |
| 9 | `architecture/2026-12-02-end-to-end-knowledge-lifecycle.md` | proposed twin deleted — implemented record stands | Same-name `implemented/` record owns shipped behavior; remaining criteria are frozen Stage 1/transfer work. |
| 10 | `architecture/2026-12-02-generic-core-and-consumer-boundary.md` | proposed twin deleted — implemented record stands | Same-name `implemented/` record owns shipped behavior; remaining criteria are frozen transfer/boundary ceremony. |
| 11 | `architecture/2026-12-02-hard-constraint-reserve-and-rule-overflow.md` | proposed twin deleted — implemented record stands | Same-name `implemented/` record owns shipped behavior; remaining criteria are frozen Stage 1/long-context work. |
| 12 | `architecture/2026-12-02-host-profile-contract.md` | proposed twin deleted — implemented record stands | Same-name `implemented/` record owns shipped behavior; remaining criteria are frozen Mod/transfer work. |
| 13 | `architecture/2026-12-02-knowledge-production-and-admission.md` | proposed twin deleted — implemented record stands | Same-name `implemented/` record owns shipped behavior; remaining criteria are frozen Stage 1/ceremony work. |
| 14 | `architecture/2026-12-02-mod-lifecycle-and-data-sovereignty.md` | proposed twin deleted — implemented record stands | Same-name `implemented/` record owns shipped behavior; remaining criteria are frozen Mod/transfer work. |
| 15 | `architecture/2026-12-02-provenance-anchors-across-kmc.md` | proposed twin deleted — implemented record stands | Same-name `implemented/` record owns shipped behavior; remaining criteria are frozen ceremony/transfer work. |
| 16 | `architecture/2026-12-02-read-path-supersession-and-revocation.md` | proposed twin deleted — implemented record stands | Same-name `implemented/` record owns shipped behavior; remaining criteria are frozen Stage 1/long-context work. |
| 17 | `architecture/2026-12-02-recall-envelope-short-id-validation.md` | proposed twin deleted — implemented record stands | Same-name `implemented/` record owns shipped behavior; remaining criteria are frozen Router work. |
| 18 | `architecture/2026-12-02-zero-mod-core-kernel-boundary.md` | proposed twin deleted — implemented record stands | Same-name `implemented/` record owns shipped behavior; remaining criteria are frozen Mod/Stage 1 work. |
| 19 | `feature/2026-12-02-dual-speed-recall-orchestration.md` | proposed twin deleted — implemented record stands | Same-name `implemented/` record owns shipped behavior; remaining criteria are frozen Router work. |
| 20 | `feature/2026-12-02-mind-frame-deterministic-assembly.md` | proposed twin deleted — implemented record stands | Same-name `implemented/` record owns shipped behavior; remaining criteria are frozen Stage 1/long-context work. |
| 21 | `feature/2026-12-02-soft-procedure-slot.md` | proposed twin deleted — implemented record stands | Same-name `implemented/` record owns shipped behavior; remaining criteria are frozen Mod/ceremony work. |
| 22 | `process/2026-12-02-router-model-selection-and-benchmark-program.md` | proposed twin deleted — implemented record stands | Same-name `implemented/` record owns shipped behavior; remaining criteria are frozen Router benchmark work. |
| 23 | `architecture/2026-12-02-egress-policy-and-late-result-revocation.md` | retained proposed | Phase 1B compliance — evidence-gated post-v0.3. |
| 24 | `architecture/2026-12-02-quarantined-restore-and-external-forgetting.md` | retained proposed | Phase 1B compliance — evidence-gated post-v0.3. |
| 25 | `architecture/2026-12-02-production-hardening-and-data-control.md` | retained proposed | Phase 1B hardening — evidence-gated post-v0.3. |
| 26 | `architecture/2026-11-27-hybrid-knowledge-index-strategy.md` | retained proposed | Genuine deferred retrieval criteria: shared-doc `document_ref`, vector and lexical section search, L0/L1 ranking. |
| 27 | `architecture/2026-11-27-spoke-knowledge-protocol-gaps.md` | retained proposed | Raw-metadata admin-read isolation and upstream SPOKE standardization proposal. |
| 28 | `feature/2026-11-27-layered-knowledge-retrieval.md` | retained proposed | L0 document-level ranking and cross-process L0/L1 byte equality remain open. |
| 29 | `feature/2026-12-02-mindframe-consumption-and-delivery-contract.md` | retained proposed | Phase 1B memory-term predicate and lexical-only readiness flag without `Embedder`. |

### Known out-of-scope cross-references

This cleanup leaves two paths outside its scope untouched:

- `.agents/specs/testing/eval-contract.md` cites `.agents/adr/proposed/process/2026-12-02-gated-knowledge-lifecycle-after-s5.md`, which now lives at `.agents/adr/rejected/process/2026-12-02-gated-knowledge-lifecycle-after-s5.md`. Update that spec link in a separate spec commit.
- `.agents/adr/implemented/architecture/2026-12-06-spoke-standardisation-cohort.md` cites `.agents/adr/proposed/architecture/2026-11-27-spoke-knowledge-protocol-gaps.md`, which remains in `proposed/` and stays valid.

## Alternatives considered

- **Leave all 29 files in `proposed/`.** Rejected: hides real deferred work (Phase 1B compliance, retrieval quality, SPOKE protocol gaps) behind frozen Router/Stage 1/transfer ceremony and duplicates already-shipped `implemented/` records.
- **Introduce a fourth `frozen/` bucket.** Rejected: violates `.agents/adr/README.md`, which permits only `proposed/`, `implemented/`, `rejected/`, and `archived/`.
- **Delete the six pure-proposed frozen records outright.** Rejected: moving them to `rejected/` preserves historical context for why those directions were pruned while removing them from active consideration.
- **Delete the seven genuinely open records.** Rejected: those records track real unshipped compliance, hardening, retrieval, and protocol-gap criteria that remain evidence-gated.

## Consequences

- `.agents/adr/proposed/` drops from 29 records to 7 genuinely open records.
- The 16 same-name `implemented/` records stand as the sole authority for shipped behavior without competing `proposed/` twins.
- The 6 frozen proposals remain discoverable under `.agents/adr/rejected/` with explicit 2026-12-26 scope-pruning status headers.
- Reopening any rejected direction requires a new ADR or explicit lifecycle decision backed by fresh evidence.
- `.agents/specs/testing/eval-contract.md` carries a stale path to `2026-12-02-gated-knowledge-lifecycle-after-s5.md` until a follow-up spec edit updates it to `rejected/process/`.
