# ADR: The SPOKE standardisation cohort and the retained-extension contract

Status: implemented — SPOKE 0.20 standard view and hydration are served beside frozen M24 extensions, with one identity, admission and issuance contract
Date: 2026-12-06
Class: architecture
Related: `.agents/specs/architecture/spoke-standardisation-cohort.md`, `.agents/specs/architecture/scoped-knowledge-parity.md`, `.agents/adr/proposed/architecture/2026-11-27-spoke-knowledge-protocol-gaps.md`, `.agents/adr/implemented/architecture/2026-12-05-spoke-020-serving-cohort.md`

## Problem

M24 validated the `extensions.mindcore` carriers over the delivered write and
history seams, and M25 adopted the SPOKE 0.20 standard view and hydration ports
beside them. Without cohort text, a peer cannot tell a retained carrier from an
omission, an old client cannot rely on stable answers, and an upstream promotion
has no contract to move against.

## Decision

The cohort is the SPOKE minor range declared in `Cargo.toml` and locked in `Cargo.lock`,
plus the frozen retained-extension contract. The Mindcore package version is
selected by the owner's release action; the cohort does not select a release.

- **Adopted standards.** `KnowledgeViewPort` and `KnowledgeHydrationPort` are the
  only standard knowledge ports served. Every item of the primary collection is
  listed, including the `character` carrier. Hydration is pinned: an issued handle
  answers its version's bytes or the standard's absence, never a stale view.
  `l2` as a view layer is refused by name.
- **Standard entry identity.** `entry_id` is
  `v1:<enc(scope_id)>:<enc(entry_id)>` in every standard request, response and
  handle. `enc` is the store's injective percent-encoding byte map under wire
  bounds of 1–255 scope bytes, 1–64 local-entry bytes and 6–961 encoded bytes.
  The responder's Mind admission runs first; Mindcore then decodes before store
  authorization and refuses bare, malformed or cross-Mind ids without fallback.
  The id is authority-local and is not an authorization credential.
- **Cross-runtime norm.** A v1 id is unique only within one serving runtime.
  Independent deployments namespace their Mind ids; no cross-runtime federation
  or lookup is part of this cohort.
- **Old-client guarantee.** A peer that does not negotiate
  `spoke-knowledge-view` receives the exact `1a036ae` bytes for the dynamic-entry
  list, document-free collection list and one-handle get. Its ids stay bare, and
  a bare get of a `v1:` string remains an ordinary unknown local id.
- **No baseline.** `spoke-baseline` is never composed, advertised or served. The
  standard assemble packet is proven with a test-only minimal baseline port.
- **Retained-extension contract.** Ten SPG rows stay extensions until an upstream
  minor ships the standard: SPG 53 (U1), 54 and 57 (U2), 55 (U3), 58 (U4), 59
  (U5), 60 (U6), 61 (U7), 62 (U8), 63 (U9). Each has one proposal item and the
  conformance vector set its row lists, whose golden bytes are the `1a036ae`
  answer. The row moves only when the upstream standard and its conformance cases
  ship together; the extension spelling then retires behind the
  negotiated-capability gate.
- **Retirement is capability-gated.** A negotiating peer that sends the primary
  `view_levels` or `span_handles` spellings receives `VIEW_CARRIER_RETIRED`; a
  request mixing `knowledge_view` with a `document_ref` selector receives
  `MEMBER_UNSUPPORTED`. A non-negotiating peer keeps the frozen bytes.
- **Pinned seam narrowing.** The responder admits the Mind before v1 decode and
  this SPOKE cohort exposes no pre-admission host identity/scope hook. An unadmitted Mind
  keeps the generic `NOT_AUTHORIZED` priority; the pinned capability denial is
  `capability_missing` with no `details`.
- **Per-session serialization.** A daemon `SessionInvokeGate` covers admission,
  store call, catalog consumption, projection and signed response send.
  Different sessions remain parallel. The shared request marker is defense in
  depth, never the correctness boundary.
