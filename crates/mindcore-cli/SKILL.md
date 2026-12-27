# `mindcore` — Single-Binary Mindcore CLI & stdio MCP Server

`mindcore` is the standalone CLI, stdio JSON-RPC 2.0 MCP server, and embedded agent skill for interacting directly with a Mindcore tenant authority over SQLite + bare-Git storage (no sidecar daemon, no Node runtime, no network transport).

Run `mindcore --skill` at any time to print this exact embedded specification from the running binary.

## Environment Variables & Global Flags

No credentials are accepted or read. All connection parameters may be supplied as flags (before or after the subcommand) or via `MINDCORE_*` environment variables:

| Flag | Environment Variable | Required | Description |
| --- | --- | --- | --- |
| `--authority-root <PATH>` | `MINDCORE_AUTHORITY_ROOT` | Yes (except `--skill` / `--version`) | Root directory containing `tenants/<tenant>/authority.sqlite3`. |
| `--journal-dir <PATH>` | `MINDCORE_JOURNAL_DIR` | No | Durable journal directory used when settling staged writes (e.g. `review`). |
| `--tenant <TOKEN>` | `MINDCORE_TENANT` | Yes (except `--skill` / `--version`) | Tenant token matching `^[a-z0-9][a-z0-9_-]{0,62}$`. |
| `--mind-id <ID>` | `MINDCORE_MIND_ID` | Yes (except `mind create` / `mind list` / `--skill` / `--version`) | Target Mind identifier (required by `init`). |
| `--principal-id <ID>` | `MINDCORE_PRINCIPAL_ID` | Yes (except `--skill` / `--version`) | Authenticated principal identifier evaluated against live SQLite grants. |
| `--mode <MODE>` | `MINDCORE_MODE` | No (default: `auto`) | SQLite open mode: `auto`, `read_only` (`read-only`), or `read_write` (`read-write`). |
| `--json` | — | No | Emit structured JSON on stdout and structured JSON errors on stderr. |
| `--allow-admin-writes` | — | No | **Flag-only.** Explicitly enables admin write subcommands and MCP admin tools. |
| `--skill` | — | No | Print this embedded `SKILL.md` to stdout and exit `0`. |
| `--version` | — | No | Print the binary version and exit `0`. |

## Multi-Process Concurrency Semantics

- `auto` (default): opens `read_write` when uncontended; when another process holds the companion writer lock, serves `shared_sqlite` (`AccessMode::SharedSqlite`).
  - **Allowed concurrently** under `shared_sqlite` (single-tx SQLite atomic writes): `capture` / `capture_with_receipt`, `ensure_subject`, `fence_subject`, `issue_grant`, `revoke_grant`, and pure-SQLite `review` / `capture --auto-promote` / `mind_capture` (`auto_promote: true`) **when `--journal-dir` is omitted** (gated by live `review` grant; `capture --auto-promote` also checks live `records_write`).
  - **Still `read_write`-only -> `READ_ONLY_SECONDARY` (exit `3`)**: `mind create`, `review` / `capture --auto-promote` / `mind_capture` (`auto_promote: true`) **when `--journal-dir` is attached** (2-phase file projection), 2-phase settlement of unsettled write receipts (read-only lookups via `write-receipt` / `mind_write_receipt` work in `shared_sqlite` and `read_only` modes without exclusive `read_write` ownership, still requiring `--allow-admin-writes` and live grants), `knowledge put`, `knowledge supersede`, `knowledge revoke`, `adopt`, and all bare-Git/`ingest` operations.
- `read_only`: strictly `PRAGMA query_only = ON` (zero writes), never creates directories or files on missing roots/tenants (fails with `NOT_INITIALIZED`, exit `4`), and performs zero Git writes.
- `read_write`: requires exclusive writer lock; fails with `WRITER_LOCKED` (exit `5`) if contended.

## Error Format & Stable Exit Codes

