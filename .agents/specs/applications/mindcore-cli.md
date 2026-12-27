# Applications: Mindcore CLI and stdio MCP server

## Scope

This page covers `crates/mindcore-cli`: the single-binary `mindcore` command-line interface, its stdio MCP server (`mindcore mcp`), its embedded `--skill` output (`crates/mindcore-cli/SKILL.md`), and its composable library surface (`MindcoreCliBuilder` / `MindcoreApp`). It covers connection flags, environment variables, subcommands (including `init`, `source write`/`source import`, `knowledge retired`/`history`, and admin `memory update`/`delete`), typed capture provenance, the MCP tool registry (including `mind_knowledge_retired`/`mind_knowledge_history`, admin `mind_memory_update`/`mind_memory_delete` and `mind_source_write`, capability-gated `mind_absorb`/`mind_deliberate`), truthful capability advertisement, the opt-in `deliberation` feature, `capture --auto-promote`, Option 2a pure-SQLite `review` under `shared_sqlite`, close-before-reply lock handoff, and the `--skill` drift guard.

It excludes the underlying facade semantics (`architecture/facade.md`), the multi-process ownership and `SharedSqlite` rules (`architecture/storage-ir-boundary.md`), the sidecar daemon (`architecture/daemon-kernel.md`), and the Native Shell module (`architecture/native-shell-module.md`).

## Current state

### Connection and configuration

Global flags apply across CLI subcommands and `mindcore mcp`:

| Flag | Environment variable | Purpose |
| --- | --- | --- |
| `--authority-root` | `MINDCORE_AUTHORITY_ROOT` | Authority root directory containing `tenants/<tenant>/authority.sqlite3` |
| `--journal-dir` | `MINDCORE_JOURNAL_DIR` | Optional durable journal directory for staged write settlement |
| `--tenant` | `MINDCORE_TENANT` | Tenant identifier matching `^[a-z0-9][a-z0-9_-]{0,62}$` |
| `--mind-id` | `MINDCORE_MIND_ID` | Target Mind identifier (not required for tenant-level `mind` subcommands; required by `init`) |
| `--principal-id` | `MINDCORE_PRINCIPAL_ID` | Caller principal identifier; no ambient credentials are read |
| `--mode` | `MINDCORE_MODE` | SQLite open mode: `auto` (default), `read_only` (`read-only`), or `read_write` (`read-write`) |
| `--json` | none | Emit structured JSON on stdout and structured JSON errors on stderr |
| `--allow-admin-writes` | none (flag-only) | Enable admin write subcommands and admin MCP tools |

`MINDCORE_*` declares zero credential variables (`ALL_ENV_VARS` in `crates/mindcore-cli/src/meta.rs`). Administrative write capability is flag-only and never controlled by an environment variable.

### Zero-glue subcommands

The CLI exposes tenant-level and Mind-scoped operations directly over `mindcore-runtime` without requiring caller glue code:

- `init`: idempotently create the authority root, tenant, Mind, and default subject (`--subject`, default `default`), and emit a copy-ready, credential-free MCP client configuration (`mcp_config`). The MCP server config key is `server_name`; the executable `command` is a separate `mcp_command` builder option (default `mindcore`), and the emitted env carries `MINDCORE_MODE` plus `MINDCORE_JOURNAL_DIR` when a journal is configured. Re-running reports `mind_created: false` with the same config.
- `mind` (`create`, `list`, `get`): manage Minds in the tenant authority.
- `subject` (`ensure`): manage subjects inside the target Mind.
- `grant` (`issue`, `revoke`, `list`): manage live SQLite grants inside the target Mind.
- `candidates` (`list`): inspect pending or status-filtered memory candidates awaiting review.
- `frame`: assemble a deterministic `MindFrame` via the authenticated frame composition, either in pass-through mode (`--request-json` or `--file`) or ergonomic flag mode (`--subject`, `--counterparty-id`, `--scene-ctx`, `--query`, `--selection`, `--max-items`, `--k`, `--per-document-cap`, `--budget`, `--min-reserve`, `--now`). With an injected `Embedder`, `ops::frame` embeds `retrieval.text` and attaches `retrieval.query` under the embedder identity.
- `recall-context`, `recall`, `search`: budgeted context packing (including `--knowledge-reserve`), live memory recall, and admitted document-section search. `recall-context` uses injected `MindProviders` (hybrid rank with an `Embedder`); `search` calls `Mind::search`, which runs hybrid lexical-plus-vector ranking with an embedder that has a serving identity and falls back to lexical ranking otherwise.
- `knowledge` (`list`, `get`, `retired`, `history`, `put`, `supersede`, `revoke`): read, write, supersede, and revoke Knowledge entries; `knowledge retired` pages retired non-document rows (`--limit` default `50`, `1..=512`, optional opaque `kr1.` `--cursor`) and returns `entries`/`next_cursor`; `knowledge history --entry-id` returns the supersession chain (`entry_id`, `nodes`, `cycle`, `truncated`). Both are read-only (`knowledge_read`).
- `source` (`read`, `passage`, admin `write`, admin `import`): read pinned source documents and exact passages; write single bare-Git source documents and import create-only batches through the runtime document gate. `source import --file` normalizes absolute paths, `.`/`..` segments, and drive prefixes into a valid relative display path and returns a structured `INVALID_INPUT` when no valid display path can be derived; provenance is never silently dropped to `None`.
- `capture` (with optional `--auto-promote`), `review`, `adopt`, `write-receipt`, `absorb`, `deliberate`: capture candidates, settle review decisions, adopt shared entries, and inspect write receipts; `absorb` and, with the opt-in `deliberation` Cargo feature, `deliberate` are exposed only to a composed binary that injects a `Reasoner`, and settle through the journal publisher (`--journal-dir` / `MINDCORE_JOURNAL_DIR`).
- `memory` (admin `update`, admin `delete`): update one live record's content (`--record-id`, `--expected-revision`, `--idempotency-key`, `--content-json` or `--file` content JSON object) or tombstone it with optional `--reason`. Both require `--allow-admin-writes` and live `records_write`, force `space_id` through `Mind::update_record` / `Mind::delete_record`, and preserve optimistic concurrency and receipt replay.