- **Request-scoped compact issuance.** L0 builds no L1 catalog; failed projection
  publishes nothing; successful L1 publishes only after projection. Long-lived
  state keeps compact handles and pinned re-read coordinates, never section text.
  The per-session budget is 1024 keys, 16,384 handles and 4 MiB. Over budget
  refuses the whole new L1 request with `SESSION_ISSUANCE_BUDGET`, publishes
  nothing from it and never evicts old pins.
- **One implementation beneath every form.** `ScopedKnowledge` is the shared
  entry for SPOKE handlers, the `Mind` facade and the native binding. The binding
  adds no principal, scope, grant check or v1 parser.
- **Upstream change rule.** A later upstream change requires an explicit reason,
  a proposal naming the exact schema or seam, capability and version cohort, and
  owner judgment before adoption. "Upstream has it" is not authorization.
- **Phase 1B placeholders.** `QUARANTINED_RESTORE` is reserved but not implemented
  or advertised. The egress refusal name is deferred; no egress literal is part
  of this cohort.

## Delivered rows are closed

- SPG 52 (layered view selection) and SPG 56 (span hydration by handle) are
  adopted standards; nothing is retained for them.
- SPG 64 (tenant authorization and repository boundary) is delivered host-side
  and has no knowledge-cohort carrier.
- SPG 65 (multi-language and FFI parity) is delivered by the shared scoped facade,
  native binding and three-form parity harness; it is not a carrier.
- No delivered row is listed as open, and no retained row is described as
  delivered.

## Alternatives considered

- **Keep every extension permanently.** Rejected: shape-only extension payloads
  cannot settle semantic conformance and provide no deprecation path.
- **Promote the carriers in M25.** Rejected: the schedule belongs to the
  protocol's compatibility window, not a consumer's release train; a
  Mindcore-private wire contract is the alternative this cohort refuses.
- **Compose `spoke-baseline` to make the assemble packet reachable.** Rejected:
  the cohort adds no baseline face and no new retrieval semantics.
- **Version the whole workspace for the cohort.** Rejected: the package version
  is the owner's release decision; the cohort is a contract freeze.
- **Treat the v1 id as a cross-runtime global identity.** Rejected: no authority
  component exists; deployments namespace their own Mind ids.
- **Retire extension spellings immediately for every peer.** Rejected: old
  clients have a frozen byte promise, so retirement is capability-gated.
- **Pin retained rows as a second long-lived wire contract.** Rejected: the
  extension is an interim carrier with a named owner and re-point rule.
- **Wait for an upstream request-context or pre-admission identity hook.**
  Rejected for this cohort: the pinned SPOKE release has neither; the fail-closed narrowing and
  per-session serialization preserve correctness until a documented upstream
  seam ships.
- **Keep full catalogs for the session or evict old pins at a bound.** Rejected:
  compact pins, post-projection publication and whole-request budget refusal
  preserve old handles without unbounded text retention.

## Consequences

- Old clients keep byte-identical answers while standard peers use the 0.20
  ports. Both paths share admission and `ScopedKnowledge`; the invoke gate
  prevents one path's marker from leaking into the other.
- Retained rows depend on upstream ordering: U2 precedes U1, U3 and U7; U9 lands
  after U1 and U5–U8 settle. The cohort names no SPOKE version for those items.
- V8–V17 and V34 goldens are tracked under
  `crates/mindcore-spoke/tests/fixtures/m25/conformance/`. Recorder provenance is
  process evidence, not shipped source.
- V12 is two ordered requests because the read set is per Mind. V13 carries both
  `request_id` and `digest`. V34 compares signed raw answer envelopes and removes
  only the exact volatile commit path. V17 compares the raw feature-array slice
  and separately asserts the composed capability set.
- Phase 1B remains a name table; no restore or egress operation is implemented.
- Cross-runtime federation remains deferred: two runtimes holding the same Mind
  id answer their own content, and any federation needs an authority component
  outside this cohort.