With `--json`, errors are written as a single JSON line to **stderr** (stdout remains empty so pipelines never parse errors as data):

```json
{ "code": "CODE", "message": "human-readable message", "details": {} }
```

| Exit Code | Meaning | Representative Codes |
| --- | --- | --- |
| `1` | Internal / unexpected error | `INTERNAL_ERROR`, `OUTCOME_UNCERTAIN` |
| `2` | Invalid input / usage error | `INVALID_INPUT`, `INVALID_STATUS`, `CURSOR_INVALID` |
| `3` | Authorization / permission refusal | `NOT_AUTHORIZED`, `READ_ONLY_SECONDARY`, `ADMIN_WRITES_DISABLED`, `SUBJECT_FENCED`, `HARD_LINK_REFUSED` |
| `4` | Missing resource / uninitialized store | `NOT_FOUND`, `KNOWLEDGE_ENTRY_NOT_FOUND`, `NOT_INITIALIZED` |
| `5` | Conflict / lock / frozen state | `IDEMPOTENCY_CONFLICT`, `REVISION_CONFLICT`, `STORED_REVISION_STALE`, `SPACE_FROZEN`, `WRITER_LOCKED`, `KNOWLEDGE_ENTRY_ALREADY_EXISTS`, `CANDIDATE_CONSUMED`, `IMPORT_CONFLICT`, `SOURCE_RETIRED`, `MIGRATION_REQUIRED` |

## CLI Subcommands

### Truthful Capability Advertisement & Host Composition

The default `mindcore` binary installs no reasoning provider, so it exposes only lightweight persistence, retrieval, document, and lifecycle capabilities. Capability-gated commands and tools are advertised only by a host-composed binary that installs the matching provider; on the default binary they are absent from `--help`, `--skill`, and `tools/list`, and invoking one returns `CAPABILITY_UNAVAILABLE` when the command is compiled in, an unrecognized-subcommand `INVALID_INPUT` error when its Cargo feature is absent, or `Unknown tool` over MCP. Document `search` is embedder-aware: with an injected `Embedder` it ranks lexically plus by vector and falls back to lexical ranking when no embedder is installed or the embedder is unavailable.

Downstream consumers compose their own CLI + stdio MCP binary through the `mindcore-cli` library (`MindcoreCliBuilder` / `MindcoreApp`): inject `MindProviders` (`embedder`, `reasoner`, `policy_hook`, `lens`), optional `IngestProviders`, `AdoptionRoute`, `HostServices`, custom server name/version, an MCP executable command, a skill addendum, and custom MCP tool handlers. Advertise-only-what-is-installed rules:

- Injecting a `Reasoner` unlocks its settlement CLI commands and MCP tools, and `--skill` appends the matching capability section (settlement requires a configured `--journal-dir` / `MINDCORE_JOURNAL_DIR` journal publisher).
- Injecting a `Reasoner` with the opt-in `deliberation` Cargo feature additionally unlocks its deliberation commands and tools (still 100% network-free; settlement requires the same journal publisher).
- Injecting an `Embedder` makes `recall-context` hybrid-rank memory (embedder + optional reasoner permutation), makes `frame` embed its retrieval text into the runtime's hybrid section retrieval, and makes `search` run hybrid ranking; without an embedder, `search` falls back to lexical ranking.

### Lifecycle Bootstrap, Inspection & Recall (default least-privilege)

