# ADR: Mind Viewer delegates harness discovery and execution to the `agents-hub` module

Status: implemented — the viewer uses the generated `agents-hub` module for every harness interaction
Date: 2026-12-24

Related: `2026-12-11-mind-viewer-native-consumer.md`, `2026-12-08-mind-access-as-an-nshm.md`, `2026-12-08-methodology-driven-mind-production.md`

## Problem

Mind Viewer originally drove one harness by hand: it spawned `omp`, wrote an application-owned configuration overlay, framed an RPC conversation, escaped prompts and verified a pinned destination and prelude in application code. That coupled the viewer to one harness and its wire details, kept harness transport and seal logic in the UI, and prevented honest support for other installed harnesses without reimplementing each one.

The viewer needs several local harnesses behind one boundary while preserving its hard consent rule: no prompt byte leaves the application before the user approves a destination whose disclosure is true. A destination that is missing, untrusted, unauthenticated or changed must refuse before sending, and the UI must never invent an endpoint or overstate the assurance of a weaker execution mode. Native harness processes also need a truthful statement about the environment they receive.

## Decision

Harness discovery, capability inspection, model catalogs, session lifecycle, turn streaming, refusal parsing and descendant reclaim validation come from the generated `agents-hub` module declared in `apps/mind-viewer/nsh.json`. The application imports that generated specifier only; it owns no harness process spawn, RPC framing, configuration overlay or prompt prelude. `apps/mind-viewer/src/reasoning/hub.ts` is the single adapter, and the import boundary check allows the generated `agents-hub` specifier while keeping production code free of raw process and filesystem transport.

Discovery lists ready candidates with their profile bindings and separates untrusted, not-installed and probe-failed entries. The application derives app-ready choices from that report and never guesses a runtime, model or endpoint. `apps/mind-viewer/src/analysis/tiers.ts` selects one execution plan from discovery without sending a prompt.

Execution has two tiers:

- **Tier 1 (`pure_reasoning`)** is preferred when a ready binding advertises the zero-tool seal and destination attestation. The consent sentence names the exact host, provider, model and API from the catalog. The turn carries that destination as consent, the system prompt as `instructions` and the role payload as the prompt under the eight-step prelude seal. A single-model catalog auto-selects; an ambiguous catalog requires an explicit exact model and otherwise refuses.
- **Tier 2 (`structured_shot`)** is the fallback and an explicit user choice when structured output schema support is proven. Every session uses permission mode `denyAll`, a strict closed output schema, a prompt that embeds the fixed system prompt because the kernel refuses `instructions` for this profile, closed-set `schemaSatisfied` validation and MindCore settlement against pinned source evidence. The consent sentence discloses the harness, the chosen model (only when the harness catalog allows model selection) or the harness's default model, zero-tool mode and the harness-managed upstream endpoint. It never fabricates a host or `baseUrl` and never claims the Tier 1 eight-step seal.

The import drawer shows a restrained harness/model selector only when more than one ready target or model is offered. It defaults to the highest-trust ready tier, keeps a still-offered selection, re-renders the consent sentence on every switch and does not persist the choice. Switching exposes each harness's app-ready tier and exact or default model; no hidden fallback exists when a selection disappears.

Consent binds the chosen target, the batch digest and the profile digest. A missing, unauthenticated, untrusted or changed destination returns `HOST_AUTH_UNAVAILABLE`, `UNTRUSTED_FILE`, `DESTINATION_CHANGED` or `UPSTREAM_CHANGED` before any prompt byte is written; the UI shows a sanitized sentence and never raw paths or credentials. Mid-run destination and upstream revalidation, including `DESTINATION_CHANGED` and `UPSTREAM_CHANGED`, holds for Tier 1 only: Tier 1 revalidates the agreed destination and upstream before every send, while Tier 2 attests no destination and its guarantee ends at the disclosed harness-managed endpoint. Delivery is tracked as `blocked` until a frame or turn resolution proves the prompt was accepted, and interruptions or timeouts respect that distinction. Session close validates the reclaim proof and refuses surviving descendant processes.

The application reads, stores, injects and logs no API key, credential or raw harness state. Native Rust harness drivers spawn the harness child directly and inherit the host process environment, which the `nsh.json` JavaScript `process.env` whitelist does not filter. A harness may therefore read its own ambient credentials from that inherited environment; the application's manifest grants only the picker capability and no process, environment or write permission.

## Alternatives considered

- **Keep hand-written `omp` RPC.** Rejected because it ties the viewer to one harness, keeps transport, overlay and seal checks in the UI and requires new code for every additional harness. The adapter boundary replaces that code with one generated module.
- **Add a second hand-written transport per harness.** Rejected because each transport would duplicate discovery, consent preflight, streaming and reclaim logic, and each new harness would multiply the security surface.
- **Tier 1 only.** Rejected because harnesses without an attested pure-reasoning seal would be unusable even when they support strict zero-tool structured output with MindCore evidence settlement. Tier 2 keeps those harnesses available without claiming Tier 1 guarantees.
- **Tier 2 as an invisible fallback.** Rejected because silently downgrading from a sealed pure-reasoning session to a harness-managed endpoint would make the consent sentence false. The tier is explicit, disclosed and chosen before approval.
- **Present Tier 2 with a guessed host or base URL.** Rejected because the endpoint belongs to the harness's own configuration; inventing one would fabricate consent. The sentence names the harness, model and harness-managed endpoint instead.
- **Always show a model selector.** Rejected because a single ready target or model needs no choice; showing one adds noise and a chance for mismatched confirmations.
- **Route harness calls through the MindCore module.** Rejected because MindCore owns Mind semantics and settlement, not harness transport. Harness access stays a separate generated module with its own manifest entry.
- **Depend on a relative checkout of the harness project.** Rejected because the workspace boundary must hold for every clone and CI run; the application depends on the published generated module and the import guard enforces the allowed specifiers.

## Consequences

- The application no longer owns harness spawn, RPC framing, overlay writing or prelude checks. Harness behavior changes arrive through the generated module, and the import boundary check becomes the guard that keeps raw process and filesystem transport out of production code.
- Supporting another harness means a ready binding and proven capabilities in the generated module, not a new viewer transport. A harness whose profile, seal, attestation or output schema support is unproven refuses instead of falling back to a guessed destination.
- The selector is restrained: hidden for one ready target or model, visible only when a real choice exists, and evaluated against the offered list so stale or foreign choices fail closed. Selection is not remembered across imports.
- The consent sentence is tier-aware. Tier 1 continues to name exact host, provider, model and API; Tier 2 names the harness, chosen or default model, zero-tool mode and harness-managed endpoint without fabricating a host or `baseUrl`.
- Refusals and delivery remain honest: unconsented, untrusted, unauthenticated or changed Tier 1 destinations send nothing, sanitized codes never leak host details, and `blocked` is never reported as sent. Tier 2 attests no destination; its guarantee ends at the disclosed harness-managed endpoint.
- Environment inheritance is an explicit property of native harness drivers. Because the child inherits the host environment outside the JavaScript capability whitelist, operators must treat ambient credentials visible to a harness as available to that harness; the viewer itself grants no environment, process or write capability.
- Structured-shot viability depends on harness schema strictness and MindCore evidence settlement. The strict closed-schema rule rejects unsupported schema shapes before sending, and any future harness or model change must clear the baseline settlement check before Tier 2 is relied on.
- Dependency and harness versions stay in machine manifests. This record carries no scalar version or release identity.
