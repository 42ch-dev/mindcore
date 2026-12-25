# CLI and stdio MCP (`mindcore-cli` / `mindcore`)

`mindcore-cli` builds the standalone `mindcore` binary (`[[bin]] name = "mindcore"`): a single-binary CLI, stdio JSON-RPC 2.0 MCP server, and embedded agent skill for accessing a Mindcore tenant authority directly over SQLite and bare-Git storage.

It requires no sidecar daemon, no Unix socket, no TCP port, and no Node runtime, and links neither `libp2p` nor `spoke-connect` (it depends on `mindcore-base` and `mindcore-runtime` with `default-features = false, features = ["spoke"]`, polled on a lightweight single-threaded executor without Tokio). It runs on macOS, Linux, and Windows.

For the verbatim contract embedded in the binary, run `mindcore --skill` (source: [`crates/mindcore-cli/SKILL.md`](../crates/mindcore-cli/SKILL.md)). Package metadata and resolved dependencies live in [`Cargo.toml`](../Cargo.toml), [`crates/mindcore-cli/Cargo.toml`](../crates/mindcore-cli/Cargo.toml), and [`Cargo.lock`](../Cargo.lock).

## Install or build from a checkout

```sh
# Build the release binary
cargo build --locked --release -p mindcore-cli

# Or install `mindcore` onto Cargo's bin path
cargo install --locked --path crates/mindcore-cli
```

Confirm the installed binary matches its embedded specification:

```sh
mindcore --version
mindcore --skill
```

## Connection flags and environment variables

No credentials are accepted or read. All connection parameters can be passed as global flags (before or after the subcommand) or through `MINDCORE_*` environment variables:

| Flag | Environment variable | Required | Purpose |
| --- | --- | --- | --- |
| `--authority-root <PATH>` | `MINDCORE_AUTHORITY_ROOT` | Yes (except `--skill` / `--version`) | Root directory containing `tenants/<tenant>/authority.sqlite3`. |
| `--journal-dir <PATH>` | `MINDCORE_JOURNAL_DIR` | No | Durable journal directory used when settling staged writes (for example, `review`). |
| `--tenant <TOKEN>` | `MINDCORE_TENANT` | Yes | Tenant token matching `^[a-z0-9][a-z0-9_-]{0,62}$`. |
| `--mind-id <ID>` | `MINDCORE_MIND_ID` | Yes | Target Mind identifier (non-empty, no control characters). |
| `--principal-id <ID>` | `MINDCORE_PRINCIPAL_ID` | Yes | Authenticated principal evaluated against live SQLite grants (non-empty, no control characters). |
| `--mode <MODE>` | `MINDCORE_MODE` | No (default: `auto`) | SQLite open mode: `auto`, `read_only` (alias `read-only`), or `read_write` (alias `read-write`). |
| `--json` | — | No | Emit structured JSON on stdout and a single JSON error line on stderr. |
| `--allow-admin-writes` | — | No | **Flag-only.** Enables administrative write subcommands and MCP admin tools; never read from environment variables. |
| `--skill` | — | No | Print the embedded [`crates/mindcore-cli/SKILL.md`](../crates/mindcore-cli/SKILL.md) to stdout and exit `0`. |
| `--version` | — | No | Print the binary version and exit `0`. |

Each CLI invocation (and each MCP tool call) opens the configured tenant authority and Mind handle with `Mind::open_authenticated` without caching grants, so live SQLite grants govern every operation.

## Multi-process access modes

The `--mode` / `MINDCORE_MODE` flag maps directly onto `mindcore_runtime::OpenMode`:

- `auto` (default): opens `read_write` when uncontended; when another process holds the companion writer lock, serves `shared_sqlite` (`AccessMode::SharedSqlite`).
  - **Allowed concurrently** under `shared_sqlite` (single-tx SQLite atomic writes): `capture` / `capture_with_receipt`, `ensure_subject`, `fence_subject`, `issue_grant`, `revoke_grant`.
  - **Still `read_write`-only -> `READ_ONLY_SECONDARY` (exit `3`)**: `review` family (2-phase journal projection), 2-phase settlement of unsettled write receipts (read-only lookups via `write-receipt` / `mind_write_receipt` work without `ensure_writable()`, including under `shared_sqlite`), `knowledge put`, `adopt`, and all bare-Git/`ingest` operations.
