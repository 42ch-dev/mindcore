---
kind: "autonomy"
sync_commit: "eecfbc9f7a5d57e50fdaa4d3d09e0cddf5b68c40"
covered_paths:
  - "CONTRIBUTING.md"
  - "docs/releasing.md"
  - "docs/semver.md"
---

# Autonomy Tiers & Revocation

## L0 — Mandatory stop (ask Owner first)

Stop and obtain explicit Owner approval before acting on any of the following:

- SemVer, wire-format, or public API breaking changes (`docs/semver.md`).
- SQLite migration or schema changes (`docs/storage-compatibility.md`).
- ACL model, isolation boundary, or default authorization/policy shifts.
- Upstream project or dependency modifications (propose concretely and defer to Owner).
- Release, merge, tag, or publish authorization — releases are cut only by dispatching `.github/workflows/new-release.yml`; stable releases remain owner-manual.
- Unresolved conflicts between principles (`principles.md`) or active precedents, or any guardrail/kill-criterion breach (`goals.md`).
- Autonomous judgment in any domain that lacks a calibrated close-call eval or measures `< 85%` agreement against Owner rulings.

## L1 — Opt-in reversible autonomy

An agent or automated policy may act without per-action Owner confirmation only when **all** criteria hold:

- Explicit Owner delegation exists for the action class and scope.
- The action is reversible (via rollback, revert, or compensating record) and stays strictly inside authorized scope boundaries.
- Unambiguous coverage exists in `principles.md` and active `precedents/` with zero conflicting `L0` triggers.
- A live read-only probe confirms preconditions before the change executes.
- Async Decision Log duty is satisfied for every autonomous action: cite the governing `P#` (and precedent slug if applicable), the probe result, the exact rollback command or procedure, and the calibration source.

## Single-override revocation ledger

A single Owner override of any `L1` autonomous action immediately demotes that action class back to `L0`. It stays at `L0` until a counter-example is recorded in `principles.md` (or a new precedent under `precedents/`), the owning eval is recalibrated, and the Owner re-delegates the class.

| Date | Class | Override | Status |
| --- | --- | --- | --- |