- `init` — idempotently create the authority root, tenant, Mind (uses global `--mind-id`), and default subject (`--subject`, default `default`; optional `--display-name`), and emit a copy-ready, credential-free MCP client configuration JSON (`mcp_config`).
- `mind create` — create a new Mind in the tenant authority (uses global `--mind-id` if provided, optional `--display-name`; activates the tenant idempotently; requires `read_write` access mode). Does not require a pre-existing Mind.
- `mind list` — list Minds visible to `--principal-id` (does not require `--mind-id`).
- `mind get` — read metadata for a single Mind (uses global `--mind-id`).
- `subject ensure` — idempotently get or create a subject (`--subject`, optional `--kind-ns` + `--kind-id`). Gated by live SQLite `capture` or `admin` grant (does not require `--allow-admin-writes`).
- `grant list` — list grants visible to `--principal-id` (admin sees all; others see own; optional `--grantee`, `--subject`, `--limit`, `--cursor`).
- `candidates list` — list memory candidates for a subject (`--subject`, optional `--status pending|consumed`, `--limit`, `--cursor`; requires live `review` grant).
- `frame` — assemble a deterministic `MindFrame` via the authenticated frame composition (`--request-json` / `--file` for full replay, or ergonomic flags requiring `--subject` with optional `--query`, `--budget`, `--counterparty-id`, `--scene-ctx`, `--selection`, `--max-items`, `--k`, `--per-document-cap`, `--min-reserve`, `--now`, `--host-ext-json`, `--watermark-json`).
- `status` — verify authority access, effective `access_mode`, `mind_status`, and `carrier_entry_id`.
- `recall-context` — pack a budgeted `ContextPack` (`--subject`, `--selection` default `{"mode":"subject_all"}` (modes: `subject_all`, `shared_only`, `selected_contexts`), `--max-items`, `--max-bytes`, `--query`, `--cursor`, `--max-tokens`, optional `--knowledge-reserve`). When both memory and Knowledge exist, budgeting defaults to a 50/50 bidirectional water-filling split; `--knowledge-reserve` overrides the Knowledge byte reserve (clamped to `--max-tokens`), and unused bytes flow back to memory.
- `recall` — recall live memory records for a subject (`--subject`, `--selection` default `{"mode":"subject_all"}`, `--max-items`, `--max-bytes`, `--query`, `--cursor`).
- `search` — rank admitted document sections (`--query`, `--limit`); hybrid when an `Embedder` is installed, lexical fallback otherwise.
- `knowledge list` — list admitted knowledge entries (keyset-paginated when `--limit` or `--cursor` is provided; `--cursor` without `--limit` defaults page size to `50`).
- `knowledge get` — fetch one knowledge entry (`--entry-id`, optional `--revision`).
- `knowledge retired` — list retired (superseded or revoked) knowledge entries (`--limit` default `50`, `1..=512`, optional opaque `kr1.` `--cursor`); output carries `entries` and `next_cursor`.
- `knowledge history` — walk one entry's persisted supersession history chain (`--entry-id`); output carries `entry_id`, `nodes`, `cycle`, and `truncated`.
- `cognition` — read derived cognition records and `MindState`.
- `source read` — read a source document (`--entry-id`, optional `--version`).
- `source passage` — cut a UTF-8 byte-range passage (`--entry-id`, `--version`, `--byte-start`, `--byte-end`).
- `capture` — capture one memory with **mandatory** `--idempotency-key` (1..=128 bytes, no control chars) and typed provenance. `--source-kind` defaults to `document_span` (`--source-id` + `--quote-span` JSON object); `conversation_ref` takes `--source-ref conversation_id:turn_id:message_id` (or a JSON object with `conversation_id`, `turn_id`, `message_id`); `manual_note` takes `--source-ref author_id:note` (first `:` splits; note may contain colons, or a JSON object with `author_id`, `note`). Non-document kinds refuse `--source-id`/`--quote-span` and byte fields (`INVALID_INPUT`, never forge byte spans). Non-document `--source-kind` accepts complete `extensions.mindcore` members for the same `provenance_kind` without `--source-ref`; a conflicting `provenance_kind` is refused (`INVALID_INPUT`). `--extensions-json` passes through an extension object with `extensions.mindcore` typed provenance. Default stays pending. Opt-in `--auto-promote` immediately promotes captured candidate(s), requires `--allow-admin-writes`, pre-checks live `review` + `records_write` grants before capturing (no dangling pending candidate on missing grant), runs in `read_write` and pure-SQLite `shared_sqlite` (when `--journal-dir` is omitted), and refuses `READ_ONLY_SECONDARY` in `read_only` or when `--journal-dir` is attached in `shared_sqlite`.

