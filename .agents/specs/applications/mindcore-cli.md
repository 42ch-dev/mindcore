# Applications: Mindcore CLI and stdio MCP server

## Scope

This page covers `crates/mindcore-cli`: the single-binary `mindcore` command-line interface, its stdio MCP server (`mindcore mcp`), its embedded `--skill` output (`crates/mindcore-cli/SKILL.md`), and its composable library surface (`MindcoreCliBuilder` / `MindcoreApp`). It covers connection flags, environment variables, subcommands (including `init`, `lint-write`, `source write`/`source import`, `knowledge retired`/`history`, admin `cognition append` and `memory update`/`delete`, and embed-only `reindex`, plus capability-gated `absorb-pending`), typed capture provenance, Write Lint refusals (`WRITE_LINT_FAILED`) and read-only `--dry-run` prechecks, LLM-friendly JSON Schemas and shorthand inputs, the MCP tool registry (including `mind_knowledge_retired`/`mind_knowledge_history`, `mind_lint_write`, admin `mind_cognition_append`, `mind_memory_update`/`mind_memory_delete` and `mind_source_write`, capability-gated `mind_absorb`/`mind_absorb_pending`/`mind_deliberate`, and configured-embed-only `mind_reindex_vectors`), truthful capability advertisement, the opt-in `deliberation` and `embed` features, `capture --auto-promote` as a pure-storage escape hatch, `MindcoreCliBuilder` prompt-extension and settlement-policy helpers, pure-SQLite settlement, Option 2a pure-SQLite `review` under `shared_sqlite`, close-before-reply lock handoff, and the `--skill` drift guard.

It excludes the underlying facade semantics (`architecture/facade.md`), the multi-process ownership and `SharedSqlite` rules (`architecture/storage-ir-boundary.md`), the sidecar daemon (`architecture/daemon-kernel.md`), and the Native Shell module (`architecture/native-shell-module.md`).

## Current state

### Connection and configuration

Global flags apply across CLI subcommands and `mindcore mcp`:

| Flag | Environment variable | Purpose |
| --- | --- | --- |
| `--authority-root` | `MINDCORE_AUTHORITY_ROOT` | Authority root directory containing `tenants/<tenant>/authority.sqlite3` |
| `--journal-dir` | `MINDCORE_JOURNAL_DIR` | Optional durable journal directory for two-phase settlement (`review`, `absorb`, `absorb-pending`, `deliberate`); omit it for single-transaction pure-SQLite settlement where supported |
| `--tenant` | `MINDCORE_TENANT` | Tenant identifier matching `^[a-z0-9][a-z0-9_-]{0,62}$` |
| `--mind-id` | `MINDCORE_MIND_ID` | Target Mind identifier (not required for tenant-level `mind` subcommands; required by `init`) |
| `--principal-id` | `MINDCORE_PRINCIPAL_ID` | Caller principal identifier; no ambient credentials are read |
| `--mode` | `MINDCORE_MODE` | SQLite open mode: `auto` (default), `read_only` (`read-only`), or `read_write` (`read-write`) |
| `--embed-endpoint` | `MINDCORE_EMBED_ENDPOINT` | Opt-in non-credential OpenAI-compatible embeddings endpoint; compiled only under `--features embed`, requires `--embed-model` |
| `--embed-model` | `MINDCORE_EMBED_MODEL` | Opt-in non-credential embedding model name; compiled only under `--features embed`, requires `--embed-endpoint` |
| `--json` | none | Emit structured JSON on stdout and structured JSON errors on stderr |
| `--allow-admin-writes` | none (flag-only) | Enable admin write subcommands and admin MCP tools |

`MINDCORE_*` declares zero credential variables (`ALL_ENV_VARS` in `crates/mindcore-cli/src/meta.rs`). `ALL_ENV_VARS` includes `MINDCORE_EMBED_ENDPOINT` and `MINDCORE_EMBED_MODEL` only when compiled with the opt-in `embed` feature; the default build exposes neither flag nor env var. Administrative write capability is flag-only and never controlled by an environment variable.

