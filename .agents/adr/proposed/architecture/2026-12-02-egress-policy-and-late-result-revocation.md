# ADR: Model egress is a separate grant from read, guarded by egress_rev, and a late result is discarded before it settles

Status: proposed — the delivered grant set has no egress grant, no egress revision exists, and the mechanism is recovered from earlier design input that 2.1.1 places in Phase 1B; it is Branch B work and never a Stage 1 prerequisite
Date: 2026-12-02
Scope: The right to send a datum to an external model as a grant distinct from the right to read it; the model classes and datum classes the policy maps; the per-Mind `egress_rev` and the discard of any result issued under an older one, at settlement and at frame release; audience filtering of everything that leaves the kernel; coverage of Map, the shared rich prefix, Reduce, the Embedder and online verdicts; and why Stage 1 needs none of it
Related: `2026-12-02-zero-mod-core-kernel-boundary.md`, `2026-12-02-host-profile-contract.md`, `2026-12-02-production-hardening-and-data-control.md`, `2026-12-02-quarantined-restore-and-external-forgetting.md`, `2026-12-02-batch-production-and-capability-degrade.md`, `2026-12-02-stage-1-paired-benchmark-and-stop-or-go-gate.md`, `2026-12-02-mind-frame-deterministic-assembly.md`, `2026-12-02-mindframe-consumption-and-delivery-contract.md`, `2026-12-02-end-to-end-knowledge-lifecycle.md`, `2026-12-02-consumption-acceptance-and-evaluation.md`, `2026-12-02-gated-knowledge-lifecycle-after-s5.md`, `2026-11-25-create-default-grant-set.md`, `2026-11-25-three-delivery-forms.md`, `2026-11-27-hybrid-knowledge-index-strategy.md`

## Problem

Reading a datum and sending it to an external model are two disclosures. The delivered grant set — `recall`, `capture`, `review`, `records_write`, `knowledge_read`, `knowledge_write` and `admin` (`2026-11-25-create-default-grant-set.md`) — admits reads and writes inside the Mind's space and says nothing about whether a datum may leave for a provider. Every provider call today is trusted with whatever it is handed: the embedder receives record bodies through `embed_batch`, a configured `Reasoner` receives the page (`crates/mindcore-spi/src/workflows.rs`), and `MindCapabilities` carries `embedder`, `reasoner` and `policy_hook` and no egress notion (`crates/mindcore-spi/src/lib.rs`).

Stage 1 needs none of this on purpose: one pinned model, one asset set by digest, no live principal, in-process. Production needs all of it. A first-consumer Mind holds private pull-request content; a game session's NPC memory must not enter a cloud shared prefix; a long-context Map job runs for minutes while a permission is tightened underneath it.

The earlier design names the mechanism — an egress policy that separates the two rights, a revision that moves on tightening, and a deterministic discard of late results — and 2.1.1 places it in Phase 1B. Nothing tracked says what the grant is, what the revision is keyed on, or where the check runs.

One hazard is specific. The release transaction re-reads grants and the snapshot in the `settle_recall` shape, which protects a frame. It does not protect a model *result*: a result that arrives after a tightening is a disclosure already made, and the only deterministic rule is to discard it before anything records it.

## Proposal

**Two grants, not one.** A read grant — `recall`, `knowledge_read` — admits reading a datum inside the kernel. A model-egress grant admits sending a named datum class to a named model class. A caller holding only a read grant assembles a frame in-process and never sends it; a caller holding an egress grant for one model class (a private endpoint) and not another (a cloud shared prefix) may use the first. The egress grant is a new capability in the grant model — the delivered set has none — issued only by an `admin` under the delivered rule that an issuance cannot exceed what the granter holds (`crates/mindcore-spoke/src/admission.rs`, `authorize_issuance`).

**Model classes and datum classes.** A model class names where bytes go: the pinned online verdict model, an embedding provider, a long-context Map and Reduce provider, a shared rich prefix. A datum class names what may be sent: a Mind's private content, a shared collection's content, a Mod's derived projections, a verdict explanation. The policy is the map `(datum class, model class) → allow | refuse`, and it is the host's (`2026-12-02-host-profile-contract.md`).

**`egress_rev`.** One monotonic counter per Mind, incremented on every tightening of the egress policy or of any egress grant — a grant revoked, a model class removed, a datum class narrowed. Loosening does not move it. Every model call stamps the `egress_rev` it was issued under on its result.

**A late result is discarded before it settles.** At settlement — where an asynchronous result would enter a ledger, a Mod's `mod_state`, a verdict or a derived view — and at frame release, the result's `egress_rev` is compared with the Mind's current one. Older means discarded: none of its content is written anywhere, and the discard is recorded as a count and a reason that carry no content. It is never audited and kept.

**Audience filtering.** Derived content, verdict explanations, logs and exports are trimmed to the final audience's permissions before they leave the kernel, and existence is not leaked: the concealment answers reuse the absence constructor, as the served surface already does for a hidden, retired or missing row (`.agents/specs/architecture/serving-seam.md`).

**Coverage.** Map, the shared rich prefix, Reduce, the Embedder and online verdicts — every provider call is under the policy. A private datum is never placed in a cloud shared prefix. An embedding of a private datum is an egress to the embedding provider and is gated the same way, which the hybrid channel's optional vector path already allows per call (`2026-11-27-hybrid-knowledge-index-strategy.md`).

