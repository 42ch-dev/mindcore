# Application: Mind Viewer

## Scope

Mind Viewer is the Native Shell application at `apps/mind-viewer`. It creates one Mind for one cognitive entity, previews a local folder or ZIP, obtains explicit destination consent, runs incremental analysis through the public `mindcore` module and the generated `agents-hub` module, and reads memories, knowledge and current judgments. It does not open SQLite or a second MindCore facade, configure accounts, or provide editing, sharing or a dashboard. A restrained harness/model selector appears only inside the import consent drawer and only when more than one ready target or model is offered.

## Current state

### Definition and Mind states

A definition has a required non-empty `name` and optional `tags`, `description` and `aliases`. These fields describe the entity; they are not authority, role filters or dispatch keys. A collective uses the same form as a person.

The application distinguishes no Mind, unfinished creation, blank, readable, preview, running, interrupted, completed and already analyzed states. Unfinished creation resumes the same Mind; a safe retry resumes the same run. One run per Mind is active at a time. Reading remains available during a run.

The rail lists Minds with their document counts and status. The content header exposes the definition and the `记忆`, `知识`, `认知` tabs. Empty families use the blank sentence before import and a perspective-specific valid-empty sentence after analysis. A failure is never rendered as an empty successful analysis.

### Local intake

Folder selection uses the application-owned `folder-source` capability. Its selection-bound listing returns relative entry names, sizes and exclusion reasons; reading takes only a listed name. ZIP parsing uses the standard file picker and bounded raw inflation. Both paths enforce UTF-8 Markdown admission, stable lossy-name ordering, dotfile and system-file exclusion, symlink and traversal refusals, depth, entry-count and byte limits.

Folder and ZIP previews report the same documents and excluded items for equivalent material. The first document expands to its Markdown. An optional batch note is descriptive only. Excluded content is never sent.

### Consent and host reasoning

Parsing and preview are local. Before start or continuation, the consent sentence names the material, definition, optional note, relevant current judgments and evidence, and the resolved target. Approval binds that target, the batch and the Mind definition. Closing the current preview sends nothing.

Harness discovery and execution belong to the generated `agents-hub` module declared in `apps/mind-viewer/nsh.json`. The application owns no harness process, RPC framing, configuration overlay or prompt prelude; `src/reasoning/hub.ts` adapts discovery, capability rows, model catalogs, sessions, streamed turns, refusal parsing and reclaim validation. Discovery reports ready candidates and untrusted, not-installed or probe-failed entries; the application maps each ready binding to an app candidate and never guesses a missing runtime, model or endpoint.

Execution has two tiers. Tier 1 (`pure_reasoning`) is preferred whenever a ready candidate advertises the zero-tool seal and destination attestation. Its consent sentence names the exact host, provider, model and API read from the catalog. The turn carries that exact destination as consent, the system prompt as `instructions` and the role payload as the prompt under the eight-step prelude seal. A single-model catalog auto-selects; an ambiguous catalog requires an explicit exact model and otherwise refuses rather than guessing.

Tier 2 (`structured_shot`) is the fallback and an explicit user choice for harnesses whose structured-shot output schema support is proven. Every Tier 2 session runs with permission mode `denyAll`, a strict closed output schema (no `oneOf`, `anyOf`, `allOf`, `$ref`, `const` or open objects; every declared property required), a prompt that embeds the fixed system prompt because the kernel refuses `instructions` for this profile, closed-set `schemaSatisfied` validation and MindCore settlement from pinned source bytes. Its consent sentence discloses the harness, the chosen model (only when the harness catalog allows model selection) or the harness's default model, zero-tool mode and that the upstream endpoint is managed by the harness's own configuration. It never fabricates a `host` or `baseUrl` and never claims the Tier 1 eight-step seal.

Mid-run destination and upstream revalidation holds for Tier 1 only. Tier 1 revalidates the agreed destination and upstream before every send, so `DESTINATION_CHANGED` and `UPSTREAM_CHANGED` stop the run before any prompt byte is written. Tier 2 attests no destination; its consent covers the harness, model and harness-managed endpoint, and its guarantee ends at that disclosed harness-managed endpoint rather than at an application-verified host or upstream.

The selector stays hidden with one ready target or model. Otherwise it defaults to the highest-trust ready tier, preserves the current selection while it is still offered, and re-renders the consent sentence on every switch; the choice is per import and is not persisted. A target or model that is no longer offered fails closed.