`capture` and `absorb` accept typed provenance via `--source-kind` (`document_span` default, `conversation_ref`, or `manual_note`) plus `--source-ref`. `conversation_ref` takes `conversation_id:turn_id:message_id` or a JSON object with those non-empty fields; `manual_note` takes `author_id:note` (first `:` splits; note may contain colons) or a JSON object with non-empty `author_id` and `note`. The CLI emits `extensions.mindcore.provenance_kind` and the required members; non-document kinds accept complete `extensions.mindcore` members for the same `provenance_kind` when `--source-ref` is omitted, refuse a conflicting `extensions.mindcore.provenance_kind` with `INVALID_INPUT`, and refuse `--source-id`/`--quote-span` and byte fields with `INVALID_INPUT` without fabricating byte spans. `--extensions-json` pass-through validates typed provenance declarations while keeping strict `document_span` checks (`source_id` plus object `quote_span`).

`capture --auto-promote` calls `ops::capture_auto_promote`, checks live auto-promote grants (`ensure_live_auto_promote_grants`), and derives deterministic per-candidate idempotency keys (`derive_auto_promote_key`). Under `AccessMode::SharedSqlite` with a journal directory configured, `capture_auto_promote` refuses with the secondary-mode error because publisher-bound promotion requires exclusive write access.

### Library-first composition and truthful capability advertisement

`MindcoreCliBuilder` / `MindcoreApp` (`crates/mindcore-cli/src/app.rs`) let downstream consumers compose their own CLI and stdio MCP binary by injecting `MindProviders` (`embedder`, `reasoner`, `policy_hook`, `lens`), optional `IngestProviders`, `AdoptionRoute`, `HostServices`, custom server name/version, an MCP executable command (`mcp_command`), a skill addendum, and optional custom MCP tool handlers (`CustomTool`, optionally admin-only). `RuntimeComposition` is applied in `context::open_mind_with` so every opened handle receives `with_providers`, `with_ingest_providers`, and `with_adoption_route`; `open_store_with` applies `HostServices`. `MindcoreApp::execute(Command::Mcp)` returns a structured `INVALID_INPUT` error before opening a Mind, directing library callers to `MindcoreApp::serve_stdio`; it never panics.

The crate has an additive opt-in `deliberation` Cargo feature (`default = []`, forwards `mindcore-runtime/deliberation`). Every build stays 100% network-free: no HTTP client, no `reqwest`/`hyper`/`ureq`, and no Tokio.

Capability advertisement follows `advertise-only-what-is-installed`:

- The default `mindcore` binary injects no providers and never advertises `absorb` or `deliberate` (`--help` and `--skill` hide them; invoking `absorb` returns `CAPABILITY_UNAVAILABLE`, while `deliberate` is an unrecognized subcommand returning `INVALID_INPUT` unless the binary is built with the `deliberation` feature, where without a `Reasoner` it returns `CAPABILITY_UNAVAILABLE`; MCP `tools/list` excludes `mind_absorb`/`mind_deliberate` and calling them is `Unknown tool`).
- A composed binary with an injected `Reasoner` advertises `absorb` and `mind_absorb` (and appends the `SKILL_REASONER.md` section to `--skill`); with the `deliberation` feature it also advertises `deliberate` and `mind_deliberate` (and appends `SKILL_DELIBERATION.md`).
- An injected `Embedder` makes `recall-context` hybrid-rank memory, makes `frame` inject the embedded query vector into the runtime retrieval channel, and makes `search` rank hybrid; without an embedder, `search` returns lexical hits with no embedder calls.