**Revoke access.** Revoking a principal blocks its reads on the next operation (delivered: every operation reads live grants and the facade handle caches none, `.agents/specs/architecture/facade.md`) and voids its cached frames. With the composite cache of the hardening record, the voiding is by construction: `auth_seq` is in the cache key's watermark, so no cached frame of a revoked principal can be served (`2026-12-02-production-hardening-and-data-control.md`).

**Where the check runs.** Kernel-side: one comparison at settlement and one at frame release, and the audience filter at every boundary where bytes leave. Host-side: the policy, the ceilings per Profile, and the model classes a deployment offers. The kernel compares a revision and checks an allow; it does not know what a cloud is.

**Phase 1A: nothing, and why that is safe.** The hook is a name (`2026-12-02-zero-mod-core-kernel-boundary.md`). The `host_ext` audit and in-process Stage 1 keep egress out of the experiment, and the pinned reasoning model and embedding identity are recorded in the pre-registration beside the asset digests (`2026-12-02-stage-1-paired-benchmark-and-stop-or-go-gate.md`), so the experiment's egress is fixed by digest rather than by policy. A Stage 1 need for an egress grant is a blocker to report.

**Phase 2 depends on this.** The long-context engine calls a model in every stage after Stage 0, and its shared rich prefix is exactly the cloud surface the policy covers (`2026-12-02-batch-production-and-capability-degrade.md`).

## Alternatives considered

- **Conflate read and egress in one grant.** One capability. Rejected: a read is local; a send is a disclosure to a third party. A Mind whose content a tool may read but a cloud may not receive cannot be expressed with one grant.
- **Check egress only at call time.** Cheaper. Rejected: a Map job runs for minutes; a tightening during it leaves results that were legal when issued and illegal when they land.
- **Audit and keep a late result.** Nothing lost. Rejected: an audited-and-kept late result is a leak with a log line; it is discarded before settlement.
- **Per-datum egress labels without a revision.** Fine-grained. Rejected: detecting a late result would need a per-item comparison of every datum's history; a revision is one integer comparison per result.
- **A tenant-wide egress revision.** One counter. Rejected: a tightening in one Mind would discard every Mind's in-flight results in the tenant; the unit is the Mind, as the authority is per tenant and the grants are per Mind's space.
- **Rely on provider-side deletion.** The provider forgets. Rejected: the late result has already been computed and returned; the only deterministic point is before settlement.
- **Trust the host to not send private bytes.** The host knows its data. Rejected: the kernel hands bytes to providers itself — `embed_batch`, the `Reasoner` — and the host cannot intercept what it does not see.
- **Make egress a Stage 1 gate.** Safe from day one. Rejected: 2.1.1 places it in Phase 1B, and Stage 1 fixes its model by digest; a policy gate would add a Phase 1B mechanism to the layer under test.
- **Record every discarded result with its content.** Full audit. Rejected: recording the content is the disclosure the discard exists to prevent; a count and a reason are the audit.
- **Trim explanations at export only.** One boundary. Rejected: logs, derived views and Mod projections leave the kernel too; every egress surface is trimmed at its boundary.
- **Let the Reasoner and the Embedder through as "infrastructure".** They are not the verdict model. Rejected: both receive content; an embedding of a private datum is a disclosure to the embedding provider.

## Acceptance criteria

- A caller with a read grant and no egress grant assembles a frame in-process, and any model call made on its behalf is refused by name.
- A result stamped with an `egress_rev` older than the Mind's current one is discarded before settlement; no ledger, `mod_state`, derived view or explanation carries its content; the discard is counted with its reason.
- Tightening any egress grant or the policy moves the Mind's `egress_rev`; loosening does not.
- A private datum never reaches a cloud shared prefix; an embedding request for it is refused unless the embedding provider is an allowed model class.
- An export, a log line and a derived view for an audience without the grant answer the same absence as a missing item.
- A revoked principal's cached frame is never served once the composite cache exists.
- Pre-gate: no egress grant, no `egress_rev` and no discard check exists in the Phase 1A build (grep-able); no Stage 1 document names egress as a prerequisite.
- These rows appear in the acceptance matrix of `2026-12-02-consumption-acceptance-and-evaluation.md` with this record as owner, at position Phase 1B.

## Risks

- **A new grant dimension changes the grant model.** Stated: Phase 1B; the issuance rule is reused, and the wire cohort question belongs to the S9 and S10 stages.
- **The discard check touches every settlement path.** Mitigation: one helper, and one acceptance row per path class — ledger write, `mod_state` write, verdict, derived view.
- **A loosening does not move the revision, so a result issued under a tighter policy lands under a looser one.** Kept: a result legal when issued is legal when it lands if nothing tightened; the rule is monotone in the direction that matters.
- **Model classes are deployment-specific.** Mitigation: the policy is the host's; the kernel compares a revision and checks an allow, nothing more.
- **An egress refusal surfaces as a missing capability to a caller that did not know the grant existed.** Mitigation: the refusal is named and distinct from `CapabilityPortMissing`, so a host can tell "not allowed" from "not available".