### Administrative Writes (require explicit `--allow-admin-writes` + live SQLite grants)

- `grant issue` — issue a grant (`--grantee`, `--capability` repeatable/comma-separated, optional `--subject`, `--context-id` repeatable/comma-separated, `--shared-access` requiring at least one `--context-id`, `--expires-at`, `--idempotency-key`).
- `grant revoke` — revoke a grant (`--grant-id`, `--expected-revision`, `--idempotency-key`).
- `review` — settle a pending memory candidate (`--candidate-id`, `--decision-json` or `--file`, `--idempotency-key`). Runs in `read_write` or pure-SQLite `shared_sqlite` when `--journal-dir` is omitted; attaching `--journal-dir` in `shared_sqlite` refuses `READ_ONLY_SECONDARY` (exit `3`).
- `knowledge put` — write a knowledge entry (`--entry-json` or `--file`, optional `--expected-base-revision`, `--idempotency-key`).
- `knowledge supersede` — mark a live knowledge entry superseded by another live entry (`--entry-id`, `--expected-base-revision`, `--superseding-entry-id`, `--idempotency-key`). Refuses carriers, reserved document entries, missing/retired entries, and stale revisions (`STORED_REVISION_STALE`).
- `knowledge revoke` — withdraw a live knowledge entry without a successor (`--entry-id`, optional `--expected-base-revision`, `--idempotency-key`). Refuses carriers, reserved document entries, missing/retired entries, and stale revisions (`STORED_REVISION_STALE`).
- `adopt` — adopt a shared knowledge entry (`--request-json` or `--file`).
- `write-receipt` — resolve a write receipt (`--kind memory|document|knowledge`, `--operation`/`--idempotency-key` or `--request-id`/`--digest`).
- `source write` — write one bare-Git source document (`spec.*`) searchable by `search` and readable via `source read`/`source passage` (`--entry-id`, `--text` or `--file`, optional `--expected-base-revision`, `--request-id`).
- `source import` — import one or more UTF-8 source files as a create-only batch (`--batch-id`, repeatable `--file`).
- `memory update` — update one live memory record's content (`--record-id`, `--expected-revision`, `--idempotency-key`, `--content-json` or `--file` content JSON object; requires live `records_write`).
- `memory delete` — tombstone one live memory record (`--record-id`, `--expected-revision`, `--idempotency-key`, optional `--reason`; requires live `records_write`).

### MCP Server

- `mcp` — run the line-delimited JSON-RPC 2.0 MCP server over stdin/stdout until EOF.
  - Handles `initialize`, `notifications/initialized`, `ping`, `tools/list`, `tools/call`.
  - Strips trailing `\r\n` and `\n` so Windows CRLF stdio framing works identically to POSIX LF.
  - Logs (if any) go strictly to stderr; stdout emits only JSON-RPC response lines.

## MCP Tool Surface

### Default Least-Privilege Tools (always exposed in `tools/list`)

1. `mind_status`
2. `mind_recall_context`
3. `mind_recall`
4. `mind_search`
5. `mind_knowledge_list`
6. `mind_knowledge_get`
7. `mind_knowledge_retired` — list retired knowledge entries (`limit` default `50`, `1..=512`, optional `cursor`; mirrors CLI `knowledge retired`)
8. `mind_knowledge_history` — walk one entry's supersession history chain (`entry_id`; mirrors CLI `knowledge history`)
9. `mind_cognition_read`
10. `mind_frame` — accepts either a complete `request` object or ergonomic fields starting with `subject`
11. `mind_read_source`
12. `mind_source_passage`
13. `mind_capture` — requires `idempotency_key` and typed provenance (`source_kind` default `document_span` with `extensions.mindcore.{source_id, quote_span}`, or `conversation_ref`/`manual_note` with `source_ref`, JSON, or complete `extensions.mindcore` members for the same `provenance_kind` without `source_ref`; conflicting `provenance_kind` and byte fields for non-document kinds are refused); optional `auto_promote` boolean (default `false`) requires `--allow-admin-writes`, live `review` + `records_write` grants, runs in `read_write` or pure-SQLite `shared_sqlite` (no `--journal-dir`), and refuses `READ_ONLY_SECONDARY` in `read_only` or when `--journal-dir` is attached in `shared_sqlite`
14. `mind_candidates_list` — list memory candidates for a subject (`subject`, optional `status` `pending|consumed`, `limit`, `cursor`; requires live `review` grant; mirrors CLI `candidates list`)