### Stdio MCP server

`mindcore mcp` serves newline-delimited JSON-RPC over stdio (supporting protocol versions declared in `SUPPORTED_PROTOCOL_VERSIONS` in `crates/mindcore-cli/src/mcp.rs`, with a 4 MiB maximum line length via `MAX_LINE_BYTES`). `tool_registry()` returns the default built-in registry used by drift tests; `tool_registry_for(absorb, deliberate)` adds capability-gated tools and `MindcoreApp::tool_registry()` adds custom tools.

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

The administrative tools (`ADMIN_MCP_TOOLS` in `crates/mindcore-cli/src/meta.rs`) are hidden from `tools/list` and refused at dispatch unless `--allow-admin-writes` is passed:

- `mind_review`
- `mind_knowledge_put`
- `mind_knowledge_supersede`
- `mind_knowledge_revoke`
- `mind_adopt`
- `mind_write_receipt`
- `mind_source_write` (write one bare-Git source document through the runtime document gate)
- `mind_memory_update` (mirrors CLI `memory update`; requires live `records_write`)
- `mind_memory_delete` (mirrors CLI `memory delete`; requires live `records_write`)

The capability-gated tools are never in the default registry and appear only for composed binaries: `mind_absorb` (a `Reasoner` is installed) and `mind_deliberate` (a `Reasoner` plus the `deliberation` feature).

### Option 2a review under `shared_sqlite`

When no `--journal-dir` is supplied, pure-SQLite candidate review (`review` and `mind_review`) executes inside a single `BEGIN IMMEDIATE` transaction and is permitted under both `read_write` and `shared_sqlite`. When a journal directory is bound, publisher-bound 2-phase projection stays exclusive `read_write`-only and returns `READ_ONLY_SECONDARY` under `shared_sqlite`.

### Close-before-reply lock handoff

Every CLI invocation and MCP tool call opens a handle (`open_mind` or `OpenedTenant`), performs its work, and awaits `OpenedMind::close` (or `OpenedTenant::close`) on both success and error paths before emitting its final reply. Closing the connection handle and tenant authorities before writing stdout releases the OS companion writer lock and in-process `OwnerRegistry` claim so a subsequent process reading the reply can acquire write ownership immediately without racing teardown.

### Embedded agent skill and drift guard

`mindcore --skill` prints `SKILL_MD` (`include_str!("../SKILL.md")`) verbatim for the default binary and exits 0. A composed `MindcoreApp` renders `SKILL_MD` plus the capability addenda for installed providers (`SKILL_REASONER.md`, and `SKILL_DELIBERATION.md` when the `deliberation` feature is enabled) plus any `skill_addendum`, so `--skill` advertises only installed capabilities. The integration test `skill_flag_and_drift_guard` (`crates/mindcore-cli/tests/cli_and_mcp.rs`) asserts that the default skill stays aligned with the advertised (non-capability-gated) subcommands, `DEFAULT_MCP_TOOLS`, `ADMIN_MCP_TOOLS`, and `ALL_ENV_VARS`, and asserts that capability-gated commands/tools never appear there; `library_composition_advertises_installed_capabilities_and_custom_tools` asserts the composed side.

## Invariants

- `--allow-admin-writes` is flag-only; no environment variable enables administrative subcommands or MCP admin tools.
- `DEFAULT_MCP_TOOLS` and `ADMIN_MCP_TOOLS` in `crates/mindcore-cli/src/meta.rs` match `tool_registry()` in `crates/mindcore-cli/src/mcp.rs`; hidden admin tools are refused even when called directly by name; `mind_candidates_list` is least-privilege and `mind_source_write` is admin-only.
- `mind_capture` refuses `auto_promote: true` unless `--allow-admin-writes` is passed; `source write`, `source import`, `mind_source_write`, `memory update`, `memory delete`, `mind_memory_update`, and `mind_memory_delete` require `--allow-admin-writes` and still pass live grant checks.
- Typed capture provenance is validated before staging: `document_span` keeps the strict `source_id` + object `quote_span` requirement; `conversation_ref` and `manual_note` require their non-empty members, accept complete member-only `extensions.mindcore` declarations when `--source-ref` is omitted, refuse a conflicting `provenance_kind`, and refuse `source_id`, `quote_span`, `start`, `end`, `byte_start`, or `byte_end` in `extensions.mindcore`, so no byte span is ever fabricated.
- `DEFAULT_MCP_TOOLS`/`ADMIN_MCP_TOOLS` never include `mind_absorb`/`mind_deliberate`; those tools appear only when a composed binary installs a `Reasoner` (and, for `mind_deliberate`, enables `deliberation`).
- `mindcore init` is idempotent, creates the authority root/tenant/Mind/default subject, and emits a credential-free `mcp_config` whose server key (`server_name`) is separate from its executable `command` (`mcp_command`) and whose env preserves `MINDCORE_MODE` and any configured `MINDCORE_JOURNAL_DIR`.
- Server metadata name/version default to `mindcore` and the crate version, overridable through `MindcoreCliBuilder`.
- Under `shared_sqlite`, publisher-bound `review`, `capture --auto-promote`, `memory update`, and `memory delete` refuse instead of partially mutating state, while publisher-less pure-SQLite `review`, `memory update`, and `memory delete` commit atomically in one `BEGIN IMMEDIATE`.
- `OpenedMind::close` / `OpenedTenant::close` completes on both success and error paths before the process exits or MCP writes its response line.
- `mindcore --skill` exits 0 and advertises only installed capabilities: the default binary matches the compiled tool registry and environment variable list enforced by `skill_flag_and_drift_guard` with no capability-gated entries, while a composed app conditionally appends them.
- `MindcoreApp::execute(Command::Mcp)` returns a structured `INVALID_INPUT` error mentioning `serve_stdio` before opening a Mind; `Command::Mcp` never reaches an `unreachable!`.
- The CLI never reads ambient credentials or opens a second connection outside `mindcore-runtime`.

