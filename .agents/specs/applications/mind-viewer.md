# Application: Mind Viewer

## Scope

Mind Viewer is the Native Shell application at `apps/mind-viewer`. It creates one Mind for one cognitive entity, previews a local folder or ZIP, obtains explicit destination consent, runs incremental analysis through the public `mindcore` module, and reads memories, knowledge and current judgments. It does not open SQLite or a second MindCore facade, configure accounts, or provide editing, sharing, a dashboard or a model switcher.

## Current state

### Definition and Mind states

A definition has a required non-empty `name` and optional `tags`, `description` and `aliases`. These fields describe the entity; they are not authority, role filters or dispatch keys. A collective uses the same form as a person.

The application distinguishes no Mind, unfinished creation, blank, readable, preview, running, interrupted, completed and already analyzed states. Unfinished creation resumes the same Mind; a safe retry resumes the same run. One run per Mind is active at a time. Reading remains available during a run.

The rail lists Minds with their document counts and status. The content header exposes the definition and the `记忆`, `知识`, `认知` tabs. Empty families use the blank sentence before import and a perspective-specific valid-empty sentence after analysis. A failure is never rendered as an empty successful analysis.

### Local intake

Folder selection uses the application-owned `folder-source` capability. Its selection-bound listing returns relative entry names, sizes and exclusion reasons; reading takes only a listed name. ZIP parsing uses the standard file picker and bounded raw inflation. Both paths enforce UTF-8 Markdown admission, stable lossy-name ordering, dotfile and system-file exclusion, symlink and traversal refusals, depth, entry-count and byte limits.

Folder and ZIP previews report the same documents and excluded items for equivalent material. The first document expands to its Markdown. An optional batch note is descriptive only. Excluded content is never sent.

### Consent and host reasoning

Parsing and preview are local. Before start or continuation, the consent sentence names the material, definition, optional note, relevant current judgments and evidence, and the resolved host, provider and model. Approval binds that destination and batch. Closing the current preview sends nothing.

The host runs the real `omp` under an application-owned configuration overlay. It clears context, verifies the pinned destination and enabled model list, requires no tools or prior messages, then sends one JSON document as the prompt. Literal `@` is escaped inside JSON strings and a leading `/` cannot become a command. A missing or changed destination refuses the request before sending. No header, credential or raw state is logged.

### Analysis and reading

The host pulls `RoleRequest`s and answers through `ingestStep`/`ingestAnswer`; the library owns journaling, schema validation, evidence checks and settlement. Document results settle individually. An unanswered or unconfirmed result is named as uncertain and is neither counted nor shown. An interrupted run reports `x/y` and resumes only unfinished documents.

Each item shows its date and source path and expands to exact passages from pinned versions. Current cognition is shown once; a revised judgment retains an expandable `此前的判断` entry and its evidence. From the second batch, `本次导入` / `全部` switches scope, with `新增` and `更新` marks from the latest completed run. Unchanged material reports `已分析过` without changing counts.

### Responsive and keyboard behavior

The application has one readable column and one scroll surface. At the narrow breakpoint the rail becomes a top row; the definition and file lists stack below their respective breakpoints. The run bar stacks its close action beneath long status text at the narrow width and inserts line breaks after Chinese sentence punctuation so completion and uncertainty sentences remain complete. Every interactive control has a visible focus ring and an ordered keyboard path. Run changes use polite announcements.

## Invariants

- The only MindCore dependency is the generated `mindcore` Native Shell specifier; no runtime, SQLite, SPOKE or second native module is imported by the application.
- Consent precedes every disclosure, including continuation. An unresolved destination sends nothing.
- A result is visible only after MindCore settles it. An uncertain or failed document is not counted or shown.
- Evidence comes from the pinned source bytes of the same Mind; a mention or another Mind's private record is not access.
- Settled work is never duplicated on replay, resume or unchanged re-import.
- Reopen reads durable MindCore state, not a window cache. Two Minds never share visible items.
- Folder and ZIP apply equivalent admission and exclusion rules.
- The application opens one authority owner and surfaces structured refusals without recreating or converting a refused store.

## Where it lives

- Application: `apps/mind-viewer/`
- Folder capability: `apps/mind-viewer/ext/folder-source/`
- Generated module contract: `crates/mindcore-nshm/`
- Production and evidence semantics: `crates/mindcore-runtime/`
- Independent consumer: `fixtures/native-shell-consumer/`
- Isolated provider fixture: `fixtures/viewer-loopback-provider/`
- Intake fixture: `fixtures/viewer-intake/`
- Import and boundary checks: `tooling/ci/viewer-imports.mjs`, `tooling/ci/viewer-oracle.test.mjs`
- Design tokens: `apps/mind-viewer/DESIGN.md`
- Public usage: `docs/`

## Change obligations

Update this page in the same change as any user-visible state, sentence, consent scope, input rule, responsive breakpoint, keyboard path or application boundary. Keep the generated declarations, folder capability and independent consumer aligned. Native Shell dependency versions belong in machine manifests, not this page.