### Admin Write Tools (hidden from `tools/list` and refused on `tools/call` unless `--allow-admin-writes`)

1. `mind_review`
2. `mind_knowledge_put`
3. `mind_knowledge_supersede`
4. `mind_knowledge_revoke`
5. `mind_adopt`
6. `mind_write_receipt`
7. `mind_source_write` — write one bare-Git source document (`entry_id` starting `spec.`, exact UTF-8 `content`, `request_id`, optional `expected_base_revision`)
8. `mind_memory_update` — update one live memory record's content (`record_id`, `expected_revision`, `idempotency_key`, `content` JSON object; requires live `records_write`; mirrors CLI `memory update`)
9. `mind_memory_delete` — tombstone one live memory record (`record_id`, `expected_revision`, `idempotency_key`, optional `reason`; requires live `records_write`; mirrors CLI `memory delete`)

Every admin call is still checked against live SQLite grants inside Mindcore. Capability-gated tools installed by a host-composed binary are likewise checked against live SQLite grants; this default binary advertises none of them.

## Agent Workflow Examples

### 1. Initialize an authority and preflight

```sh
export MINDCORE_AUTHORITY_ROOT=/path/to/authority
export MINDCORE_TENANT=acme
export MINDCORE_MIND_ID=mind_project
export MINDCORE_PRINCIPAL_ID=agent_pm

mindcore init --json
mindcore status --json
```

### 1b. Write a source document (admin write)

```sh
mindcore --allow-admin-writes source write \
  --entry-id spec.policy \
  --text "# Policy\n\nConcurrent WAL reads stay lock-free.\n" \
  --request-id src-write-1 --json
```

### 2. Recall context and search admitted docs

```sh
mindcore recall-context --subject subj_project --query "release policy" --max-tokens 2048 --json
mindcore search --query "concurrency" --limit 5 --json
mindcore source passage --entry-id spec.policy --version 1 --byte-start 0 --byte-end 180 --json
```

### 3. Capture provenance-backed memory idempotently

```sh
mindcore capture \
  --subject subj_project \
  --content "Mindcore CLI uses CRLF-safe stdio MCP framing." \
  --idempotency-key cap-001 \
  --source-id docs/cli-mcp \
  --quote-span '{"byte_start":0,"byte_end":46}' \
  --json
```

### 4. Inspect candidates before review

```sh
mindcore candidates list --subject subj_project --status pending --json
# MCP parity: call `mind_candidates_list` with the same arguments.
```

### 5. Register as an MCP server (least-privilege by default)

```json
{
  "mcpServers": {
    "mindcore": {
      "command": "mindcore",
      "args": ["mcp"],
      "env": {
        "MINDCORE_AUTHORITY_ROOT": "/path/to/authority",
        "MINDCORE_TENANT": "acme",
        "MINDCORE_MIND_ID": "mind_project",
        "MINDCORE_PRINCIPAL_ID": "agent_worker",
        "MINDCORE_MODE": "auto"
      }
    }
  }
}
```

`mindcore init --json` prints this exact `mcp_config` object prepopulated with your authority root, tenant, Mind, principal, configured journal directory, and mode (zero credentials).
