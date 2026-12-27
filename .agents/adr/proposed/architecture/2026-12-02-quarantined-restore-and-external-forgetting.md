# ADR: Forgetting is written to a list the backup cannot carry, and a restore stays quarantined until the list is replayed and the owner unseals it

Status: proposed — evidence-gated post-`v0.3`; forgetting today is a marker inside the store, no external list exists, and no restore is quarantined
Date: 2026-12-02
Scope: The two records of every forget — the in-store marker and the external forgetting list; what the list holds and what fresh means; tombstone replay against a restored store; the fail-closed `QUARANTINED_RESTORE` state and its explicit unseal; the relationship to backup and cloud copies
Related: `2026-12-02-generic-core-and-consumer-boundary.md`, `2026-12-02-zero-mod-core-kernel-boundary.md`, `2026-12-02-production-hardening-and-data-control.md`, `2026-12-02-egress-policy-and-late-result-revocation.md`, `2026-12-02-read-path-supersession-and-revocation.md`, `2026-12-02-stage-1-paired-benchmark-and-stop-or-go-gate.md` (rejected), `2026-12-02-gated-knowledge-lifecycle-after-s5.md` (rejected), `2026-12-02-mind-frame-deterministic-assembly.md`, `2026-12-02-mindframe-consumption-and-delivery-contract.md`, `2026-12-02-batch-production-and-capability-degrade.md`, `2026-12-02-end-to-end-knowledge-lifecycle.md`, `2026-12-02-consumption-acceptance-and-evaluation.md` (rejected), `2026-11-21-knowledge-lifecycle.md`, `2026-11-27-per-document-versioning.md`, `2026-11-27-machine-owned-knowledge-writes.md`, `2026-11-27-bare-git-knowledge-store.md`

## Problem

The delivered store forgets by marker, never by delete. A memory record carries `tombstone_json`, a Fact is retired by `superseded_by`, a document dies by a tombstone version, and storage grows monotonically (`2026-11-21-knowledge-lifecycle.md`, `2026-11-27-per-document-versioning.md`). A backup taken before a forget therefore contains the forgotten content, and a restore from it brings the content back with no trace that it was ever withdrawn.

The lifecycle spec's shared-scope rehearsal proves that a closed-store copy reopens with revisions, anchors, markers and bytes unchanged. That is exactly the hazard: the restore is faithful, and faithfulness is resurrection.

A plain backup restore drill proves the restore mechanics work; it does not prove that a restore is safe.

The earlier design names the answer — forgetting is also written to a host-level external list the backup does not carry, and a restore is quarantined until the list is verified and replayed — and the revised draft places both in Phase 1B. Nothing tracked says what the list holds, what fresh means, or who unseals.

## Proposal

**Two records of every forget, the list first.** Forgetting an item appends a *forget intent* to the external list — before the store's marker is written — and, once the marker commits, a *commit record* under the same `tombstone_id`. The marker inside the store is the family's own, delivered or proposed (`2026-12-02-read-path-supersession-and-revocation.md`). One without the other is not a forget; an intent without a commit record is a forget the owner declared and the store may not yet have applied.

**The external forgetting list.** A host-level record outside the main store and outside its backups, and the **authority on whether a forget happened**: the store's marker is the store's copy of that decision, never its only witness. The list is append-only and never pruned. One entry per phase of a forget: `tombstone_id`, the item's identity (`collection` and `entry_id`, or the memory record id), the family, the phase — `INTENT` or `COMMITTED` — the forget instant, the store marker's revision once committed, and the receipt of the external cloud copy's deletion or retention state. The protocol is write-ahead: the `INTENT` entry is durably appended before the local marker write begins; the marker then commits; the `COMMITTED` entry follows. A crash is reconciled by the sweep in whichever direction it finds — an intent with no marker gets its marker completed, a marker with no commit record gets its record appended. The one case no sweep can reconcile, the original store lost and a pre-forget backup restored, is the case the intent entry already covers: the forget was declared before the marker existed, so it survives outside both the backup and the store.

**What fresh means.** The list carries a monotonic `last_tombstone_seq`. A list is fresh for a restored store when its `last_tombstone_seq` is at least the highest tombstone the store's own markers reference and the recovery owner's current list shows no gap — in practice, when the list is at least as new as the newest forget the host knows of. A list older than the backup is stale by construction.

**Tombstone replay.** On restore, before any external read or write, every entry in the list is replayed against the restored store — `COMMITTED` entries and bare `INTENT` entries alike, because an intent is the owner's declared forget: the marker is applied where the backup lacks it, idempotently, in `tombstone_id` order. Replay never deletes a row; it writes markers, as the lifecycle record requires. The result per entry — applied, applied from intent, already present, refused — is recorded in a replay report.

**Fail-closed `QUARANTINED_RESTORE`.** A restored instance enters quarantine: every external read and write, every verdict and every background recompute is frozen. `assemble_mind_frame` refuses by name for every Mind in the instance (`2026-12-02-mindframe-consumption-and-delivery-contract.md`), the consumer's action guard refuses every action (`2026-12-02-production-hardening-and-data-control.md`), and no batch producer may write. Quarantine is per instance, because a restore is per instance.

**Explicit unseal.** The instance leaves quarantine only when all four hold: the list is verified complete and fresh; every entry has been replayed; every `INTENT` entry without a `COMMITTED` record is resolved explicitly by the recovery owner — confirmed as a forget, or withdrawn with a recorded reason once the original store was shown never to have committed it — so that no known intent is left unresolved; and the recovery owner explicitly unseals, by name, with the replay report attached. A missing, unreadable or stale list keeps the quarantine and exposes the blocking reason. Nothing reopens on a timer.