## Where it lives

- `crates/mindcore-cli/src/cli.rs` — `Cli`, `ConnectionArgs`, `ModeArg`, `SourceKindArg`, and subcommand enums (`Command`, `MindCommand`, `SubjectCommand`, `GrantCommand`, `CandidatesCommand`, `MemoryCommand`, `KnowledgeCommand`, `SourceCommand`).
- `crates/mindcore-cli/src/app.rs` — `MindcoreCliBuilder`, `MindcoreApp`, `CustomTool`, and capability-gated command hiding.
- `crates/mindcore-cli/src/meta.rs` — `SKILL_MD`, `SKILL_REASONER_MD`, `SKILL_DELIBERATION_MD`, `CAPABILITY_GATED_SUBCOMMANDS`, `ALL_ENV_VARS`, `DEFAULT_MCP_TOOLS`, `ADMIN_MCP_TOOLS`, and `ENV_*` / `TOOL_*` constants.
- `crates/mindcore-cli/src/context.rs` — `TenantConfig`, `MindConfig`, `RuntimeComposition`, `OpenedTenant`, `OpenedMind`, `open_mind_with`, and `open_store_with`.
- `crates/mindcore-cli/src/ops.rs` — operation wrappers including `init`, `source_write`, `source_import`, `absorb`, `deliberate`, `frame` query-vector attachment, `knowledge_supersede`, `knowledge_revoke`, `knowledge_list_retired`, `knowledge_history`, `memory_update`, `memory_delete`, typed `build_capture_extensions` / `validate_capture_extensions`, `capture_auto_promote`, `derive_auto_promote_key`, and `ensure_live_auto_promote_grants`.
- `crates/mindcore-cli/src/mcp.rs` — stdio JSON-RPC loop, `tool_registry()` / `tool_registry_for()`, `ToolDescriptor`, custom tool dispatch, and admin gating.
- `crates/mindcore-cli/src/lib.rs` and `crates/mindcore-cli/src/main.rs` — dispatch and exit handling.
- `crates/mindcore-cli/examples/custom_provider_cli.rs` — runnable provider-injected composition example (requires `deliberation`).
- `crates/mindcore-cli/SKILL.md` — embedded agent skill text printed by `mindcore --skill`.
- `crates/mindcore-cli/tests/cli_and_mcp.rs` — drift guard (`skill_flag_and_drift_guard`), least-privilege MCP, `shared_sqlite` concurrency, recovery, `knowledge retired`/`history`, `memory update`/`delete` admin gating, typed capture provenance, and MCP parity tests.
- `crates/mindcore-cli/tests/library_composition_and_init.rs` — composition, capability advertisement, hybrid `recall-context`/`frame`/`search`, lexical search fallback, `init`, source writes/imports, and MCP parity tests.

## Change obligations

- Adding, removing, or renaming a subcommand, flag, or `MINDCORE_*` variable updates `crates/mindcore-cli/src/cli.rs`, `crates/mindcore-cli/src/meta.rs`, `crates/mindcore-cli/SKILL.md`, and this page in the same change.
- Changing `DEFAULT_MCP_TOOLS`, `ADMIN_MCP_TOOLS`, or `tool_registry()` updates `crates/mindcore-cli/SKILL.md` and this page in the same change so `skill_flag_and_drift_guard` passes.
- Changing `SharedSqlite` write admission or close-before-reply lock handoff updates this page and `architecture/storage-ir-boundary.md` together.
