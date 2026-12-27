# ADR: Model egress is a separate grant from read, guarded by egress_rev, and a late result is discarded before it settles

Status: proposed — evidence-gated post-`v0.3`; the delivered grant set has no egress grant and no `egress_rev` exists
Date: 2026-12-02
Scope: The right to send a datum to an external model as a grant distinct from the right to read it; the model classes, the sink destination class and the datum classes the policy maps; the per-Mind `egress_rev` and the discard of any result issued under an older one, at settlement, at frame release and before a routed result reaches a pack; audience filtering of everything that leaves the kernel; coverage of Map, the shared rich prefix, Reduce, the Embedder, online verdicts, the recall router and any routing-trajectory export
Related: `2026-12-02-zero-mod-core-kernel-boundary.md`, `2026-12-02-host-profile-contract.md`, `2026-12-02-production-hardening-and-data-control.md`, `2026-12-02-quarantined-restore-and-external-forgetting.md`, `2026-12-02-batch-production-and-capability-degrade.md`, `2026-12-02-stage-1-paired-benchmark-and-stop-or-go-gate.md` (rejected), `2026-12-02-mind-frame-deterministic-assembly.md`, `2026-12-02-mindframe-consumption-and-delivery-contract.md`, `2026-12-02-end-to-end-knowledge-lifecycle.md`, `2026-12-02-consumption-acceptance-and-evaluation.md` (rejected), `2026-12-02-gated-knowledge-lifecycle-after-s5.md` (rejected), `2026-11-25-create-default-grant-set.md`, `2026-11-25-three-delivery-forms.md`, `2026-11-27-hybrid-knowledge-index-strategy.md`, `2026-12-02-active-recall-router-capability.md`, `2026-12-02-routing-trajectory-data-sovereignty.md` (rejected)

## Problem

Reading a datum and sending it to an external model are two disclosures. The delivered grant set — `recall`, `capture`, `review`, `records_write`, `knowledge_read`, `knowledge_write` and `admin` (`2026-11-25-create-default-grant-set.md`) — admits reads and writes inside the Mind's space and says nothing about whether a datum may leave for a provider. Every provider call today is trusted with whatever it is handed: the embedder receives record bodies through `embed_batch`, a configured `Reasoner` receives the page (`crates/mindcore-spi/src/workflows.rs`), and `MindCapabilities` carries `embedder`, `reasoner` and `policy_hook` and no egress notion (`crates/mindcore-spi/src/lib.rs`).

Stage 1 needs none of this on purpose: one pinned model, one asset set by digest, no live principal, in-process. Production needs all of it. A first-consumer Mind holds private pull-request content; a game session's NPC memory must not enter a cloud shared prefix; a long-context Map job runs for minutes while a permission is tightened underneath it.

The earlier design names the mechanism — an egress policy that separates the two rights, a revision that moves on tightening, and a deterministic discard of late results — and the revised draft places it in Phase 1B. Nothing tracked says what the grant is, what the revision is keyed on, or where the check runs.

One hazard is specific. The release transaction re-reads grants and the snapshot in the `settle_recall` shape, which protects a frame. It does not protect a model *result*: a result that arrives after a tightening is a disclosure already made, and the only deterministic rule is to discard it before anything records it.

## Proposal

**Two grants, not one.** A read grant — `recall`, `knowledge_read` — admits reading a datum inside the kernel. A model-egress grant admits sending a named datum class to a named model class. A caller holding only a read grant assembles a frame in-process and never sends it; a caller holding an egress grant for one model class (a private endpoint) and not another (a cloud shared prefix) may use the first. The egress grant is a new capability in the grant model — the delivered set has none — issued only by an `admin` under the delivered rule that an issuance cannot exceed what the granter holds (`crates/mindcore-runtime/src/spoke/admission.rs`, `authorize_issuance`).

**Model classes, sink destination classes and datum classes.** A model class names where bytes go to be inferred on: the pinned online verdict model, an embedding provider, a long-context Map and Reduce provider, a shared rich prefix — and, if enabled, the recall router. A **sink destination class** names a place bytes are written to and retained, where nothing is inferred; a trajectory sink itself was rejected in `2026-12-02-routing-trajectory-data-sovereignty.md` (rejected), so no sink is built here. A datum class names what may be sent: a Mind's private content, a shared collection's content, a Mod's derived projections, a verdict explanation, and the router envelope — the current input, the recent window, vitals and the host's state groups. The policy is the map `(datum class, model class or sink destination class) → allow | refuse`, and it is the host's (`2026-12-02-host-profile-contract.md`).