**Backup and restore.** A plain backup restore proves the restore mechanics on a fresh host (every read, version and history identical) and asserts nothing about quarantine. Quarantine is a separate drill in three steps: before unseal every external read, write, verdict and assembly is refused by name; an authorized internal replay inspection compares the post-replay state to the expected restored state (the backup plus the replayed markers); after unseal the permitted reads answer with every forgotten item absent. A backup never carries the list; the list is checked against the backup precisely because it is not in it.

**Cloud copies.** The entry's receipt records whether an external copy — a provider cache, a shared rich prefix, an export — was deleted or retained. A retained copy is named in the replay report so the owner can decide before unseal; the kernel cannot delete what it does not hold, and it says so rather than implying otherwise.

**Current scope: deferred post-`v0.3`.** No external list and no restore quarantine exist in `v0.3`. Earlier drafts deferred this outside the fixture-loaded Stage 1 flow (`2026-12-02-batch-production-and-capability-degrade.md`, `2026-12-02-stage-1-paired-benchmark-and-stop-or-go-gate.md` (rejected)); quarantine remains evidence-gated post-`v0.3` work.

## Alternatives considered

- **Forget by deleting rows.** Simplest forgetting. Rejected: the lifecycle record forbids it and the history is the evidence — and a delete sits in the backup's past anyway.
- **A backup that carries the list.** Self-contained restores. Rejected: the list must be independent of the backup it is checked against, or a restore resurrects what that backup never knew was forgotten.
- **Restore without quarantine.** Faster recovery. Rejected: resurrection of forgotten items is the failure the quarantine state exists to prevent.
- **Unseal on a timer, or on replay completion alone.** Automatic. Rejected: the owner unseals explicitly; a replayed list can still be stale, and only the owner holds the current one.
- **Quarantine per Mind.** Smaller blast radius. Rejected: a restore is instance-wide; a per-Mind quarantine would let a restored Mind serve while the rest of its tenant's store is unverified.
- **Trust that the backup is newer than every forget.** Assume order. Rejected: unverifiable from inside the backup, which is the only thing a restore has.
- **Rely on the cloud provider's deletion as the forget.** One place. Rejected: the local store still holds the content and a restore re-exposes it.
- **Conflate a plain backup restore drill with quarantine.** One restore test. Rejected: a plain backup restore proves the restore mechanics independently; quarantine is a state around restore that needs the post-`v0.3` external forgetting list (historical note: earlier drafts tied the plain drill to `2026-12-02-gated-knowledge-lifecycle-after-s5.md` (rejected)).
- **Prune the list once entries age.** Bounded size. Rejected: an old backup restored years later needs every entry; the list is small and append-only.
- **Write the list entry only after the marker.** Marker first. Rejected: a crash between the two with the original store lost leaves neither surviving authority — a pre-forget backup, or a list without the entry — knowing of the forget, and the restore resurrects the content; the write-ahead intent is the rule.
- **A kernel-side forget that also purges derived views and Mod state.** One operation. Rejected: the derived side is the invalidation marker of the hardening record and the Mod lifecycle record; a purge is a delete by another name.

## Acceptance criteria

- A forget writes its intent, its marker and its commit record; a crash in either window is reconciled by the sweep with no forgotten item left unlisted and no intent left unresolved without an owner's decision.
- A restored instance with a complete, fresh list, a full replay and no unresolved intent leaves quarantine only on the owner's explicit unseal, with the replay report attached.
- A restored instance with a missing, unreadable or stale list stays quarantined, refuses every external read, write, verdict and assembly by name, and names the blocking reason.
- Replay is idempotent: replaying the same list twice leaves the same markers.
- Replay never deletes a row; storage grows monotonically through a replay.
- A plain backup restore outside quarantine asserts identical reads independently; a quarantined instance answers no served read before unseal.
- The lost-original-store case: a pre-forget backup is restored after the original store is lost; every intent in the list is replayed, the forgotten items are absent, and unseal is refused while any intent lacks a commit record or an explicit resolution.
- Internal replay inspection: the post-replay state equals the backup plus the replayed markers, and the permitted reads after unseal answer with the forgotten items absent.
- A retained cloud copy is named in the replay report.
- These criteria are evidence-gated post-`v0.3` and carry no dependency on the rejected Stage 1, Branch A/B, or acceptance-matrix records.

## Risks

- **The list is a second record of what was forgotten.** Mitigation: its commit records are derived from the markers by the sweep and never edited by hand, and its intents are the owner's declared decisions. The list is the authority on whether a forget happened and on what a backup cannot carry; the marker is the store's copy.
- **A crash after the intent and before the marker leaves a bare intent until the sweep completes the marker.** Stated: a restore in that window replays the intent as a forget — fail-closed in the owner's direction — and the sweep runs on restore and on a schedule.
- **Freshness depends on the owner's current list.** Kept: a restored instance cannot verify itself; the reference has to be outside what was restored.
- **Quarantine can hold an instance closed for a long time.** Kept: fail-closed is the choice; the blocking reason is exposed so the owner can act, and nothing reopens on a timer.
- **A retained cloud copy survives a correct local forget.** Stated: the kernel names it in the replay report; deletion of a copy it does not hold is the owner's or the provider's, and the record does not pretend otherwise.
