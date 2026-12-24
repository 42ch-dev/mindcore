# ADR: Adopt the SPOKE 0.20 serving cohort on the existing history, anchor and policy seams

Status: implemented — 0.20 makes `HistoryPort` list/diff required and changes the snapshot, anchor and cognition types, so staying on 0.19 would freeze an advertised capability behind an unsupported dependency line
Date: 2026-12-05
Class: architecture
Related: `2026-11-24-spoke-minor-range.md`, `2026-11-24-stored-wire-compatibility.md`, `2026-11-21-spoke-017-serving-cohort.md`

## Problem

The SPOKE minor cohort (declared in `Cargo.toml`, resolved in `Cargo.lock`) turns two `HistoryPort` methods that the prior SPOKE minor left optional into required trait items, and it changes the types that cross the stored boundary: `RevisionSnapshot` carries `StoredTimestamp` and presence-sensitive `modules`, `SourceAnchor` gains `source_snapshot` and `span_digest`, cognition records carry lineage signatures, `validate_mind_state` takes a slot inventory, and `ConnectResponderOptions` requires an `assemble_view_policy`. Mindcore advertises `spoke-history`, so the workspace could not compile against 0.20 without implementing list and diff, and could not refuse the move without pinning every downstream consumer to the 0.19 line. Each changed type also reaches stored rows written by 0.19-shaped code, whose bytes this repository has promised to replay unchanged.

## Decision

The three spoke crates move together to the new SPOKE minor line (declared as a minor range in `Cargo.toml`, locked in `Cargo.lock`) and Mindcore takes its pre-1.0 minor bump (`[workspace.package] version` in `Cargo.toml`). The upgrade is compatibility-only: every 0.20 requirement is met on a seam that already exists, and no optional 0.20 capability is adopted.

- **`HistoryPort` list and diff.** `MindHistoryPort` delegates `list_history_revisions` and `diff_history_revisions` under the same `KNOWLEDGE_READ` grant as snapshot replay, and `RoutedKnowledgeStore` serves both from the entry revision chain: the list pages `history_floor_revision..=live` ascending with SPOKE's bound cursor, and the diff is `diff_json_values` over two replayed entry JSON values. There is no second history model and no new table.
- **`SourceAnchor` snapshot and digest.** `validate_anchor` admits `source_snapshot` (`revision` required, `system` optional, both non-empty) and `span_digest` (`algorithm = "sha256"`, 64 lowercase hex) as optional members and still rejects unknown keys. Stored 0.19 anchors, which carry neither member, decode and re-encode byte-identically.
- **`StoredTimestamp` replay.** A snapshot is the stored JSON with the requested revision substituted; stored `created_at` / `updated_at` spellings and member presence are never normalised through a typed `Timestamp`. A dedicated cognition append advances the live payload as raw JSON and writes only the members it owns, so the pre-append payload survives it.
- **`append_prior_shape = 3`.** When a pre-append payload had `modules` present but empty, adding cognition erases the only evidence that the member existed; the live row can no longer distinguish that case from absent `modules` (shape `1`). The append-only migration `0020_cognition_append_prior_shape.sql` therefore widens the CHECK to `(0,1,2,3)` and the append records the prior shape. Shape `3` also covers present `modules` without cognition when other namespace members exist; that presence remains observable, and replay removes only the appended cognition module while preserving every other member.
- **Cognition lineage signatures.** `project_cognition_records`, `CurrentViewPolicy::select` and `validate_mind_state` take the 0.20 `LineageCognitionRecord` and `KnownSlotInventory` arguments. The `*WithLineage` structs add only `Option` members with `serde(default)`, so plain stored records deserialize unchanged and re-serialize without the absent members; `validate_mind_state` is called with `None`, the 0.19 behaviour.
- **Connect `assemble_view_policy` wiring.** `ConnectResponderOptions` requires a policy. The daemon passes `mindcore_runtime::assemble_view_policy()`, which returns `mindcore-base`'s `LastCommitted` — the one policy that already derives the host's `read_cognition` answer — rather than duplicating selection logic or defaulting to `None`.

## Alternatives considered

- **Stay on the 0.19 line.** Rejected: it pins every consumer to a superseded dependency, and leaves the already-advertised `spoke-history` face without the methods the protocol will require.
- **Stop advertising `spoke-history` instead of implementing list and diff.** Rejected: it removes a capability peers already negotiate, and list/diff is served by the revision chain that replay already reads.
- **Hide the break behind a compatibility shim or a dual-version dependency.** Rejected: two spoke versions in one dependency graph give two copies of the same wire types, and a shim is a second implementation of the protocol to maintain.
- **Store a typed snapshot and re-encode it on replay.** Rejected: `KnowledgeEntry.modules` skips empty maps and `Timestamp` re-spells stored values, so replay of a 0.19 row would not reproduce its bytes.
- **Infer the pre-append `modules` presence instead of storing it.** Rejected: when no other module members remain, the live row cannot distinguish absent `modules` from a present-empty object after cognition is added, and no checkpoint exists across a dedicated append; that ambiguous case needs one stored bit.
- **Pass `assemble_view_policy: None`.** Rejected: a peer asking for the current cognition view would be refused while the same host's `read_cognition` answers it. The product policy costs nothing to wire and keeps one selection source.
- **Fold the remaining `I-000187` capabilities (knowledge view, hydration, narrative packs, assemble exclusion) into this upgrade.** Rejected: they are product capabilities with their own admission and disclosure decisions; a dependency bump is not the place to make them.

## Consequences

- **Breaking release.** Under the pre-1.0 rule the SPOKE minor bump makes the Mindcore workspace release a minor: `HistoryPort` implementors outside this workspace must add the two methods, and every workspace crate and the published crates move together (the Node binding is retired).
- **One new published migration.** `0020` joins the shipped set and is immutable from the first release that carries it. A database from the upgraded release that applied it is refused by the prior published release (`open` declines an unknown applied set), so a rollback to that prior release means restoring a pre-upgrade copy, not downgrading in place.
- **Replay stays byte-identical for rows written before the upgrade**, and for rows written after a dedicated append, at the cost of raw-JSON payload handling on the append path and a shape column that future append kinds must extend deliberately.
- **The wired policy is currently unreachable.** The host composes no baseline face and advertises neither `spoke-baseline` nor `spoke-cognition`, so served `assemble` is refused at the dispatch capability gate before any policy runs. The wiring is proven by compilation only; it takes effect when a baseline face is composed, and serving that face remains an open product decision.
- **Later minors keep costing the same.** `validate_anchor` rejects unknown keys, so each SPOKE minor that adds an anchor member needs a matching allowlist change before the line can move; the stored-wire regressions in `ir_roundtrip` and `knowledge_lifecycle` are the check that the move stayed compatible.
- **Advertised capabilities are unchanged.** No peer can negotiate a new capability from this release; optional 0.20 behaviour stays under `I-000187`.