**`egress_rev`.** One monotonic counter per Mind, incremented on every tightening of the egress policy or of any egress grant — a grant revoked, a model class or a sink destination class removed, a datum class narrowed. Loosening does not move it. Every model call stamps the `egress_rev` it was issued under on its result.

**A late result is discarded before it settles.** At settlement — where an asynchronous result would enter a ledger, a Mod's `mod_state`, a verdict or a derived view — and at frame release, the result's `egress_rev` is compared with the Mind's current one. Older means discarded: none of its content is written anywhere, and the discard is recorded as a count and a reason that carry no content. It is never audited and kept. **A late routed result is discarded the same way, before settlement of any kind:** a route stamped with an older `egress_rev` is dropped at the release re-verification before any of it — selection, directives or intent — reaches a `RoutedPack`, and counted with its reason as every late result is. The caller is not left with a silent fallback: `route_recall` answers the un-routed pack — hard part and soft candidates, the hard part byte-equal to the frame's `M1` — with `route_degrade: egress_revoked` and no router output (`2026-12-02-active-recall-router-capability.md`).

**Audience filtering.** Derived content, verdict explanations, logs and exports are trimmed to the final audience's permissions before they leave the kernel, and existence is not leaked: the concealment answers reuse the absence constructor, as the served surface already does for a hidden, retired or missing row (`.agents/specs/architecture/serving-seam.md`).

**Coverage.** Map, the shared rich prefix, Reduce, the Embedder and online verdicts — every provider call is under the policy. If a recall router is enabled post-`v0.3`, the envelope leaves the kernel for the router's provider, so `route_recall` needs an egress grant for the envelope's datum classes to that router's model class, and without one it is refused by name before the envelope is sent — an egress refusal, distinct from `RouterUnavailable`, which says that no router is configured (`2026-12-02-active-recall-router-capability.md`). A trajectory export sink itself was rejected (`2026-12-02-routing-trajectory-data-sovereignty.md` (rejected)); if a future sink is approved, it would require an egress grant to that sink's destination class and recorded owner consent. A private datum is never placed in a cloud shared prefix. An embedding of a private datum is an egress to the embedding provider and is gated the same way, which the hybrid channel's optional vector path already allows per call (`2026-11-27-hybrid-knowledge-index-strategy.md`).

**Revoke access.** Revoking a principal blocks its reads on the next operation (delivered: every operation reads live grants and the facade handle caches none, `.agents/specs/architecture/facade.md`) and voids its cached frames. With the composite cache of the hardening record, the voiding is by construction: `auth_seq` is in the cache key's watermark, so no cached frame of a revoked principal can be served (`2026-12-02-production-hardening-and-data-control.md`).

**Where the check runs.** Kernel-side: one comparison at settlement, one at frame release and one at a routed pack's release re-verification, and the audience filter at every boundary where bytes leave. Host-side: the policy, the ceilings per Profile, the model classes and sink destinations a deployment offers. The kernel compares a revision and checks an allow; it does not know what a cloud is.

**Current scope: deferred post-`v0.3`.** The hook is a name (`2026-12-02-zero-mod-core-kernel-boundary.md`), and no egress grant or `egress_rev` exists in `v0.3`. Earlier drafts kept egress out of the experiment pre-registration in `2026-12-02-stage-1-paired-benchmark-and-stop-or-go-gate.md` (rejected); egress remains evidence-gated post-`v0.3` work.

**Phase 2 depends on this.** The long-context engine calls a model in every stage after Stage 0, and its shared rich prefix is exactly the cloud surface the policy covers (`2026-12-02-batch-production-and-capability-degrade.md`).

## Alternatives considered