### Zero-glue subcommands

The CLI exposes tenant-level and Mind-scoped operations directly over `mindcore-runtime` without requiring caller glue code:

- `init`: idempotently create the authority root, tenant, Mind, and default subject (`--subject`, default `default`), and emit a copy-ready, credential-free MCP client configuration (`mcp_config`). The MCP server config key is `server_name`; the executable `command` is a separate `mcp_command` builder option (default `mindcore`), and the emitted env carries `MINDCORE_MODE` plus `MINDCORE_JOURNAL_DIR` when a journal is configured. Re-running reports `mind_created: false` with the same config.
- `mind` (`create`, `list`, `get`): manage Minds in the tenant authority.
- `subject` (`ensure`): manage subjects inside the target Mind.
- `grant` (`issue`, `revoke`, `list`): manage live SQLite grants inside the target Mind.
- `candidates` (`list`): inspect pending or status-filtered memory candidates awaiting review.
- `frame`: assemble a deterministic `MindFrame` via the authenticated frame composition, either in pass-through mode (`--request-json` or `--file`) or ergonomic flag mode (`--subject`, `--counterparty-id`, `--scene-ctx`, `--query`, `--selection`, `--max-items`, `--k`, `--per-document-cap`, `--budget`, `--min-reserve`, `--now`). With an injected `Embedder`, `ops::frame` embeds `retrieval.text` and attaches `retrieval.query` under the embedder identity.
- `recall-context`, `recall`, `search`: budgeted context packing (including `--knowledge-reserve`), live memory recall, and admitted document-section search. `recall-context` uses injected `MindProviders` (hybrid rank with an `Embedder`); `search` calls `Mind::search`, which runs hybrid lexical-plus-vector ranking with an embedder that has a serving identity and falls back to lexical ranking otherwise.
- `lint-write`: read-only Write Lint precheck for an external write (`--kind memory|knowledge|cognition|document`, payload flags `--content-json`/`--entry-json`/`--record-json`/`--text`/`--file`, optional memory `--subject`, `--context`, `--extensions-json`). Prints `{"ok": bool, "violations": [...]}` and writes nothing; non-empty violations exit `2` with top-level `WRITE_LINT_FAILED`.
- `cognition append` (admin): append one validated cognition record (`--record-json` or `--file`, `--expected-carrier-revision`, mandatory `--idempotency-key`, optional read-only `--dry-run`) through `Mind::cognition_append`; the runtime enforces live grants, idempotent replay, mandatory provenance, cited-evidence existence/live readability, and carrier revision. `cognition` without a subcommand remains the read path.
- `knowledge` (`list`, `get`, `retired`, `history`, `put`, `supersede`, `revoke`): read, write, supersede, and revoke Knowledge entries; `knowledge retired` pages retired non-document rows (`--limit` default `50`, `1..=512`, optional opaque `kr1.` `--cursor`) and returns `entries`/`next_cursor`; `knowledge history --entry-id` returns the supersession chain (`entry_id`, `nodes`, `cycle`, `truncated`). Both are read-only (`knowledge_read`).
- `source` (`read`, `passage`, admin `write`, admin `import`): read pinned source documents and exact passages; write single bare-Git source documents and import create-only batches through the runtime document gate. `source import --file` normalizes absolute paths, `.`/`..` segments, and drive prefixes into a valid relative display path and returns a structured `INVALID_INPUT` when no valid display path can be derived; provenance is never silently dropped to `None`.
- `capture` (with optional `--auto-promote`, `--dry-run`), `review`, `adopt`, `write-receipt`, `absorb`, `absorb-pending`, `deliberate`: capture candidates, settle review decisions, adopt shared entries, and inspect write receipts; `absorb`, `absorb-pending`, and (with the opt-in `deliberation` Cargo feature) `deliberate` are exposed only to a composed binary that injects a `Reasoner`. Without `--journal-dir`, their settlement runs in one SQLite transaction under `read_write` and pure-SQLite `shared_sqlite` (`read_only`, and journal-attached `shared_sqlite`, refuse `READ_ONLY_SECONDARY`); `--journal-dir` / `MINDCORE_JOURNAL_DIR` remains supported for the two-phase publisher path. `capture --dry-run` runs Write Lint without writing and needs no admin flag.
- `memory` (admin `update`, admin `delete`): update one live record's content (`--record-id`, `--expected-revision`, `--idempotency-key`, `--content-json` or `--file` content JSON object, optional read-only `--dry-run`) or tombstone it with optional `--reason`. Both require `--allow-admin-writes` and live `records_write`, force `space_id` through `Mind::update_record` / `Mind::delete_record`, and preserve optimistic concurrency and receipt replay.

