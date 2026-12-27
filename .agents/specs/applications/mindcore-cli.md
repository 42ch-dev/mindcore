# Applications: Mindcore CLI and stdio MCP server

## Scope

This page covers `crates/mindcore-cli`: the single-binary `mindcore` command-line interface, its stdio MCP server (`mindcore mcp`), and its embedded `--skill` output (`crates/mindcore-cli/SKILL.md`). It covers connection flags, environment variables, subcommands, the MCP tool registry, `capture --auto-promote`, Option 2a pure-SQLite `review` under `shared_sqlite`, close-before-reply lock handoff, and the `--skill` drift guard.

It excludes the underlying facade semantics (`architecture/facade.md`), the multi-process ownership and `SharedSqlite` rules (`architecture/storage-ir-boundary.md`), the sidecar daemon (`architecture/daemon-kernel.md`), and the Native Shell module (`architecture/native-shell-module.md`).

## Current state

### Connection and configuration

Global flags apply across CLI subcommands and `mindcore mcp`:

| Flag | Environment variable | Purpose |
| --- | --- | --- |
| `--authority-root` | `MINDCORE_AUTHORITY_ROOT` | Authority root directory containing `tenants/<tenant>/authority.sqlite3` |
| `--journal-dir` | `MINDCORE_JOURNAL_DIR` | Optional durable journal directory for staged write settlement |
| `--tenant` | `MINDCORE_TENANT` | Tenant identifier matching `^[a-z0-9][a-z0-9_-]{0,62}$` |
| `--mind-id` | `MINDCORE_MIND_ID` | Target Mind identifier (not required for tenant-level `mind` subcommands) |
| `--principal-id` | `MINDCORE_PRINCIPAL_ID` | Caller principal identifier; no ambient credentials are read |
| `--mode` | `MINDCORE_MODE` | SQLite open mode: `auto` (default), `read_only` (`read-only`), or `read_write` (`read-write`) |
| `--json` | none | Emit structured JSON on stdout and structured JSON errors on stderr |
| `--allow-admin-writes` | none (flag-only) | Enable admin write subcommands and admin MCP tools |

`MINDCORE_*` declares zero credential variables (`ALL_ENV_VARS` in `crates/mindcore-cli/src/meta.rs`). Administrative write capability is flag-only and never controlled by an environment variable.

### Zero-glue subcommands

The CLI exposes tenant-level and Mind-scoped operations directly over `mindcore-runtime` without requiring caller glue code:

- `mind` (`create`, `list`, `get`): manage Minds in the tenant authority.
- `subject` (`ensure`): manage subjects inside the target Mind.
- `grant` (`issue`, `revoke`, `list`): manage live SQLite grants inside the target Mind.
- `candidates` (`list`): inspect pending or status-filtered memory candidates awaiting review.
- `frame`: assemble a deterministic `MindFrame` via the authenticated frame composition, either in pass-through mode (`--request-json` or `--file`) or ergonomic flag mode (`--subject`, `--counterparty-id`, `--scene-ctx`, `--query`, `--selection`, `--max-items`, `--k`, `--per-document-cap`, `--budget`, `--min-reserve`, `--now`).
- `recall-context`, `recall`, `search`: budgeted context packing (including `--knowledge-reserve`), live memory recall, and admitted document-section search.
- `knowledge` (`list`, `get`, `put`, `supersede`, `revoke`): read, write, supersede, and revoke Knowledge entries.
- `source` (`read`, `passage`): read pinned source documents and exact passages.
- `capture` (with optional `--auto-promote`), `review`, `adopt`, `write-receipt`: capture candidates, settle review decisions, adopt shared entries, and inspect write receipts.

`capture --auto-promote` calls `ops::capture_auto_promote`, checks live auto-promote grants (`ensure_live_auto_promote_grants`), and derives deterministic per-candidate idempotency keys (`derive_auto_promote_key`). Under `AccessMode::SharedSqlite` with a journal directory configured, `capture_auto_promote` refuses with the secondary-mode error because publisher-bound promotion requires exclusive write access.

### Stdio MCP server

`mindcore mcp` serves newline-delimited JSON-RPC over stdio (supporting protocol versions declared in `SUPPORTED_PROTOCOL_VERSIONS` in `crates/mindcore-cli/src/mcp.rs`, with a 4 MiB maximum line length via `MAX_LINE_BYTES`). `tool_registry()` is the single source of truth for `tools/list`, dispatch, and drift tests.

The 11 default least-privilege tools (`DEFAULT_MCP_TOOLS` in `crates/mindcore-cli/src/meta.rs`) are always exposed:

- `mind_status`
- `mind_recall_context`
- `mind_recall`
- `mind_search`
- `mind_knowledge_list`
- `mind_knowledge_get`
- `mind_cognition_read`
- `mind_frame`
- `mind_read_source`
- `mind_source_passage`
- `mind_capture` (`auto_promote: true` is refused unless `--allow-admin-writes` is passed)

