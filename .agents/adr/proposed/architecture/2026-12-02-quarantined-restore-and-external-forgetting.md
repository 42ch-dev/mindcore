# ADR: Forgetting is written to a list the backup cannot carry, and a restore stays quarantined until the list is replayed and the owner unseals it

Status: proposed — forgetting today is a marker inside the store, no external list exists, no restore is quarantined, and the mechanism is recovered from earlier design input that 2.1.1 places in Phase 1B; it is Branch B work and never a Stage 1 prerequisite
Date: 2026-12-02
Scope: The two records of every forget — the in-store marker and the external forgetting list; what the list holds and what fresh means; tombstone replay against a restored store; the fail-closed `QUARANTINED_RESTORE` state and its explicit unseal; the relationship to backup, the S12 restore drill and cloud copies; and why Stage 1 needs none of it
Related: `2026-12-02-generic-core-and-consumer-boundary.md`, `2026-12-02-zero-mod-core-kernel-boundary.md`, `2026-12-02-production-hardening-and-data-control.md`, `2026-12-02-egress-policy-and-late-result-revocation.md`, `2026-12-02-read-path-supersession-and-revocation.md`, `2026-12-02-stage-1-paired-benchmark-and-stop-or-go-gate.md`, `2026-12-02-gated-knowledge-lifecycle-after-s5.md`, `2026-12-02-mind-frame-deterministic-assembly.md`, `2026-12-02-mindframe-consumption-and-delivery-contract.md`, `2026-12-02-batch-production-and-capability-degrade.md`, `2026-12-02-end-to-end-knowledge-lifecycle.md`, `2026-12-02-consumption-acceptance-and-evaluation.md`, `2026-11-21-knowledge-lifecycle.md`, `2026-11-27-per-document-versioning.md`, `2026-11-27-machine-owned-knowledge-writes.md`, `2026-11-27-bare-git-knowledge-store.md`

## Problem

The delivered store forgets by marker, never by delete. A memory record carries `tombstone_json`, a Fact is retired by `superseded_by`, a document dies by a tombstone version, and storage grows monotonically (`2026-11-21-knowledge-lifecycle.md`, `2026-11-27-per-document-versioning.md`). A backup taken before a forget therefore contains the forgotten content, and a restore from it brings the content back with no trace that it was ever withdrawn.

The lifecycle spec's shared-scope rehearsal proves that a closed-store copy reopens with revisions, anchors, markers and bytes unchanged. That is exactly the hazard: the restore is faithful, and faithfulness is resurrection.

S12's restore drill is a plain backup restore (`2026-12-02-gated-knowledge-lifecycle-after-s5.md`). It proves the restore works; it does not prove that a restore is safe.

The earlier design names the answer — forgetting is also written to a host-level external list the backup does not carry, and a restore is quarantined until the list is verified and replayed — and 2.1.1 places both in Phase 1B. Nothing tracked says what the list holds, what fresh means, or who unseals.

## Proposal

**Two records of every forget.** Forgetting an item writes the marker inside the store — the family's own, delivered or proposed (`2026-12-02-read-path-supersession-and-revocation.md`) — and one entry in the external forgetting list. One without the other is not a forget.

**The external forgetting list.** A host-level record outside the main store and outside its backups. One entry per forgotten item: `tombstone_id`, the item's identity (`collection` and `entry_id`, or the memory record id), the family, the forget instant, and the receipt of the external cloud copy's deletion or retention state. The list is append-only and never pruned. Its entry is written on the forget's own transaction boundary, after the marker commits; a crash between the two is reconciled by the sweep, which compares markers to entries and completes the missing half.

**What fresh means.** The list carries a monotonic `last_tombstone_seq`. A list is fresh for a restored store when its `last_tombstone_seq` is at least the highest tombstone the store's own markers reference and the recovery owner's current list shows no gap — in practice, when the list is at least as new as the newest forget the host knows of. A list older than the backup is stale by construction.

**Tombstone replay.** On restore, before any external read or write, every entry in the list is replayed against the restored store: the marker is re-applied where the backup lacks it, idempotently, in `tombstone_id` order. Replay never deletes a row; it writes markers, as the lifecycle record requires. The result per entry — applied, already present, refused — is recorded in a replay report.

**Fail-closed `QUARANTINED_RESTORE`.** A restored instance enters quarantine: every external read and write, every verdict and every background recompute is frozen. `assemble_mind_frame` refuses by name for every Mind in the instance (`2026-12-02-mindframe-consumption-and-delivery-contract.md`), the consumer's action guard refuses every action (`2026-12-02-production-hardening-and-data-control.md`), and no batch producer may write. Quarantine is per instance, because a restore is per instance.