`capture` and `absorb` accept typed provenance via `--source-kind` (`document_span` default, `conversation_ref`, or `manual_note`) plus `--source-ref`. `conversation_ref` takes `conversation_id:turn_id:message_id` or a JSON object with those non-empty fields; `manual_note` takes `author_id:note` (first `:` splits; note may contain colons) or a JSON object with non-empty `author_id` and `note`. The CLI emits `extensions.mindcore.provenance_kind` and the required members; non-document kinds accept complete `extensions.mindcore` members for the same `provenance_kind` when `--source-ref` is omitted, refuse a conflicting `extensions.mindcore.provenance_kind` with `INVALID_INPUT`, and refuse `--source-id`/`--quote-span` and byte fields with `INVALID_INPUT` without fabricating byte spans. `--extensions-json` pass-through validates typed provenance declarations while keeping strict `document_span` checks (`source_id` plus object `quote_span`).

`capture --auto-promote` is an explicit pure-storage/migration escape hatch; when a `Reasoner` is installed, prefer `absorb` / `absorb-pending` for autonomous settlement. It calls `ops::capture_auto_promote`, checks live auto-promote grants (`ensure_live_auto_promote_grants`), and derives deterministic per-candidate idempotency keys (`derive_auto_promote_key`). Under `AccessMode::SharedSqlite` with a journal directory configured, `capture_auto_promote` refuses with the secondary-mode error because publisher-bound promotion requires exclusive write access.

`absorb` settles one capture through the installed `Reasoner` and returns `{response, receipt, replayed}`. `absorb-pending` sweeps already-pending candidates for one subject (`--subject`, optional `--context`, optional `--max-candidates` default `32` within `1..=256`, mandatory `--idempotency-key`) through `ops::absorb_pending` and `Mind::absorb_pending`, and returns `{items, has_more}`: each item carries `candidate_id`, its absorb outcome (`status`, plus `record_ids` when settled), and `escalation` (`candidate_id`, `rationale`, `cited_record_ids`) when the reasoner escalates. Both are capability-gated on an installed `Reasoner` and follow the same pure-SQLite-first settlement rule as `review`.

Every external write path (`capture` / `mind_capture`, `knowledge put` / `mind_knowledge_put`, `source write` / `mind_source_write`, `cognition append` / `mind_cognition_append`, `memory update` / `mind_memory_update`) surfaces Write Lint refusals as top-level `code: WRITE_LINT_FAILED` with exit code `2` (MCP `isError: true`). `details` preserves `code`, `retry_class`, and `details.violations[]`; each violation item carries `rule`, `field`, `message`, and a remediation `hint`, and secret values are never echoed. `--dry-run` on `capture`, `knowledge put`, `source write`, `cognition append`, and `memory update`, plus CLI `lint-write` and MCP `mind_lint_write`, call `Mind::lint_write` read-only and write nothing: a clean precheck returns `{"ok": true, "violations": []}`, while violations return the `WRITE_LINT_FAILED` error envelope (exit `2`; MCP `isError: true`) with `details.violations[]`. `--dry-run` on admin commands still requires `--allow-admin-writes` first.