Refusals are sanitized before display: `HOST_AUTH_UNAVAILABLE` (harness host authentication is unavailable), `UNTRUSTED_FILE` (a discovered harness file failed the trust check), `DESTINATION_CHANGED` (the resolved Tier 1 destination differs from the consented one) and `UPSTREAM_CHANGED` (the Tier 1 upstream endpoint differs) send nothing and return the run to refusal or renewed consent. Unknown details collapse to a generic refusal, and host paths or credentials never reach the UI. Delivery is tracked honestly: `blocked` means no prompt byte was observed accepted, and an interruption or timeout is not described as sent until a frame or turn resolution proves delivery. Every session close validates the reclaim proof and refuses surviving descendants.

The application reads, stores, injects and logs no API key, credential or raw harness state. Native Rust harness drivers spawn the harness child directly and inherit the host process environment unfiltered by the `nsh.json` JavaScript `process.env` whitelist, so a harness may read its own ambient credentials from that inherited environment. `nsh.json` declares only the picker capability and grants no process, environment or write permission.

### Analysis and reading

The host pulls `RoleRequest`s and answers through `ingestStep`/`ingestAnswer`; the library owns journaling, schema validation, evidence checks and settlement. Document results settle individually. An unanswered or unconfirmed result is named as uncertain and is neither counted nor shown. An interrupted run reports `x/y` and resumes only unfinished documents.

Each item shows its date and source path and expands to exact passages from pinned versions. Current cognition is shown once; a revised judgment retains an expandable `此前的判断` entry and its evidence. From the second batch, `本次导入` / `全部` switches scope, with `新增` and `更新` marks from the latest completed run. Unchanged material reports `已分析过` without changing counts.

### Responsive and keyboard behavior

The application has one readable column and one scroll surface. At the narrow breakpoint the rail becomes a top row; the definition and file lists stack below their respective breakpoints. The run bar stacks its close action beneath long status text at the narrow width and inserts line breaks after Chinese sentence punctuation so completion and uncertainty sentences remain complete. Every interactive control has a visible focus ring and an ordered keyboard path. Run changes use polite announcements.

## Invariants

- The only MindCore dependency is the generated `mindcore` Native Shell specifier, and harness access uses only the generated `agents-hub` specifier; no runtime, SQLite, SPOKE or hand-written harness process/RPC code is imported by the application.
- Consent precedes every disclosure, including continuation. An unresolved, untrusted, unauthenticated or changed destination sends nothing.
- Tier 1 consent names an exact host, provider, model and API under the eight-step seal; Tier 2 consent names the harness, chosen or default model and zero-tool mode, and never claims a host, `baseUrl` or eight-step seal.
- Mid-run destination and upstream revalidation, including `DESTINATION_CHANGED` and `UPSTREAM_CHANGED`, holds for Tier 1 only; Tier 2 attests no destination and its guarantee ends at the disclosed harness-managed endpoint.
- A result is visible only after MindCore settles it. An uncertain or failed document is not counted or shown.
- Evidence comes from the pinned source bytes of the same Mind; a mention or another Mind's private record is not access.
- Settled work is never duplicated on replay, resume or unchanged re-import.
- Reopen reads durable MindCore state, not a window cache. Two Minds never share visible items.
- Folder and ZIP apply equivalent admission and exclusion rules.
- The application opens one authority owner and surfaces structured refusals without recreating or converting a refused store.

## Where it lives

- Application: `apps/mind-viewer/`
- Folder capability: `apps/mind-viewer/ext/folder-source/`
- Harness boundary: `apps/mind-viewer/src/reasoning/hub.ts` (`"agents-hub"` module), `apps/mind-viewer/src/analysis/tiers.ts`, `apps/mind-viewer/src/analysis/consent.ts`
- Application manifest: `apps/mind-viewer/nsh.json`
- Generated MindCore module contract: `crates/mindcore-nshm/`
- Production and evidence semantics: `crates/mindcore-runtime/`
- Independent consumer: `fixtures/native-shell-consumer/`
- Isolated provider fixture: `fixtures/viewer-loopback-provider/`
- Intake fixture: `fixtures/viewer-intake/`
- Import and boundary checks: `tooling/ci/viewer-imports.mjs`, `tooling/ci/viewer-oracle.test.mjs`
- Decision record: `.agents/adr/implemented/feature/2026-12-24-mind-viewer-agents-hub.md`
- Design tokens: `apps/mind-viewer/DESIGN.md`
- Public usage: `docs/`

## Change obligations

Update this page in the same change as any user-visible state, sentence, consent scope, input rule, responsive breakpoint, keyboard path or application boundary, including harness tiers, selector visibility, refusal states, delivery wording or environment inheritance. Keep the generated declarations, folder capability, harness manifest and independent consumer aligned. Native Shell dependency versions belong in machine manifests, not this page.
