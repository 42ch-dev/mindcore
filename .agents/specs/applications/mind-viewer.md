# Application: Mind Viewer

## Scope

Mind Viewer is the Native Shell application at `apps/mind-viewer`. It creates one Mind for one cognitive entity, previews a local folder or ZIP, obtains explicit destination consent, runs incremental analysis through the public `mindcore` module and the generated `agents-hub` module, and reads memories, knowledge and current judgments. It does not open SQLite or a second MindCore facade, configure accounts, or provide editing, sharing or a dashboard. The active harness, trust tier and model are summarized from startup in one quiet rail status trigger; one-time harness and model settings live in a single dialog opened from that trigger (or from onboarding's unavailable notice), and import consent keeps its pickers collapsed by default. Switchers appear only when more than one choice is offered, and choosing one saves a preference rather than granting consent.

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

At application mount, before any file is picked, the shell reads the persisted `selectedKey` and runs read-only `host.discover()` without starting a session or sending a prompt. While that check runs, the harness surface shows a polite `正在检测本机 harness…` sentence. If no selectable target resolves, it shows a fixed sanitized sentence for the failure class: an auth-missing sentence for `HOST_AUTH_UNAVAILABLE` directing the user to sign in to the local harness, a trust-failure sentence for `UNTRUSTED_FILE`, and a generic harness-unavailable sentence for every other refusal or thrown error; host paths, credentials and raw error details never appear. The settings dialog's `重新检测` control is rendered in every discovery state and reruns the same read-only discovery; only the latest discovery token updates state, and superseded results are dropped. Candidate catalog and target discovery across distinct candidates runs concurrently so one slow or unconfigured runtime cannot block ready candidates behind its timeout.

Execution has two tiers. Tier 1 (`pure_reasoning`) is preferred whenever a ready candidate advertises the zero-tool seal and destination attestation. Its consent sentence names the exact host, provider, model and API read from the catalog. The turn carries that exact destination as consent, the system prompt as `instructions` and the role payload as the prompt under the eight-step prelude seal. A single-model catalog auto-selects; an ambiguous catalog requires an explicit exact model and otherwise refuses rather than guessing.

Tier 2 (`structured_shot`) is the fallback and an explicit user choice for harnesses whose structured-shot output schema support is proven. Every Tier 2 session runs with permission mode `denyAll`, a strict closed output schema (no `oneOf`, `anyOf`, `allOf`, `$ref`, `const` or open objects; every declared property required), a prompt that embeds the fixed system prompt because the kernel refuses `instructions` for this profile, closed-set `schemaSatisfied` validation and MindCore settlement from pinned source bytes. Its consent sentence discloses the harness, the chosen model (only when the binding allows model selection) or the harness's default model, zero-tool mode and that the upstream endpoint is managed by the harness's own configuration. It never fabricates a `host` or `baseUrl` and never claims the Tier 1 eight-step seal.

Tier 2 model selection is gated by `binding.supportsModelSelection`, never by endpoint `customizable`. A read-only catalog (`customizable: false`) on a model-selecting binding exposes its non-empty catalog models as exact selectable choices alongside the harness default, and selecting one passes that exact override; a binding with `supportsModelSelection` false refuses a requested override rather than ignoring it. When a Tier 2 override model is sent in the session contract, `model` carries `provider` only when `binding.supportsModelProvider` is true and otherwise carries only `modelId`; labels likewise render `provider / modelId` only for a non-empty provider and `modelId` alone otherwise.

Mid-run destination and upstream revalidation holds for Tier 1 only. Tier 1 revalidates the agreed destination and upstream before every send, so `DESTINATION_CHANGED` and `UPSTREAM_CHANGED` stop the run before any prompt byte is written. Tier 2 attests no destination; its consent covers the harness, model and harness-managed endpoint, and its guarantee ends at that disclosed harness-managed endpoint rather than at an application-verified host or upstream.

`Rail` carries one quiet compact status trigger on both wide and narrow windows — the bottom footer on wide windows and the trailing compact item of the rail bar on narrow windows — and never suppresses it just because only one runtime or model is ready. Its single-line summary shows `<activeHarness> · <activeModel>` when ready (`activeHarness` already carries the trust-tier label such as `omp · 纯推理`, and the accessible label is `分析工具与模型：…`) and the polite discovering or sanitized unavailable sentence otherwise. Activating it opens the one `分析工具与模型` settings dialog. The dialog mounts its contents only while open and closes on cancel (including Escape) or its `关闭` button. It shows the ready active summary (`当前分析去向`, active harness with trust-tier label and active model) or the discovering/unavailable sentence, the `分析工具` dropdown only when more than one ready harness is offered, the `模型` dropdown only when the active harness's highest-trust bucket offers more than one model, `重新检测` in every discovery state, and `关闭`. Switching harness chooses that harness's default choice.

No-Mind `Creation` and unfinished-creation onboarding mount no harness panel, switchers or duplicate `重新检测` button. Only when harness status is `unavailable`, they render a quiet polite-live-region notice with the sanitized unavailable sentence and a `设置` opener (accessible label `打开分析工具与模型设置`) that opens the same `分析工具与模型` dialog through the shared dialog-open signal; discovering and ready summaries stay in the rail trigger alone.

In `ImportSheet`'s `Consent`, harness and model pickers are collapsed by default and unmounted while collapsed. When more than one ready harness or more than one model choice is offered (`selector.visible`), a quiet `更改分析工具` link with expanded-state semantics toggles an inline picker block in place, never a dialog; when only one harness and one model choice exist, the link is hidden. Expanded inline pickers follow the same visibility rules: `分析工具` only for more than one harness and `模型` only for more than one model. The honest consent sentence is always rendered outside the collapsible block and names the exact current target and tier-honest guarantee (Tier 1 exact host, provider, model and API, or Tier 2 harness, chosen model or disclosed default model, zero-tool mode and harness-managed endpoint), staying synchronized with the shared selection. With pickers collapsed at narrow startup width, the reading and keyboard order is batch note → honest consent sentence → `更改分析工具` → confirmation actions, with no clipped controls at `360x680`.

One shared `selectedKey` signal (persisted in `Storage` under the key `selectedKey`) is read and written by the settings dialog and `Consent`'s inline picker, and used as the preferred key by consent continuation and resume resolution. A user choice is validated against the currently offered choices before it is accepted and persisted; a storage write failure keeps the in-memory choice without disclosing anything. A missing, stale or invalid persisted key falls back to `selectorOf`'s highest-trust ready default (Tier 1 preferred over Tier 2) and is re-persisted when discovery resolves. Selection remains synchronized in both directions: switching in the settings dialog or in `Consent` updates `selectedKey`, `Storage` and the other surface's active choice and consent sentence.

`selectorOf` deduplicates by stable `choiceKey`, resolves each harness bucket at its highest-trust ready tier and keeps exact `choiceKey` values as model option keys, so Tier 1 exact models and the Tier 2 `默认模型` label never collide in one model list. It keeps a preferred key while that exact choice is offered and otherwise chooses the highest-trust ready bucket default. `pickSource` returns the local parsed preview immediately after local intake without awaiting harness discovery. When the preview has eligible documents, `pickSource` resets the current destination offer and launch map for the run path and starts background read-only discovery; until that discovery settles, the consent tail shows `正在检测本机 harness…` and offers no start action, then presents the newly offered target set in the ready consent sentence with start still gated on explicit per-batch consent. When the preview has no eligible document (an empty folder or all documents already analyzed), `pickSource` keeps the last offered destination, launch options and discovery state intact, so `Rail` and its settings dialog keep showing the previously resolved active harness, trust tier and model while the sheet reports only the local analyzed (`已分析过`) or empty (`没有找到可读取的 .md / .txt 文档。`) outcome.

Selection is preference only and never authorizes disclosure. `choose` only validates and persists `selectedKey`; it never opens a session or sends a prompt. Fail-closed per-batch consent is unchanged: confirming a batch validates that the chosen `choiceKey` and its launch option are still offered, binds that exact target to the batch digest and definition profile digest, and re-runs `host.discover()` immediately before launch to verify the exact live target and destination. Continuation and resume always perform a fresh `host.discover()`, resolve the target with `selectorOf` using the shared `selectedKey` as the preferred key (falling back to the highest-trust ready default when that key is no longer offered), present an explicit approval dialog naming that live harness, model and tier-honest guarantee, and require the user's explicit per-batch approval before any prompt byte is written.

Refusals are sanitized before display: `HOST_AUTH_UNAVAILABLE` (harness host authentication is unavailable), `UNTRUSTED_FILE` (a discovered harness file failed the trust check), `DESTINATION_CHANGED` (the resolved Tier 1 destination differs from the consented one) and `UPSTREAM_CHANGED` (the Tier 1 upstream endpoint differs) send nothing and return the run to refusal or renewed consent. Unknown details collapse to a generic refusal, and host paths or credentials never reach the UI. Delivery is tracked honestly: `blocked` means no prompt byte was observed accepted, and an interruption or timeout is not described as sent until a frame or turn resolution proves delivery. Every session close validates the reclaim proof and refuses surviving descendants.

The application reads, stores, injects and logs no API key, credential or raw harness state. Native Rust harness drivers spawn the harness child directly and inherit the host process environment unfiltered by the `nsh.json` JavaScript `process.env` whitelist, so a harness may read its own ambient credentials from that inherited environment. `nsh.json` declares only the picker capability and grants no process, environment or write permission.

### Analysis and reading

The host pulls `RoleRequest`s and answers through `ingestStep`/`ingestAnswer`; the library owns journaling, schema validation, evidence checks and settlement. Document results settle individually. An unanswered or unconfirmed result is named as uncertain and is neither counted nor shown. An interrupted run reports `x/y` and resumes only unfinished documents.

Each item shows its date and source path and expands to exact passages from pinned versions. Current cognition is shown once; a revised judgment retains an expandable `此前的判断` entry and its evidence. From the second batch, `本次导入` / `全部` switches scope, with `新增` and `更新` marks from the latest completed run. Unchanged material reports `已分析过` without changing counts.

### Responsive and keyboard behavior

The application has one readable column and one scroll surface. At the narrow breakpoint the rail becomes a top row with the compact status trigger as its trailing harness entry, and the definition and file lists stack below their respective breakpoints. The run bar stacks its close action beneath long status text at the narrow width and inserts line breaks after Chinese sentence punctuation so completion and uncertainty sentences remain complete. Every interactive control — including the rail status trigger, settings dialog switchers, `重新检测`, dialog `关闭`, `更改分析工具` and the inline consent pickers — has a visible focus ring and an ordered keyboard path. Settings dialog contents are unmounted when closed, and Consent inline pickers are unmounted while collapsed. Discovering and unavailable harness sentences and run changes use polite announcements.

Accepted upstream platform Exclusion: the Owner-accepted upstream Native Shell (`nsh`) platform limitation around runtime accessibility window resize is explicitly excluded from the application contract. A runtime `set_window_frame` accessibility resize does not update the upstream runtime's `windowSize()` value, so reactive wide/narrow reflow after a runtime drag-resize is excluded from scope and is not claimed as verified. Narrow `360x680` startup — creating the window at narrow size before initial layout — is verified: the rail trigger, the settings dialog and the collapsed or expanded inline Consent layout render unclipped with their keyboard path. Upstream Native Shell version values stay in machine manifests, toolchain configuration and lockfiles, never as literals on this page.

## Invariants

- The only MindCore dependency is the generated `mindcore` Native Shell specifier, and harness access uses only the generated `agents-hub` specifier; no runtime, SQLite, SPOKE or hand-written harness process/RPC code is imported by the application.
- Consent precedes every disclosure, including continuation. An unresolved, untrusted, unauthenticated or changed destination sends nothing.
- One quiet `Rail` status trigger summarizes active harness, trust tier and model (or discovering/sanitized unavailable state) on wide and narrow windows even for a single ready runtime/model, and opens the single `分析工具与模型` dialog holding the conditional switchers, `重新检测` and `关闭`; onboarding mounts no duplicate harness panel and `Consent` keeps its pickers collapsed by default while its honest consent sentence stays visible. Shared `selectedKey` persists only a preference, never consent.
- Tier 2 model overrides are gated by `supportsModelSelection` rather than endpoint `customizable`, include `provider` in the session contract only when `supportsModelProvider`, and never collide Tier 1 exact model keys with the Tier 2 default-model label.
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
- Shared discovery/selection and surfaces: `apps/mind-viewer/src/state/harness.ts`, `apps/mind-viewer/src/state/windowFlow.ts`, `apps/mind-viewer/src/MindWindow.tsx`, `apps/mind-viewer/src/ui/HarnessStatus.tsx`, `apps/mind-viewer/src/ui/ChoicePicker.tsx`, `apps/mind-viewer/src/ui/Consent.tsx`, `apps/mind-viewer/src/ui/Rail.tsx`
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

Update this page in the same change as any user-visible state, sentence, consent scope, input rule, responsive breakpoint, keyboard path or application boundary, including harness tiers, discovery and status visibility, persisted preference semantics, selector visibility, refusal states, delivery wording or environment inheritance. Keep the generated declarations, folder capability, harness manifest and independent consumer aligned. Native Shell dependency versions belong in machine manifests, not this page.