### Library-first composition and truthful capability advertisement

`MindcoreCliBuilder` / `MindcoreApp` (`crates/mindcore-cli/src/app.rs`) let downstream consumers compose their own CLI and stdio MCP binary by injecting `MindProviders` (`embedder`, `reasoner`, `policy_hook`, `prompt_extensions`, `lens`), optional `IngestProviders`, `AdoptionRoute`, `HostServices`, custom server name/version, an MCP executable command (`mcp_command`), a skill addendum, and optional custom MCP tool handlers (`CustomTool`, optionally admin-only). `MindcoreCliBuilder` adds `prompt_extension(...)` / `prompt_extensions(...)` (Layer 3 modules appended to every opened Mind's prompt composition), `human_review_policy()` (installs `HumanReviewPolicy` as the policy hook), and `bounded_auto_policy()` (explicitly selects `BoundedAutoPolicy`). A `MindProviders` with no `policy_hook` keeps the runtime's `BoundedAutoPolicy` default, and an explicit `.policy_hook(...)` is never overwritten by these helpers. `RuntimeComposition` is applied in `context::open_mind_with` so every opened handle receives `with_providers`, `with_ingest_providers`, and `with_adoption_route`; `open_store_with` applies `HostServices`. `MindcoreApp::execute(Command::Mcp)` returns a structured `INVALID_INPUT` error before opening a Mind, directing library callers to `MindcoreApp::serve_stdio`; it never panics.

The crate has additive opt-in `deliberation` and `embed` Cargo features (`default = []`). `deliberation` forwards `mindcore-runtime/deliberation`; default builds stay 100% network-free (no HTTP client, `reqwest`/`hyper`/`ureq`, or Tokio). `embed` adds an optional `mindcore-embed` dependency (HTTP feature) and is not in `default`; default builds keep no network dependency. Under `embed`, the non-credential `--embed-endpoint`/`--embed-model` (or `MINDCORE_EMBED_ENDPOINT`/`MINDCORE_EMBED_MODEL`) configure one OpenAI-compatible `HttpEmbedder` (no API key); both values are required together or the CLI returns `INVALID_INPUT` (even when a host injected an `Embedder`). When both are set, the embedder is constructed and probed once for its dimension when a Mind is actually opened/executed (a CLI command or MCP tool call) and injected through `MindProviders`; `--help`, `--skill`, and `tools/list` advertisement use pure configuration and never contact the endpoint. `MindcoreApp` exposes `installed_reindex()`.

Capability advertisement follows `advertise-only-what-is-installed`:

- The default `mindcore` binary injects no providers and never advertises `absorb`, `absorb-pending`, or `deliberate` (`--help` and `--skill` hide them; invoking `absorb` or `absorb-pending` returns `CAPABILITY_UNAVAILABLE`, while `deliberate` is an unrecognized subcommand returning `INVALID_INPUT` unless the binary is built with the `deliberation` feature, where without a `Reasoner` it returns `CAPABILITY_UNAVAILABLE`; MCP `tools/list` excludes `mind_absorb`/`mind_absorb_pending`/`mind_deliberate` and calling them is `Unknown tool`).
- A composed binary with an injected `Reasoner` advertises `absorb`, `absorb-pending`, `mind_absorb`, and `mind_absorb_pending` (and appends the `SKILL_REASONER.md` section to `--skill`); with the `deliberation` feature it also advertises `deliberate` and `mind_deliberate` (and appends `SKILL_DELIBERATION.md`).
- An injected `Embedder` makes `recall-context` hybrid-rank memory, makes `frame` inject the embedded query vector into the runtime retrieval channel, and makes `search` rank hybrid; without an embedder, `search` returns lexical hits with no embedder calls.
- `reindex` and `mind_reindex_vectors` are advertised only when compiled with `embed` and an embedder is installed/configured (injected or configured through endpoint + model). Configured, they call `Mind::reindex_vectors` and return `{document_sections, knowledge_entries, memory_records, batches}`; unconfigured `reindex` returns `CAPABILITY_UNAVAILABLE` (or an unrecognized subcommand without `embed`), and unconfigured `mind_reindex_vectors` is absent from `tools/list` and `Unknown tool`. Advertisement is computed from pure configuration with no network probe: when configured, `--help` advertises `reindex`, `--skill` appends the configured-embedder section, and admin `tools/list` includes `mind_reindex_vectors`; the probe happens only when a command or tool call actually opens a Mind.

### Stdio MCP server

`mindcore mcp` serves newline-delimited JSON-RPC over stdio (supporting protocol versions declared in `SUPPORTED_PROTOCOL_VERSIONS` in `crates/mindcore-cli/src/mcp.rs`, with a 4 MiB maximum line length via `MAX_LINE_BYTES`). `tool_registry()` returns the default built-in registry used by drift tests; `tool_registry_for(absorb, deliberate, reindex)` adds capability-gated tools, and `MindcoreApp::tool_registry()` adds installed/configured tools and custom tools.

The default least-privilege tools (`DEFAULT_MCP_TOOLS` in `crates/mindcore-cli/src/meta.rs`) are exposed by the provider-free binary:

- `mind_status`
- `mind_recall_context`
- `mind_recall`
- `mind_search`
- `mind_knowledge_list`
- `mind_knowledge_get`
- `mind_knowledge_retired` (mirrors CLI `knowledge retired`)
- `mind_knowledge_history` (mirrors CLI `knowledge history`)
- `mind_cognition_read`
- `mind_frame`
- `mind_read_source`
- `mind_source_passage`
- `mind_capture` (accepts `source_kind`/`source_ref` typed provenance, including complete `extensions.mindcore` members for the same `provenance_kind` without `source_ref`; conflicting kinds are refused; `auto_promote: true` is refused unless `--allow-admin-writes` is passed)
- `mind_candidates_list` (mirrors `candidates list`; live `review` grant required)
- `mind_lint_write` (read-only Write Lint precheck; accepts `kind` `memory|knowledge|cognition|document`, optional `subject`, `context`, `content`, `extensions`, `entry`, `record`, `text`, and shorthand knowledge/cognition fields; returns `{"ok": bool, "violations": [...]}`; non-empty violations return `WRITE_LINT_FAILED`)

The administrative tools (`ADMIN_MCP_TOOLS` in `crates/mindcore-cli/src/meta.rs`) are hidden from `tools/list` and refused at dispatch unless `--allow-admin-writes` is passed:

- `mind_review` (raw `decision` object or shorthand `action` + optional fields; raw and shorthand mixing returns `INVALID_INPUT`)
- `mind_knowledge_put` (raw `entry` object or shorthand fields; raw and shorthand mixing returns `INVALID_INPUT`)
- `mind_cognition_append` (raw `record` object or shorthand `statement`/`evidence`/etc.; requires `expected_carrier_revision` and `idempotency_key`; raw and shorthand mixing returns `INVALID_INPUT`; returns `{record_id, carrier_revision, append_seq, receipt, replayed}`)
- `mind_knowledge_supersede`
- `mind_knowledge_revoke`
- `mind_adopt`
- `mind_write_receipt`
- `mind_source_write` (write one bare-Git source document through the runtime document gate)
- `mind_memory_update` (mirrors CLI `memory update`; requires live `records_write`)
- `mind_memory_delete` (mirrors CLI `memory delete`; requires live `records_write`)

The capability-gated tools are never in the default registry and appear only when installed and configured: `mind_absorb` and `mind_absorb_pending` (a `Reasoner` is installed), `mind_deliberate` (a `Reasoner` plus the `deliberation` feature), and `mind_reindex_vectors` (the `embed` feature is compiled and an embedder is installed/configured). `mind_knowledge_put`, `mind_cognition_append`, and `mind_review` advertise complete JSON Schemas with descriptions, enums, defaults, and required fields; raw `entry`/`record`/`decision` objects remain backward compatible, shorthand fields map to valid SPOKE objects, and mixing raw and shorthand returns `INVALID_INPUT`.

### Option 2a review and Reasoner settlement under `shared_sqlite`

When no `--journal-dir` is supplied, pure-SQLite settlement (`review` / `mind_review`, `absorb` / `mind_absorb`, `absorb-pending` / `mind_absorb_pending`, and pure-SQLite `capture --auto-promote`) executes inside a single `BEGIN IMMEDIATE` transaction and is permitted under both `read_write` and `shared_sqlite`; `read_only` refuses `READ_ONLY_SECONDARY`. When a journal directory is bound, publisher-bound 2-phase projection stays exclusive `read_write`-only and returns `READ_ONLY_SECONDARY` under `shared_sqlite`.

### Close-before-reply lock handoff

Every CLI invocation and MCP tool call opens a handle (`open_mind` or `OpenedTenant`), performs its work, and awaits `OpenedMind::close` (or `OpenedTenant::close`) on both success and error paths before emitting its final reply. Closing the connection handle and tenant authorities before writing stdout releases the OS companion writer lock and in-process `OwnerRegistry` claim so a subsequent process reading the reply can acquire write ownership immediately without racing teardown.

### Embedded agent skill and drift guard

`mindcore --skill` prints `SKILL_MD` (`include_str!("../SKILL.md")`) and exits 0 without performing network I/O; the default binary prints it verbatim, while a binary compiled with `embed` and configured with endpoint + model (or a composed `MindcoreApp`) renders `SKILL_MD` plus capability addenda (`SKILL_REASONER.md`, `SKILL_DELIBERATION.md` when the `deliberation` feature is enabled, and `SKILL_EMBED_MD` when the `embed` feature is compiled with a configured embedder) plus any `skill_addendum`, from pure configuration without probing the endpoint, so `--skill` advertises only installed capabilities. The integration test `skill_flag_and_drift_guard` (`crates/mindcore-cli/tests/cli_and_mcp.rs`) asserts that `SKILL.md` stays aligned with the advertised (non-capability-gated) subcommands, `DEFAULT_MCP_TOOLS`, `ADMIN_MCP_TOOLS`, `ALL_ENV_VARS`, `WRITE_LINT_FAILED`, and the embed env vars/tools, and asserts capability- and embed-gated advertisement conditionally; `library_composition_advertises_installed_capabilities_and_custom_tools` asserts the composed side.

## Invariants

- `--allow-admin-writes` is flag-only; no environment variable enables administrative subcommands or MCP admin tools.
- Every external write surfaces Write Lint refusals as top-level `WRITE_LINT_FAILED` (exit `2`) with `details.violations[]` carrying `rule`, `field`, `message`, and `hint`; read-only prechecks (`lint-write`, `--dry-run`, `mind_lint_write`) write nothing.
- Raw `entry`/`record`/`decision` MCP inputs stay backward compatible; supplying raw and shorthand together returns `INVALID_INPUT`.
- `embed` is not in `default`; default builds expose no embed flags/env vars and pull no network dependency. Under `embed`, partial `--embed-endpoint`/`--embed-model` config returns `INVALID_INPUT` (even when an `Embedder` is injected via `MindcoreCliBuilder`); `reindex` and `mind_reindex_vectors` are advertised/callable only when an embedder is configured, with advertisement computed from pure configuration and the probe deferred until a Mind is opened/executed.
- `DEFAULT_MCP_TOOLS` and `ADMIN_MCP_TOOLS` in `crates/mindcore-cli/src/meta.rs` match `tool_registry()` in `crates/mindcore-cli/src/mcp.rs`; hidden admin tools are refused even when called directly by name; `mind_candidates_list` is least-privilege and `mind_source_write` is admin-only.
- `mind_capture` refuses `auto_promote: true` unless `--allow-admin-writes` is passed; `source write`, `source import`, `mind_source_write`, `memory update`, `memory delete`, `mind_memory_update`, and `mind_memory_delete` require `--allow-admin-writes` and still pass live grant checks.
- Typed capture provenance is validated before staging: `document_span` keeps the strict `source_id` + object `quote_span` requirement; `conversation_ref` and `manual_note` require their non-empty members, accept complete member-only `extensions.mindcore` declarations when `--source-ref` is omitted, refuse a conflicting `provenance_kind`, and refuse `source_id`, `quote_span`, `start`, `end`, `byte_start`, or `byte_end` in `extensions.mindcore`, so no byte span is ever fabricated.
- `DEFAULT_MCP_TOOLS`/`ADMIN_MCP_TOOLS` never include `mind_absorb`/`mind_absorb_pending`/`mind_deliberate`/`mind_reindex_vectors`; those tools appear only when installed and configured (`mind_absorb` and `mind_absorb_pending` for a `Reasoner`, `mind_deliberate` for a `Reasoner` plus `deliberation`, and `mind_reindex_vectors` for `embed` plus a configured embedder).
- `absorb-pending` and `mind_absorb_pending` validate `max-candidates` within `1..=256` (default `32`) and require an idempotency key; both are hidden and refused without an installed `Reasoner`.
- `MindcoreCliBuilder` keeps the runtime's `BoundedAutoPolicy` default and never overrides an explicit `.policy_hook(...)`; `prompt_extension` / `prompt_extensions` append Layer 3 modules to the injected `MindProviders`.
- `mindcore init` is idempotent, creates the authority root/tenant/Mind/default subject, and emits a credential-free `mcp_config` whose server key (`server_name`) is separate from its executable `command` (`mcp_command`) and whose env preserves `MINDCORE_MODE` and any configured `MINDCORE_JOURNAL_DIR`.
- Server metadata name/version default to `mindcore` and the crate version, overridable through `MindcoreCliBuilder`.
- Under `shared_sqlite`, publisher-bound `review`, `absorb`, `absorb-pending`, `capture --auto-promote`, `memory update`, and `memory delete` refuse instead of partially mutating state, while publisher-less pure-SQLite `review`, `absorb`, `absorb-pending`, `memory update`, and `memory delete` commit atomically in one `BEGIN IMMEDIATE`.
- `OpenedMind::close` / `OpenedTenant::close` completes on both success and error paths before the process exits or MCP writes its response line.
- `mindcore --skill` exits 0 without network I/O and advertises only installed capabilities: the default binary matches the compiled tool registry and environment variable list enforced by `skill_flag_and_drift_guard` with no capability-gated entries, while a composed app or configured `embed` build conditionally appends them from pure configuration (no endpoint probe); `--help` and `tools/list` follow the same pure-configuration advertisement rules.
- `MindcoreApp::execute(Command::Mcp)` returns a structured `INVALID_INPUT` error mentioning `serve_stdio` before opening a Mind; `Command::Mcp` never reaches an `unreachable!`.
- The CLI never reads ambient credentials or opens a second connection outside `mindcore-runtime`.

## Where it lives

- `crates/mindcore-cli/src/cli.rs` — `Cli`, `ConnectionArgs`, `ModeArg`, `SourceKindArg`, `LintWriteArg`, and subcommand enums (`Command`, `MindCommand`, `SubjectCommand`, `GrantCommand`, `CandidatesCommand`, `MemoryCommand`, `KnowledgeCommand`, `SourceCommand`, `CognitionCommand`).
- `crates/mindcore-cli/src/app.rs` — `MindcoreCliBuilder` (including `prompt_extension` / `prompt_extensions`, `human_review_policy`, `bounded_auto_policy`), `MindcoreApp`, `CustomTool`, and capability-gated command hiding.
- `crates/mindcore-cli/src/meta.rs` — `SKILL_MD`, `SKILL_REASONER_MD`, `SKILL_DELIBERATION_MD`, `SKILL_EMBED_MD`, `CAPABILITY_GATED_SUBCOMMANDS`, conditional `ALL_ENV_VARS`, `DEFAULT_MCP_TOOLS`, `ADMIN_MCP_TOOLS`, and `ENV_*` / `TOOL_*` constants (including `TOOL_ABSORB_PENDING`).
- `crates/mindcore-cli/src/context.rs` — `TenantConfig`, `MindConfig`, `RuntimeComposition`, `OpenedTenant`, `OpenedMind`, `open_mind_with`, `open_store_with`, and embed config/embedder construction (`embed_config`, `embedder_from_args`).
- `crates/mindcore-cli/src/ops.rs` — operation wrappers including `init`, `lint_write`, `cognition_append`, `reindex_vectors`, `source_write`, `source_import`, `absorb`, `absorb_pending` (`AbsorbPendingParams`), `deliberate`, `frame` query-vector attachment, `knowledge_supersede`, `knowledge_revoke`, `knowledge_list_retired`, `knowledge_history`, `memory_update`, `memory_delete`, typed `build_capture_extensions` / `validate_capture_extensions`, `capture_auto_promote`, `derive_auto_promote_key`, `ensure_live_auto_promote_grants`, and shorthand builders (`build_knowledge_entry_from_args`, `build_cognition_record_from_args`, `build_review_decision_from_args`).
- `crates/mindcore-cli/src/mcp.rs` — stdio JSON-RPC loop, `tool_registry()` / `tool_registry_for()`, `ToolDescriptor`, custom tool dispatch, and admin gating.
- `crates/mindcore-cli/src/lib.rs` and `crates/mindcore-cli/src/main.rs` — dispatch and exit handling.
- `crates/mindcore-cli/examples/custom_provider_cli.rs` — runnable provider-injected composition example (requires `deliberation`) showing zero-boilerplate `BoundedAutoPolicy` settlement and a Layer 3 `PromptExtension` module.
- `crates/mindcore-cli/SKILL.md` — embedded agent skill text printed by `mindcore --skill`.
- `crates/mindcore-cli/tests/cli_and_mcp.rs` — drift guard (`skill_flag_and_drift_guard`), least-privilege MCP, `shared_sqlite` concurrency, recovery, `knowledge retired`/`history`, `memory update`/`delete` admin gating, typed capture provenance, and MCP parity tests.
- `crates/mindcore-cli/tests/library_composition_and_init.rs` — composition, capability advertisement, hybrid `recall-context`/`frame`/`search`, lexical search fallback, `init`, source writes/imports, MCP parity, builder settlement-policy and prompt-extension helpers, capability-gated `absorb-pending` bounds and refusal, and pure-SQLite `absorb` / `absorb-pending` settlement under `read_write`, `shared_sqlite`, and `read_only`.

## Change obligations

- Adding, removing, or renaming a subcommand, flag, or `MINDCORE_*` variable updates `crates/mindcore-cli/src/cli.rs`, `crates/mindcore-cli/src/meta.rs`, `crates/mindcore-cli/SKILL.md`, `docs/cli-mcp.md`, and this page in the same change.
- Changing `DEFAULT_MCP_TOOLS`, `ADMIN_MCP_TOOLS`, `tool_registry()`, or embed-gated advertisement updates `crates/mindcore-cli/SKILL.md`, `docs/cli-mcp.md`, and this page in the same change so `skill_flag_and_drift_guard` passes under both default and `--features embed`.
- Changing `MindcoreCliBuilder` settlement-policy or prompt-extension helpers, or capability-gated `absorb` / `absorb-pending` advertisement, updates `crates/mindcore-cli/SKILL*.md`, `docs/cli-mcp.md`, and this page in the same change.
- Changing Write Lint refusal mapping, read-only precheck behavior, shorthand inputs, or embed configuration updates this page and `docs/cli-mcp.md` together.
- Changing `SharedSqlite` write admission or close-before-reply lock handoff updates this page and `architecture/storage-ir-boundary.md` together.