**Explicit unseal.** The instance leaves quarantine only when all three hold: the list is verified complete and fresh; every tombstone has been replayed; the recovery owner explicitly unseals, by name, with the replay report attached. A missing, unreadable or stale list keeps the quarantine and exposes the blocking reason. Nothing reopens on a timer.

**Backup and restore.** S12's drill stays a plain backup restore and proves the restore mechanics. The quarantine wraps it: the drill's "every read, version and history answer identical on a fresh host" is asserted inside quarantine, before unseal. A backup never carries the list; the list is checked against the backup precisely because it is not in it.

**Cloud copies.** The entry's receipt records whether an external copy — a provider cache, a shared rich prefix, an export — was deleted or retained. A retained copy is named in the replay report so the owner can decide before unseal; the kernel cannot delete what it does not hold, and it says so rather than implying otherwise.

**Phase 1A: nothing.** No external list and no quarantine. Stage 1 restores nothing; its asset set is produced by batch (`2026-12-02-batch-production-and-capability-degrade.md`) and compared by digest.

## Alternatives considered

- **Forget by deleting rows.** Simplest forgetting. Rejected: the lifecycle record forbids it and the history is the evidence — and a delete sits in the backup's past anyway.
- **A backup that carries the list.** Self-contained restores. Rejected: the list must be independent of the backup it is checked against, or a restore resurrects what that backup never knew was forgotten.
- **Restore without quarantine.** Faster recovery. Rejected: resurrection of forgotten items is the failure the quarantine state exists to prevent.
- **Unseal on a timer, or on replay completion alone.** Automatic. Rejected: the owner unseals explicitly; a replayed list can still be stale, and only the owner holds the current one.
- **Quarantine per Mind.** Smaller blast radius. Rejected: a restore is instance-wide; a per-Mind quarantine would let a restored Mind serve while the rest of its tenant's store is unverified.
- **Trust that the backup is newer than every forget.** Assume order. Rejected: unverifiable from inside the backup, which is the only thing a restore has.
- **Rely on the cloud provider's deletion as the forget.** One place. Rejected: the local store still holds the content and a restore re-exposes it.
- **Make the S12 drill the quarantine.** One restore test. Rejected: the gated lifecycle keeps S12 a plain restore; quarantine is a state around it and needs the Phase 1B list.
- **Prune the list once entries age.** Bounded size. Rejected: an old backup restored years later needs every entry; the list is small and append-only.
- **Write the list entry before the marker.** List first. Rejected: an entry for a marker that never committed would replay a forget that did not happen; the marker commits first, the entry follows, and the sweep reconciles the window.
- **A kernel-side forget that also purges derived views and Mod state.** One operation. Rejected: the derived side is the invalidation marker of the hardening record and the Mod lifecycle record; a purge is a delete by another name.

## Acceptance criteria

- A forget writes both the marker and the list entry; a crash between the two is reconciled by the sweep with no forgotten item left unlisted.
- A restored instance with a complete, fresh list and a full replay leaves quarantine only on the owner's explicit unseal, with the replay report attached.
- A restored instance with a missing, unreadable or stale list stays quarantined, refuses every external read, write, verdict and assembly by name, and names the blocking reason.
- Replay is idempotent: replaying the same list twice leaves the same markers.
- Replay never deletes a row; storage grows monotonically through a replay.
- The S12 drill's identical-reads criterion is asserted inside quarantine before unseal.
- A retained cloud copy is named in the replay report.
- Pre-gate: no external list and no quarantine state exist in the Phase 1A build (grep-able); no Stage 1 document names either as a prerequisite.
- These rows appear in the acceptance matrix of `2026-12-02-consumption-acceptance-and-evaluation.md` with this record as owner, at position Phase 1B.

## Risks

- **The list is a second record of what was forgotten.** Mitigation: it is derived from the markers by the sweep and never edited by hand; the marker stays the store's authority, and the list is what a backup cannot carry.
- **A crash between marker and entry leaves a forget unlisted until the sweep runs.** Stated: the window is one transaction; the sweep runs on restore and on a schedule.
- **Freshness depends on the owner's current list.** Kept: a restored instance cannot verify itself; the reference has to be outside what was restored.
- **Quarantine can hold an instance closed for a long time.** Kept: fail-closed is the choice; the blocking reason is exposed so the owner can act, and nothing reopens on a timer.
- **A retained cloud copy survives a correct local forget.** Stated: the kernel names it in the replay report; deletion of a copy it does not hold is the owner's or the provider's, and the record does not pretend otherwise.