- **Conflate read and egress in one grant.** One capability. Rejected: a read is local; a send is a disclosure to a third party. A Mind whose content a tool may read but a cloud may not receive cannot be expressed with one grant.
- **Check egress only at call time.** Cheaper. Rejected: a Map job runs for minutes; a tightening during it leaves results that were legal when issued and illegal when they land.
- **Audit and keep a late result.** Nothing lost. Rejected: an audited-and-kept late result is a leak with a log line; it is discarded before settlement.
- **Per-datum egress labels without a revision.** Fine-grained. Rejected: detecting a late result would need a per-item comparison of every datum's history; a revision is one integer comparison per result.
- **A tenant-wide egress revision.** One counter. Rejected: a tightening in one Mind would discard every Mind's in-flight results in the tenant; the unit is the Mind, as the authority is per tenant and the grants are per Mind's space.
- **Rely on provider-side deletion.** The provider forgets. Rejected: the late result has already been computed and returned; the only deterministic point is before settlement.
- **Trust the host to not send private bytes.** The host knows its data. Rejected: the kernel hands bytes to providers itself — `embed_batch`, the `Reasoner` — and the host cannot intercept what it does not see.
- **Make egress a Stage 1 gate.** Historical rationale from before `2026-12-02-stage-1-paired-benchmark-and-stop-or-go-gate.md` (rejected): egress remains deferred post-`v0.3` rather than blocking the core closed-loop runtime.
- **Record every discarded result with its content.** Full audit. Rejected: recording the content is the disclosure the discard exists to prevent; a count and a reason are the audit.
- **Trim explanations at export only.** One boundary. Rejected: logs, derived views and Mod projections leave the kernel too; every egress surface is trimmed at its boundary.
- **Let the Reasoner and the Embedder through as "infrastructure".** They are not the verdict model. Rejected: both receive content; an embedding of a private datum is a disclosure to the embedding provider.
- **File a trajectory sink under a model class.** No new class. Rejected: a model class names where bytes go to be inferred on; a sink is a store, and a grant written for a model either over-admits every store or misses the one the owner meant (the trajectory sink proposal itself is `2026-12-02-routing-trajectory-data-sovereignty.md` (rejected)).
- **Exempt the router as a read-side capability.** It only selects. Rejected: the envelope is the current input, the recent window and the host's state leaving the kernel for a provider; a provider call is a disclosure whatever it returns, and the router is under the same grant and the same revision as every other call (`2026-12-02-active-recall-router-capability.md`).

## Acceptance criteria

Evidence-gated post-`v0.3` criteria (decoupled from the rejected Stage 1, trajectory-sink, and acceptance-matrix records):

- A caller with a read grant and no egress grant assembles a frame in-process, and any model call made on its behalf is refused by name.
- A result stamped with an `egress_rev` older than the Mind's current one is discarded before settlement; no ledger, `mod_state`, derived view or explanation carries its content; the discard is counted with its reason.
- Tightening any egress grant or the policy moves the Mind's `egress_rev`; loosening does not.
- A private datum never reaches a cloud shared prefix; an embedding request for it is refused unless the embedding provider is an allowed model class.
- An export, a log line and a derived view for an audience without the grant answer the same absence as a missing item.
- A revoked principal's cached frame is never served once a composite cache exists.
- If a routed provider call is enabled post-`v0.3`, calling `route_recall` without an egress grant for the envelope's datum classes to the router's model class is refused by name before sending, distinct from `RouterUnavailable`, and a late routed result stamped with an older `egress_rev` is discarded with `route_degrade: egress_revoked`.

## Risks

- **A new grant dimension changes the grant model.** Stated: evidence-gated post-`v0.3`; the issuance rule is reused, and any wire cohort addition is decided when egress is scheduled.
- **The discard check touches every settlement path.** Mitigation: one helper, and one acceptance row per path class — ledger write, `mod_state` write, verdict, derived view, routed pack.
- **A loosening does not move the revision, so a result issued under a tighter policy lands under a looser one.** Kept: a result legal when issued is legal when it lands if nothing tightened; the rule is monotone in the direction that matters.
- **Model classes are deployment-specific.** Mitigation: the policy is the host's; the kernel compares a revision and checks an allow, nothing more.
- **An egress refusal surfaces as a missing capability to a caller that did not know the grant existed.** Mitigation: the refusal is named and distinct from `CapabilityPortMissing`, so a host can tell "not allowed" from "not available".
- **A routed deep path adds a second per-turn provider egress, and a future capture sink would add an export.** Kept: any such egress stays under the same grant and revision check; a host that declines it keeps the fast path with no router call (`2026-12-02-routing-trajectory-data-sovereignty.md` (rejected)).