- `read_only` (alias `read-only`): strictly `PRAGMA query_only = ON` (zero writes), never creates directories or files when a root or tenant is missing (`NOT_INITIALIZED`, exit `4`), and performs zero Git writes.
- `read_write` (alias `read-write`): requires the exclusive companion writer lock and fails with `WRITER_LOCKED` (exit `5`) if another process holds it.

See [docs/storage-compatibility.md](storage-compatibility.md) for the locking model and compatibility guarantees.

## Subcommands

### Inspection, recall, and provenance-backed capture (default least-privilege)

| Subcommand | Purpose | Key flags |
| --- | --- | --- |
| `status` | Verify authority access, effective `access_mode`, `mind_status`, `carrier_entry_id`, `collection`, and `allow_admin_writes`. | Global flags only. |
| `recall-context` | Pack a budgeted `ContextPack` of memory records and knowledge entries. | `--subject`, `--selection` (default `{"mode":"subject_all"}`; modes: `subject_all`, `shared_only`, `selected_contexts`), `--max-items` (default `20`), `--max-bytes`, `--query`, `--cursor`, `--max-tokens` (default `2048`), optional `--knowledge-reserve` (byte reserve override clamped to `--max-tokens`; defaults to a 50/50 bidirectional water-filling split when both memory and Knowledge exist, with unused bytes flowing back to memory). |
| `recall` | Recall live memory records for a subject. | `--subject`, `--selection` (default `{"mode":"subject_all"}`), `--max-items` (default `20`), `--max-bytes`, `--query`, `--cursor`. |
| `search` | Rank admitted document sections matching a query. | `--query`, `--limit` (default `10`). |
| `knowledge list` | List admitted knowledge entries (keyset-paginated when `--limit` or `--cursor` is supplied). | `--limit`, `--cursor`. |
| `knowledge get` | Fetch one knowledge entry, optionally at a pinned revision. | `--entry-id`, `--revision`. |
| `cognition` | Read derived cognition records and `MindState`. | Global flags only. |
| `source read` | Read a source document at the authorized head or a pinned version. | `--entry-id`, `--version`. |
| `source passage` | Cut a UTF-8 byte-range passage from a pinned source document version. | `--entry-id`, `--version`, `--byte-start`, `--byte-end`. |
| `capture` | Capture one memory with mandatory idempotency key and source provenance. | `--subject`, `--content` or `--content-json`, `--context`, `--kind-hint`, `--occurred-at` (RFC 3339), `--idempotency-key` (`1..=128` bytes, no control characters), and provenance via `--source-id` + `--quote-span` (JSON object) or `--extensions-json` supplying `extensions.mindcore.{source_id, quote_span}`. |

### Administrative writes (require `--allow-admin-writes` + live SQLite grants)

Without `--allow-admin-writes`, these subcommands fail with `ADMIN_WRITES_DISABLED` (exit `3`). Even with the flag set, every call is checked against live SQLite grants.

| Subcommand | Purpose | Key flags |
| --- | --- | --- |
| `review` | Settle a pending memory candidate. | `--candidate-id`, `--decision-json` or `--file`, `--idempotency-key` (requires `--journal-dir` when publishing file projections). |
| `knowledge put` | Write a knowledge entry with optional optimistic concurrency check. | `--entry-json` or `--file`, `--expected-base-revision`, `--idempotency-key`. |
| `adopt` | Adopt a shared knowledge entry from a `KnowledgeAdoptRequest`. | `--request-json` or `--file`. |
| `write-receipt` | Resolve a write receipt in the `memory`, `document`, or `knowledge` namespace. | `--kind memory\|document\|knowledge`, `--operation`, `--idempotency-key`, `--request-id`, `--digest`. |

### Server

- `mcp` — run the line-delimited JSON-RPC 2.0 MCP server over stdin/stdout until stdin reaches EOF.

## `--json` error envelope and stable exit codes

With `--json`, failures emit a single JSON line to **stderr** and leave **stdout** empty so pipelines never parse errors as data:

```json
{ "code": "CODE", "message": "human-readable message", "details": {} }
```

`details` is a JSON object when structured context is available, or `null` otherwise.

| Exit code | Meaning | Representative codes |
| --- | --- | --- |
| `1` | Internal or unexpected error | `INTERNAL_ERROR`, `OUTCOME_UNCERTAIN` |
| `2` | Invalid input or usage error | `INVALID_INPUT`, `INVALID_STATUS`, `CURSOR_INVALID` |
| `3` | Authorization or permission refusal | `NOT_AUTHORIZED`, `READ_ONLY_SECONDARY`, `ADMIN_WRITES_DISABLED`, `SUBJECT_FENCED`, `HARD_LINK_REFUSED` |
| `4` | Missing resource or uninitialized store | `NOT_FOUND`, `KNOWLEDGE_ENTRY_NOT_FOUND`, `NOT_INITIALIZED` |
| `5` | Conflict, lock, or frozen state | `IDEMPOTENCY_CONFLICT`, `REVISION_CONFLICT`, `STORED_REVISION_STALE`, `SPACE_FROZEN`, `WRITER_LOCKED`, `KNOWLEDGE_ENTRY_ALREADY_EXISTS`, `CANDIDATE_CONSUMED`, `IMPORT_CONFLICT`, `SOURCE_RETIRED`, `MIGRATION_REQUIRED` |

## `mindcore mcp` stdio JSON-RPC 2.0 server

`mindcore mcp` implements line-delimited JSON-RPC 2.0 over stdin/stdout:

- Handles `initialize`, `notifications/initialized` (notifications receive no response), `ping`, `tools/list`, and `tools/call`.
- Strips trailing `\r\n` and `\n`, so Windows CRLF framing behaves identically to POSIX LF framing.
- Writes only JSON-RPC response lines to stdout; diagnostics and errors (if any) go strictly to stderr.
- Negotiates MCP protocol version against the supported list (`2025-06-18`, `2025-03-26`, `2024-11-05`), defaulting to `2024-11-05`.
- Returns tool successes with `isError: false` and structured failures with `isError: true` carrying the same JSON error envelope in `content[0].text`.

### Default least-privilege tools (always exposed in `tools/list`)

1. `mind_status`
2. `mind_recall_context`
3. `mind_recall`
4. `mind_search`
5. `mind_knowledge_list`
6. `mind_knowledge_get`
7. `mind_cognition_read`
8. `mind_read_source`
9. `mind_source_passage`
10. `mind_capture` — strictly requires `subject`, `content`, `idempotency_key`, and `extensions.mindcore.{source_id, quote_span}`

### Opt-in admin write tools (require `--allow-admin-writes`)

Hidden from `tools/list` and refused on `tools/call` with `ADMIN_WRITES_DISABLED` unless `--allow-admin-writes` is passed on the command line. Every call is still checked against live SQLite grants inside Mindcore:

1. `mind_review`
2. `mind_knowledge_put`
3. `mind_adopt`
4. `mind_write_receipt`

### Example MCP client configuration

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

## Quick workflow

```sh
export MINDCORE_AUTHORITY_ROOT=/path/to/authority
export MINDCORE_TENANT=acme
export MINDCORE_MIND_ID=mind_project
export MINDCORE_PRINCIPAL_ID=agent_worker

mindcore status --json
mindcore recall-context --subject subj_project --query "release policy" --max-tokens 2048 --json
mindcore capture \
  --subject subj_project \
  --content "Track 2 CLI shipped with CRLF-safe stdio MCP framing." \
  --idempotency-key cap-001 \
  --source-id docs/cli-mcp \
  --quote-span '{"byte_start":0,"byte_end":53}' \
  --json
```

## Agent skill

- `.agents/skills/mindcore/SKILL.md` is a thin repository entry point that directs agents to run `mindcore --skill` so instructions never drift from the installed binary.
- [`crates/mindcore-cli/SKILL.md`](../crates/mindcore-cli/SKILL.md) is the embedded source returned verbatim by `mindcore --skill`, guarded by automated drift tests in `crates/mindcore-cli`.
