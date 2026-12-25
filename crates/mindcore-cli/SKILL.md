# `mindcore` — Single-Binary Mindcore CLI & stdio MCP Server

`mindcore` is the standalone CLI, stdio JSON-RPC 2.0 MCP server, and embedded agent skill for interacting directly with a Mindcore tenant authority over SQLite + bare-Git storage (no sidecar daemon, no Node runtime, no network transport).

Run `mindcore --skill` at any time to print this exact embedded specification from the running binary.

## Environment Variables & Global Flags

No credentials are accepted or read. All connection parameters may be supplied as flags (before or after the subcommand) or via `MINDCORE_*` environment variables:

| Flag | Environment Variable | Required | Description |
| --- | --- | --- | --- |
| `--authority-root <PATH>` | `MINDCORE_AUTHORITY_ROOT` | Yes (except `--skill` / `--version`) | Root directory containing `tenants/<tenant>/authority.sqlite3`. |
| `--journal-dir <PATH>` | `MINDCORE_JOURNAL_DIR` | No | Durable journal directory used when settling staged writes (e.g. `review`). |
| `--tenant <TOKEN>` | `MINDCORE_TENANT` | Yes | Tenant token matching `^[a-z0-9][a-z0-9_-]{0,62}$`. |
| `--mind-id <ID>` | `MINDCORE_MIND_ID` | Yes | Target Mind identifier. |
| `--principal-id <ID>` | `MINDCORE_PRINCIPAL_ID` | Yes | Authenticated principal identifier evaluated against live SQLite grants. |
| `--mode <MODE>` | `MINDCORE_MODE` | No (default: `auto`) | SQLite open mode: `auto`, `read_only` (`read-only`), or `read_write` (`read-write`). |
| `--json` | — | No | Emit structured JSON on stdout and structured JSON errors on stderr. |
| `--allow-admin-writes` | — | No | **Flag-only.** Explicitly enables admin write subcommands and MCP admin tools. |
| `--skill` | — | No | Print this embedded `SKILL.md` to stdout and exit `0`. |
| `--version` | — | No | Print the binary version and exit `0`. |

## Multi-Process Concurrency Semantics

- `auto` (default): opens `read_write` when uncontended; when another process holds the companion writer lock, serves `shared_sqlite` (`AccessMode::SharedSqlite`).
  - **Allowed concurrently** under `shared_sqlite` (single-tx SQLite atomic writes): `capture` / `capture_with_receipt`, `ensure_subject`, `fence_subject`, `issue_grant`, `revoke_grant`.
  - **Still `read_write`-only -> `READ_ONLY_SECONDARY` (exit `3`)**: `review` family (2-phase journal projection), 2-phase settlement of unsettled write receipts (read-only lookups via `write-receipt` / `mind_write_receipt` work without `ensure_writable()`, including under `shared_sqlite`), `knowledge put`, `adopt`, and all bare-Git/`ingest` operations.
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
| `5` | Conflict / lock / frozen state | `IDEMPOTENCY_CONFLICT`, `REVISION_CONFLICT`, `STORED_REVISION_STALE`, `SPACE_FROZEN`, `WRITER_LOCKED`, `KNOWLEDGE_ENTRY_ALREADY_EXISTS`, `CANDIDATE_CONSUMED`, `MIGRATION_REQUIRED` |

## CLI Subcommands

### Inspection & Recall (default least-privilege)

- `status` — verify authority access, effective `access_mode`, `mind_status`, and `carrier_entry_id`.
- `recall-context` — pack a budgeted `ContextPack` (`--subject`, `--selection` default `{"mode":"subject_all"}` (modes: `subject_all`, `shared_only`, `selected_contexts`), `--max-items`, `--max-bytes`, `--query`, `--cursor`, `--max-tokens`, optional `--knowledge-reserve`). When both memory and Knowledge exist, budgeting defaults to a 50/50 bidirectional water-filling split; `--knowledge-reserve` overrides the Knowledge byte reserve (clamped to `--max-tokens`), and unused bytes flow back to memory.
- `recall` — recall live memory records for a subject (`--subject`, `--selection` default `{"mode":"subject_all"}`, `--max-items`, `--max-bytes`, `--query`, `--cursor`).
- `search` — rank admitted document sections (`--query`, `--limit`).
- `knowledge list` — list admitted knowledge entries (keyset-paginated when `--limit` or `--cursor` is provided).
- `knowledge get` — fetch one knowledge entry (`--entry-id`, optional `--revision`).
- `cognition` — read derived cognition records and `MindState`.
- `source read` — read a source document (`--entry-id`, optional `--version`).
- `source passage` — cut a UTF-8 byte-range passage (`--entry-id`, `--version`, `--byte-start`, `--byte-end`).
- `capture` — capture one memory with **mandatory** `--idempotency-key` (1..=128 bytes, no control chars) and provenance (`--source-id` + `--quote-span` JSON object, or `extensions.mindcore.{source_id, quote_span}` via `--extensions-json`).

### Administrative Writes (require explicit `--allow-admin-writes` + live SQLite grants)

- `review` — settle a pending memory candidate (`--candidate-id`, `--decision-json` or `--file`, `--idempotency-key`). Requires `--journal-dir` when publishing file projections.
- `knowledge put` — write a knowledge entry (`--entry-json` or `--file`, optional `--expected-base-revision`, `--idempotency-key`).
- `adopt` — adopt a shared knowledge entry (`--request-json` or `--file`).
- `write-receipt` — resolve a write receipt (`--kind memory|document|knowledge`, `--operation`/`--idempotency-key` or `--request-id`/`--digest`).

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
7. `mind_cognition_read`
8. `mind_read_source`
9. `mind_source_passage`
10. `mind_capture` — strictly requires `idempotency_key` and `extensions.mindcore.{source_id, quote_span}`

### Admin Write Tools (hidden from `tools/list` and refused on `tools/call` unless `--allow-admin-writes`)

1. `mind_review`
2. `mind_knowledge_put`
3. `mind_adopt`
4. `mind_write_receipt`

Every admin call is still checked against live SQLite grants inside Mindcore.

## Agent Workflow Examples (`hc` / `orche` / `pm`)

### 1. Preflight check before a task

```sh
export MINDCORE_AUTHORITY_ROOT=/path/to/authority
export MINDCORE_TENANT=acme
export MINDCORE_MIND_ID=mind_project
export MINDCORE_PRINCIPAL_ID=agent_pm

mindcore status --json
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
  --content "Track 2 CLI shipped with CRLF-safe stdio MCP framing." \
  --idempotency-key cap-track2-001 \
  --source-id docs/track2 \
  --quote-span '{"byte_start":0,"byte_end":53}' \
  --json
```

### 4. Register as an MCP server (least-privilege by default)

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
