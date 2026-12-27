# ADR: Mind Viewer evolves into a living workbench with hardened `agents-hub` diagnostics

Status: implemented — `apps/mind-viewer` supports cross-tab search, context preview, pure-SQLite candidate review, Knowledge retirement with version history, and sanitized `agents-hub` diagnostics
Date: 2026-12-27
Related: `2026-12-11-mind-viewer-native-consumer.md`, `2026-12-24-mind-viewer-agents-hub.md`, `2026-12-25-concurrent-sqlite-route-a-lite.md`, `2026-12-26-shared-sqlite-pure-review.md`, `2026-12-08-mind-access-as-an-nshm.md`

## Problem

`apps/mind-viewer` started as an import-and-read inspector (`2026-12-11-mind-viewer-native-consumer.md`). Users could import material and browse Memory, Knowledge, and Cognition, but they could not search across tabs, preview what context an agent receives, review pending candidates captured concurrently in `shared_sqlite` mode, or supersede and revoke Knowledge entries with prior-version history.

On the `agents-hub` integration side (`2026-12-24-mind-viewer-agents-hub.md`), raw discovery failure strings, unstructured turn errors, extended `tool_call_update` metadata, and `plan` frame text risked leaking local paths or internal harness state into UI surfaces or run-status bars.

## Decision

Mind Viewer operates as a living workbench over the single `"mindcore"` Native Shell specifier and hardens its `agents-hub` adapter without adding raw filesystem, process, or credential capabilities.

- **Always-visible bilingual search and context preview.** Search accepts English and Chinese queries across Memory, Knowledge, and Cognition with cross-tab counts. An in-flow toggleable `ContextPreview` panel calls `loadContextPreview`, combining `assembleMindFrame` (hard constraints) and `recallContext` (budgeted hits) without leaving the Mind view.
- **Pure-SQLite candidate review in `shared_sqlite`.** The pending candidate queue calls `loadPendingCandidates` (`listCandidates`) and `reviewCandidate`. Before opening a journal-less client for pure-SQLite review (`2026-12-26-shared-sqlite-pure-review.md`), the viewer drains active journaled borrowers so two handle configurations do not race in-process. When a write hits `READ_ONLY_SECONDARY`, the viewer re-reads `client.accessMode()` live so `"shared_sqlite"` does not collapse falsely to `"read_only"`.
- **Knowledge supersede and revoke drawer.** Users can supersede or revoke Knowledge entries via `supersedeKnowledgeItem` and `revokeKnowledgeItem`. Supersede appends previous text into `extensions.mindcore.prior_versions` before calling `supersedeKnowledge`; revoke calls `revokeKnowledge`. Withdrawn entries are recorded in an authority- and Mind-scoped history ledger (`ledgerNamespaceFor`, `loadWithdrawnKnowledge`, `recordWithdrawnKnowledge`). On a revision conflict (`isRevisionConflict`), the drawer keeps the user's draft intact instead of discarding it.
- **Hardened `agents-hub` diagnostics.** `apps/mind-viewer/src/reasoning/hub.ts` validates `probeFailedReasons` and `untrustedReasons` against the `DISCOVERY_FAILURE_REASONS` allowlist (`isDiscoveryFailureReason`, type `DiscoveryFailureReason`) so arbitrary strings or local paths never reach the UI. `turnFailureCause` maps refusal codes to the sanitized `TurnFailureCause` union rendered as calm Chinese `RunBar` copy while preserving honest `promptDispatched` delivery tracking. `safeFrame` strips extended `tool_call_update` metadata fields and `plan` text. `openSession` defaults to and enforces `permissionMode: "denyAll"`, rejecting any other value.

## Alternatives considered

- **Keep Mind Viewer read-only for pending candidates and Knowledge retirement.** Rejected. Concurrent captures in `shared_sqlite` would stay invisible to recall until the primary writer exited, and operators would need the CLI to retire stale Knowledge entries.
- **Collapse `READ_ONLY_SECONDARY` refusals straight to `"read_only"` in UI state.** Rejected. In `shared_sqlite`, single-transaction captures and journal-less reviews remain allowed; collapsing the mode hides available actions and misleads the user.
- **Surface raw `agents-hub` failure strings and full frame payloads in the UI.** Rejected. Unsanitized harness strings can leak private executable paths or tokens, and full `tool_call_update` or `plan` payloads add unreviewed data to the UI state.
- **Store withdrawn Knowledge history globally without authority scoping.** Rejected. Opening two authorities with the same Mind id would mix withdrawn records across stores. `ledgerNamespaceFor` isolates the ledger per authority root.

## Consequences

- Mind Viewer handles day-to-day Mind curation (search, context preview, candidate review, and Knowledge retirement) through the single `"mindcore"` module specifier.
- Pure-SQLite review requires draining active journaled borrowers before switching handles; journal-attached `review` and bare-Git writes remain `read_write`-only with honest status copy.
- Failed supersede or revoke attempts preserve the user's draft on revision conflicts, reducing accidental loss during concurrent edits.
- Any unknown discovery failure reason degrades to a fixed allowlisted fallback value, and unknown refusal codes map to `"request"`, preventing path or credential leaks in UI diagnostics.
- This ADR records no scalar dependency, harness, or release versions; manifests and lockfiles remain authoritative.

## Implementation evidence

- `apps/mind-viewer/src/state/workbench.ts` (`loadContextPreview`, `loadPendingCandidates`, `reviewCandidate`, `supersedeKnowledgeItem`, `revokeKnowledgeItem`, `isRevisionConflict`, `ledgerNamespaceFor`, `loadWithdrawnKnowledge`, `recordWithdrawnKnowledge`)
- `apps/mind-viewer/src/state/reading.ts` (`prior_versions` parsing)
- `apps/mind-viewer/src/state/minds.ts` (borrower draining comment and `isReadOnlySecondary`)
- `apps/mind-viewer/src/MindWindow.tsx` (live `client.accessMode()` re-read on `READ_ONLY_SECONDARY`, `RunBar`, `分析工具与模型` dialog trigger)
- `apps/mind-viewer/src/ui/ContextPreview.tsx` (`ContextPreview`) and `apps/mind-viewer/src/ui/Families.tsx` (candidate queue and supersede/revoke actions)
- `apps/mind-viewer/src/reasoning/hub.ts` (`DiscoveryFailureReason`, `isDiscoveryFailureReason`, `TurnFailureCause`, `turnFailureCause`, `safeFrame`, `promptDispatched`, `permissionMode: "denyAll"`)
- `apps/mind-viewer/src/state/workbench.test.ts`, `apps/mind-viewer/src/state/workbench.test.tsx`, `apps/mind-viewer/src/state/readonly.test.tsx`, `apps/mind-viewer/src/reasoning/hub.test.ts`