The 6 administrative tools (`ADMIN_MCP_TOOLS` in `crates/mindcore-cli/src/meta.rs`) are hidden from `tools/list` and refused at dispatch unless `--allow-admin-writes` is passed:

- `mind_review`
- `mind_knowledge_put`
- `mind_knowledge_supersede`
- `mind_knowledge_revoke`
- `mind_adopt`
- `mind_write_receipt`

### Option 2a review under `shared_sqlite`

When no `--journal-dir` is supplied, pure-SQLite candidate review (`review` and `mind_review`) executes inside a single `BEGIN IMMEDIATE` transaction and is permitted under both `read_write` and `shared_sqlite`. When a journal directory is bound, publisher-bound 2-phase projection stays exclusive `read_write`-only and returns `READ_ONLY_SECONDARY` under `shared_sqlite`.

### Close-before-reply lock handoff

Every CLI invocation and MCP tool call opens a handle (`open_mind` or `OpenedTenant`), performs its work, and awaits `OpenedMind::close` (or `OpenedTenant::close`) on both success and error paths before emitting its final reply. Closing the connection handle and tenant authorities before writing stdout releases the OS companion writer lock and in-process `OwnerRegistry` claim so a subsequent process reading the reply can acquire write ownership immediately without racing teardown.

### Embedded agent skill and drift guard

`mindcore --skill` prints `SKILL_MD` (`include_str!("../SKILL.md")`) verbatim to stdout and exits 0. The integration test `skill_flag_and_drift_guard` (`crates/mindcore-cli/tests/cli_and_mcp.rs`) asserts that `SKILL.md` stays aligned with `DEFAULT_MCP_TOOLS`, `ADMIN_MCP_TOOLS`, and `ALL_ENV_VARS`.

## Invariants

- `--allow-admin-writes` is flag-only; no environment variable enables administrative subcommands or MCP admin tools.
- `DEFAULT_MCP_TOOLS` and `ADMIN_MCP_TOOLS` in `crates/mindcore-cli/src/meta.rs` match `tool_registry()` in `crates/mindcore-cli/src/mcp.rs`; hidden admin tools are refused even when called directly by name.
- `mind_capture` refuses `auto_promote: true` unless `--allow-admin-writes` is passed.
- Under `shared_sqlite`, publisher-bound `review` and `capture --auto-promote` refuse instead of partially mutating state, while publisher-less Option 2a pure-SQLite `review` commits atomically in one `BEGIN IMMEDIATE`.
- `OpenedMind::close` / `OpenedTenant::close` completes on both success and error paths before the process exits or MCP writes its response line.
- `mindcore --skill` exits 0 and matches the compiled tool registry and environment variable list enforced by `skill_flag_and_drift_guard`.
- The CLI never reads ambient credentials or opens a second connection outside `mindcore-runtime`.

## Where it lives

- `crates/mindcore-cli/src/cli.rs` — `Cli`, `ConnectionArgs`, `ModeArg`, and subcommand enums (`Command`, `MindCommand`, `SubjectCommand`, `GrantCommand`, `CandidatesCommand`, `KnowledgeCommand`, `SourceCommand`).
- `crates/mindcore-cli/src/meta.rs` — `SKILL_MD`, `ALL_ENV_VARS`, `DEFAULT_MCP_TOOLS`, `ADMIN_MCP_TOOLS`, and `ENV_*` / `TOOL_*` constants.
- `crates/mindcore-cli/src/context.rs` — `TenantConfig`, `MindConfig`, `OpenedTenant`, `OpenedMind`, and `open_mind`.
- `crates/mindcore-cli/src/ops.rs` — operation wrappers including `knowledge_supersede`, `knowledge_revoke`, `capture_auto_promote`, `derive_auto_promote_key`, and `ensure_live_auto_promote_grants`.
- `crates/mindcore-cli/src/mcp.rs` — stdio JSON-RPC loop, `tool_registry()`, and admin gating.
- `crates/mindcore-cli/src/lib.rs` and `crates/mindcore-cli/src/main.rs` — dispatch and exit handling.
- `crates/mindcore-cli/SKILL.md` — embedded agent skill text printed by `mindcore --skill`.
- `crates/mindcore-cli/tests/cli_and_mcp.rs` — drift guard (`skill_flag_and_drift_guard`), least-privilege MCP, `shared_sqlite` concurrency, and recovery tests.

## Change obligations

- Adding, removing, or renaming a subcommand, flag, or `MINDCORE_*` variable updates `crates/mindcore-cli/src/cli.rs`, `crates/mindcore-cli/src/meta.rs`, `crates/mindcore-cli/SKILL.md`, and this page in the same change.
- Changing `DEFAULT_MCP_TOOLS`, `ADMIN_MCP_TOOLS`, or `tool_registry()` updates `crates/mindcore-cli/SKILL.md` and this page in the same change so `skill_flag_and_drift_guard` passes.
- Changing `SharedSqlite` write admission or close-before-reply lock handoff updates this page and `architecture/storage-ir-boundary.md` together.
