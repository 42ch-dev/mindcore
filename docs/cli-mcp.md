# Use the CLI and stdio MCP server

Use `mindcore` (built by the `mindcore-cli` crate) to access a Mindcore tenant authority directly over SQLite and bare-Git storage.
The single binary runs a CLI, a stdio JSON-RPC 2.0 MCP server, and an embedded agent skill.

It needs no sidecar daemon, Unix socket, TCP port, or Node runtime.
It links neither `libp2p`, `spoke-connect`, any HTTP client, nor Tokio, because it depends on `mindcore-base` and `mindcore-runtime` with `default-features = false, features = ["spoke"]` and polls on a single-threaded executor.
The default build stays 100% network-free; the opt-in `embed` Cargo feature (not in `default`) adds an OpenAI-compatible HTTP embedder (`mindcore-embed`) and the `reindex` command plus `mind_reindex_vectors` tool.
The binary runs on macOS, Linux, and Windows.
The same crate is a composable Rust library: downstream consumers build their own CLI and stdio MCP binary with `MindcoreCliBuilder` / `MindcoreApp` and inject providers, server identity, a skill addendum, and custom MCP tools (see [Compose your own CLI and MCP binary](#compose-your-own-cli-and-mcp-binary)).

To print the embedded contract, run `mindcore --skill` (source in [`crates/mindcore-cli/SKILL.md`](../crates/mindcore-cli/SKILL.md); the default build prints it verbatim, while a configured `embed` build or composed binary appends capability sections from pure configuration without network I/O).
Read the [Mindcore CLI specification](../.agents/specs/applications/mindcore-cli.md) for the normative contract on flags, exit codes, subcommands, library composition, and MCP configuration.
Package metadata and resolved dependencies live in [`Cargo.toml`](../Cargo.toml), [`crates/mindcore-cli/Cargo.toml`](../crates/mindcore-cli/Cargo.toml), and [`Cargo.lock`](../Cargo.lock).

## Install

Install `mindcore` from crates.io onto Cargo's bin path:

```sh
cargo install mindcore-cli
```

From a checkout of this repository, build the release binary or install from the local path instead:

```sh
# Build the release binary
cargo build --locked --release -p mindcore-cli

# Or install `mindcore` onto Cargo's bin path from the checkout
cargo install --locked --path crates/mindcore-cli
```

Confirm the installed binary and print its embedded specification.

```sh
mindcore --version
mindcore --skill
```

## Configure connection flags and environment variables

`mindcore` accepts and reads no credentials.
Pass connection parameters as global flags (before or after the subcommand) or set `MINDCORE_*` environment variables.

| Flag | Environment variable | Required | Purpose |
| --- | --- | --- | --- |
| `--authority-root <PATH>` | `MINDCORE_AUTHORITY_ROOT` | Yes (except with `--skill` or `--version`) | Root directory containing `tenants/<tenant>/authority.sqlite3`. |
| `--journal-dir <PATH>` | `MINDCORE_JOURNAL_DIR` | No | Durable journal directory used when settling staged writes such as `review`. |
| `--tenant <TOKEN>` | `MINDCORE_TENANT` | Yes (except with `--skill` or `--version`) | Tenant token matching `^[a-z0-9][a-z0-9_-]{0,62}$`. |
| `--mind-id <ID>` | `MINDCORE_MIND_ID` | Yes (except `mind create`, `mind list`, `--skill`, or `--version`) | Target Mind identifier (non-empty, no control characters). `init` requires it. |
| `--principal-id <ID>` | `MINDCORE_PRINCIPAL_ID` | Yes (except with `--skill` or `--version`) | Authenticated principal checked against live SQLite grants (non-empty, no control characters). |
| `--mode <MODE>` | `MINDCORE_MODE` | No (default `auto`) | SQLite open mode, set to `auto`, `read_only` (alias `read-only`), or `read_write` (alias `read-write`). |
| `--embed-endpoint <URL>` | `MINDCORE_EMBED_ENDPOINT` | No (only with `--features embed`) | Opt-in, non-credential OpenAI-compatible embeddings endpoint. Requires `--embed-model`; partial configuration returns `INVALID_INPUT`. |
| `--embed-model <NAME>` | `MINDCORE_EMBED_MODEL` | No (only with `--features embed`) | Opt-in, non-credential embedding model name. Requires `--embed-endpoint`. |
| `--json` | None | No | Emit structured JSON on stdout and a single JSON error line on stderr. |
| `--allow-admin-writes` | None | No | **Flag-only.** Enables administrative write subcommands and MCP admin tools. Never read from environment variables. |
| `--skill` | None | No | Print the embedded [`crates/mindcore-cli/SKILL.md`](../crates/mindcore-cli/SKILL.md) to stdout and exit `0` (appends capability sections for installed/configured capabilities; never performs network I/O). |
| `--version` | None | No | Print the binary version and exit `0`. |

`MINDCORE_EMBED_ENDPOINT` and `MINDCORE_EMBED_MODEL` exist only in builds compiled with `--features embed` and configure a non-credential embedder; no API key or other credential is accepted.
Each Mind-scoped CLI subcommand and MCP tool call opens the tenant authority and Mind handle with `Mind::open_authenticated`.
Tenant-level `mind create`, `mind list`, and `mind get` operate directly via `minds::{create, list, get}`.
Grants are never cached, so live SQLite grants govern every operation.

## Choose a multi-process access mode

The `--mode` flag and `MINDCORE_MODE` variable map directly to `mindcore_runtime::OpenMode`.

- `auto` (default) opens `read_write` when uncontended.
  If an in-process `ReadWrite` owner already holds the database (`AlreadyOpen`) or another process holds the companion writer lock (`WriterLocked`), it falls back to `shared_sqlite` (`AccessMode::SharedSqlite`).
  Under `shared_sqlite`, single-transaction SQLite atomic writes still run concurrently, including `capture`, `capture_with_receipt`, `ensure_subject`, `fence_subject`, `issue_grant`, and `revoke_grant`.
  Pure-SQLite `review`, `capture --auto-promote`, and `mind_capture` with `auto_promote: true` also run concurrently under `shared_sqlite` when `--journal-dir` is omitted (gated by live `review` grant; `capture --auto-promote` also requires live `records_write`).
  Read-only receipt lookups via `write-receipt` and `mind_write_receipt` also work in `shared_sqlite` and `read_only` modes without exclusive `read_write` ownership (still requiring `--allow-admin-writes` and live grants).
  Operations that require `read_write` fail with `READ_ONLY_SECONDARY` (exit `3`).
  Those operations are `mind create`, `review` / `capture --auto-promote` / `mind_capture` with `auto_promote: true` when `--journal-dir` is attached (two-phase file projection), two-phase settlement of unsettled write receipts, publisher-bound `memory update` / `memory delete` (pure-SQLite updates and deletions settle under `shared_sqlite` when `--journal-dir` is omitted), `knowledge put`, `knowledge supersede`, `knowledge revoke`, `adopt`, and all bare-Git and `ingest` operations.
- `read_only` (alias `read-only`) sets `PRAGMA query_only = ON` and performs no SQLite or Git writes.
  It never creates directories or files when a root or tenant is missing, and fails with `NOT_INITIALIZED` (exit `4`).
- `read_write` (alias `read-write`) requires the exclusive companion writer lock.
  It fails with `WRITER_LOCKED` (exit `5`) if another process holds the lock.

See [storage-compatibility.md](storage-compatibility.md) for the locking model and compatibility guarantees.

## Run subcommands

Choose a subcommand based on whether the task reads data, captures provenance-backed memory, performs an administrative write, or starts the MCP server.

### Lifecycle bootstrap, inspection, recall, and provenance-backed capture

These subcommands run under default least-privilege settings.
`init`, `mind create`, and `mind list` operate at the tenant authority level.
`init` requires `--mind-id`; `mind create` uses the global `--mind-id` when provided and generates one otherwise.

| Subcommand | Purpose | Key flags |
| --- | --- | --- |
| `init` | Idempotently create the authority root, tenant, Mind, and default subject, then print a copy-ready credential-free MCP client configuration (`mcp_config`). Re-running reports `mind_created: false` with the same config. | Required global `--mind-id`; `--subject` (default `default`), optional `--display-name`. |
| `mind create` | Create a new Mind in the tenant authority and activate the tenant idempotently (requires `read_write`). | Optional global `--mind-id`, optional `--display-name`. |
| `mind list` | List Minds visible to `--principal-id`. | Global flags (no `--mind-id` required). |
| `mind get` | Read metadata for a single Mind. | Global `--mind-id`. |
| `subject ensure` | Idempotently get or create a subject (gated by live SQLite `capture` or `admin` grant). | `--subject`, optional paired `--kind-ns` and `--kind-id`. |
| `grant list` | List grants visible to `--principal-id` (admin sees all; others see own). | `--grantee`, `--subject`, `--limit`, `--cursor`. |
| `candidates list` | List memory candidates awaiting review (requires live `review` grant). | `--subject`, `--status pending\|consumed`, `--limit`, `--cursor`. |
| `frame` | Assemble a deterministic `MindFrame` via the authenticated frame composition. | `--request-json` or `--file` (complete replay payload), or ergonomic flags: `--subject`, `--counterparty-id`, `--scene-ctx`, `--query`, `--selection`, `--max-items`, `--k`, `--per-document-cap`, `--budget`, `--min-reserve`, `--now`, `--host-ext-json`, `--watermark-json`. |
| `status` | Verify authority access, effective `access_mode`, `mind_status`, `carrier_entry_id`, `collection`, and `allow_admin_writes`. | Global flags only. |
| `recall-context` | Pack a budgeted `ContextPack` of memory records and knowledge entries; the registered cognition carrier is excluded from the Knowledge slot and token charge. | `--subject`, `--selection` (default `{"mode":"subject_all"}`, with modes `subject_all`, `shared_only`, and `selected_contexts`), `--max-items` (default `20`), `--max-bytes`, `--query`, `--cursor`, `--max-tokens` (default `2048`), and optional `--knowledge-reserve` (byte reserve clamped to `--max-tokens`. Defaults to an equal bidirectional water-filling split, half to memory and half to Knowledge, when both exist, and unused bytes flow back to memory). |
| `recall` | Recall live memory records for a subject. | `--subject`, `--selection` (default `{"mode":"subject_all"}`), `--max-items` (default `20`), `--max-bytes`, `--query`, `--cursor`. |
| `search` | Rank admitted document sections matching a query; hybrid ranking when an `Embedder` is installed, lexical fallback otherwise. | `--query`, `--limit` (default `10`). |
| `knowledge list` | List admitted knowledge entries, with keyset pagination when `--limit` or `--cursor` is supplied (`--cursor` without `--limit` defaults page size to `50`). | `--limit`, `--cursor`. |
| `knowledge get` | Fetch one knowledge entry, optionally at a pinned revision. | `--entry-id`, `--revision`. |
| `knowledge retired` | List retired (superseded or revoked) non-document knowledge entries. Output carries `entries` and `next_cursor`. | `--limit` (default `50`, `1..=512`), optional opaque `kr1.` `--cursor`. |
| `knowledge history` | Walk one entry's persisted supersession history chain. Output carries `entry_id`, `nodes`, `cycle`, and `truncated`. | `--entry-id`. |
| `cognition` | Read derived cognition records and `MindState`. | Global flags only. |
| `lint-write` | Read-only Write Lint precheck for one external write without writing anything. Prints `{"ok": bool, "violations": [...]}`; non-empty violations exit `2` with `WRITE_LINT_FAILED` and per-violation hints. | `--kind memory\|knowledge\|cognition\|document`; payload `--content-json`, `--entry-json`, `--record-json`, `--text`, or `--file`; memory options `--subject`, `--context`, `--extensions-json`. |
| `source read` | Read a source document at the authorized head or a pinned version. | `--entry-id`, `--version`. |
| `source passage` | Cut a UTF-8 byte-range passage from a pinned source document version. | `--entry-id`, `--version`, `--byte-start`, `--byte-end`. |
| `absorb` | Settle one capture through a host-injected `Reasoner` (host-composed binaries only; never advertised by the default binary). | Same flags as `capture` without `--auto-promote`; settlement publishes through `--journal-dir` / `MINDCORE_JOURNAL_DIR`. |
| `deliberate` | Deliberate one cognition target over explicit evidence (host-composed binaries with the `deliberation` Cargo feature and an injected `Reasoner`; never advertised by the default binary). | `--target-json` or `--file`, optional `--evidence-json` (JSON array of `{"id","text"}`, default `[]`), optional `--timeout-ms` (default `30000`); settlement publishes through `--journal-dir` / `MINDCORE_JOURNAL_DIR`. |
| `capture` | Capture one memory with a mandatory idempotency key and typed provenance. `--source-kind` defaults to `document_span` (`--source-id` plus `--quote-span`). Stays pending by default. | `--subject`, `--content` or `--content-json`, `--context`, `--kind-hint`, `--occurred-at` (RFC 3339), `--idempotency-key` (`1..=128` bytes, no control characters), `--source-kind document_span\|conversation_ref\|manual_note` (default `document_span`), `--source-ref` (`conversation_id:turn_id:message_id` or JSON object with those fields for `conversation_ref`; `author_id:note` with first `:` splitting or JSON object with `author_id`/`note` for `manual_note`), or `--extensions-json` supplying `extensions.mindcore` provenance. Non-document `--source-kind` values accept complete `extensions.mindcore` members for the same `provenance_kind` without `--source-ref`, and a conflicting `provenance_kind` is refused (`INVALID_INPUT`). Non-document kinds refuse `--source-id`/`--quote-span` and byte fields with `INVALID_INPUT` and never fabricate byte spans. Opt-in `--auto-promote` requires `--allow-admin-writes`, pre-checks live `review` + `records_write` grants before capturing so authorization failure leaves no pending candidate, runs in `read_write` and pure-SQLite `shared_sqlite` when `--journal-dir` is omitted, and refuses `READ_ONLY_SECONDARY` in `read_only` or when `--journal-dir` is attached in `shared_sqlite`. Read-only `--dry-run` runs Write Lint and prints `{"ok": bool, "violations": [...]}` without writing (no admin flag needed). |

### Administrative writes

Pass `--allow-admin-writes` on the command line to enable these subcommands.
Without that flag, they fail with `ADMIN_WRITES_DISABLED` (exit `3`).
Even with the flag set, every call is checked against live SQLite grants.

| Subcommand | Purpose | Key flags |
| --- | --- | --- |
| `grant issue` | Issue a grant in the target Mind. | `--grantee`, `--capability` (repeatable or comma-separated), optional `--subject`, `--context-id` (repeatable or comma-separated), `--shared-access` (requires at least one `--context-id`), `--expires-at` (RFC 3339), `--idempotency-key`. |
| `grant revoke` | Revoke an existing grant with optimistic concurrency check. | `--grant-id`, `--expected-revision`, `--idempotency-key`. |
| `review` | Settle a pending memory candidate. | `--candidate-id`, `--decision-json` or `--file`, and `--idempotency-key` (pure-SQLite in `shared_sqlite` when `--journal-dir` is omitted; attaching `--journal-dir` in `shared_sqlite` refuses `READ_ONLY_SECONDARY`). |
| `cognition append` | Append one validated cognition record through `Mind::cognition_append`; the runtime enforces live grants, idempotent replay, mandatory provenance, cited-evidence existence/live readability, carrier revision, and Write Lint. Returns `{record_id, carrier_revision, append_seq, receipt, replayed}`. `cognition` without a subcommand remains the read path. | `--record-json` or `--file`, `--expected-carrier-revision`, mandatory `--idempotency-key`, optional read-only `--dry-run`. |
| `knowledge put` | Write a knowledge entry with an optional optimistic concurrency check. | `--entry-json` or `--file`, `--expected-base-revision`, `--idempotency-key`, optional read-only `--dry-run`. |
| `knowledge supersede` | Mark a live knowledge entry superseded by another live entry. | `--entry-id`, `--expected-base-revision`, `--superseding-entry-id`, `--idempotency-key`. |
| `knowledge revoke` | Withdraw a live knowledge entry without a successor. | `--entry-id`, optional `--expected-base-revision`, `--idempotency-key`. |
| `adopt` | Adopt a shared knowledge entry from a `KnowledgeAdoptRequest`. | `--request-json` or `--file`. |
| `write-receipt` | Resolve a write receipt in the `memory`, `document`, or `knowledge` namespace. | `--kind memory\|document\|knowledge`, `--operation`, `--idempotency-key`, `--request-id`, `--digest`. |
| `source write` | Write one bare-Git source document (`spec.*`) searchable by `search` and readable via `source read` / `source passage`. | `--entry-id`, `--text` or `--file`, optional `--expected-base-revision`, `--request-id`, optional read-only `--dry-run`. |
| `source import` | Import one or more UTF-8 source files as a create-only batch. `--file` paths are normalized into a valid relative display path (absolute roots, drive prefixes, and `.`/`..` segments removed); a path with no valid relative form returns a structured `INVALID_INPUT` instead of dropping provenance. | `--batch-id`, repeatable `--file`. |
| `memory update` | Update one live memory record's content with optimistic concurrency. | `--record-id`, `--expected-revision`, `--idempotency-key`, `--content-json` or `--file` content JSON object, optional read-only `--dry-run` (`space_id` is forced by the runtime; requires live `records_write`). |
| `memory delete` | Tombstone one live memory record with optimistic concurrency (content is emptied and the tombstone retained). | `--record-id`, `--expected-revision`, `--idempotency-key`, optional `--reason` (requires live `records_write`). |

`--dry-run` on admin writes still requires `--allow-admin-writes` first; it runs the same Write Lint precheck and writes nothing.

### Embed-only reindex

When the binary is built with `--features embed` and a non-credential embedding endpoint and model are configured (`--embed-endpoint` + `--embed-model`, or `MINDCORE_EMBED_ENDPOINT` + `MINDCORE_EMBED_MODEL`), `reindex` becomes available (admin-gated):

| Subcommand | Purpose | Key flags |
| --- | --- | --- |
| `reindex` | Embed and store vectors for document sections, live knowledge entries, and live memory records under the configured embedding identity. Returns `{document_sections, knowledge_entries, memory_records, batches}`. Advertised (`--help`, `--skill`, admin `tools/list`) only when compiled with `embed` and configured from pure configuration without probing the endpoint. | `--allow-admin-writes`; global `--embed-endpoint` / `--embed-model` or `MINDCORE_EMBED_*` env vars. |

### Server

Run `mcp` to serve the line-delimited JSON-RPC 2.0 MCP server over `stdin` and `stdout` until `stdin` reaches EOF.

## Handle `--json` errors and exit codes

When you pass `--json`, failures print one JSON line to `stderr` and leave `stdout` empty so pipelines never parse errors as data.

```json
{ "code": "CODE", "message": "human-readable message", "details": {} }
```

`details` is a JSON object when structured context exists, or `null` otherwise.

| Exit code | Meaning | Representative codes |
| --- | --- | --- |
| `1` | Internal or unexpected error | `INTERNAL_ERROR`, `OUTCOME_UNCERTAIN` |
| `2` | Invalid input or usage error | `INVALID_INPUT`, `INVALID_STATUS`, `CURSOR_INVALID`, `WRITE_LINT_FAILED` |
| `3` | Authorization or permission refusal | `NOT_AUTHORIZED`, `READ_ONLY_SECONDARY`, `ADMIN_WRITES_DISABLED`, `SUBJECT_FENCED`, `HARD_LINK_REFUSED` |
| `4` | Missing resource or uninitialized store | `NOT_FOUND`, `KNOWLEDGE_ENTRY_NOT_FOUND`, `NOT_INITIALIZED` |
| `5` | Conflict, lock, or frozen state | `IDEMPOTENCY_CONFLICT`, `REVISION_CONFLICT`, `STORED_REVISION_STALE`, `SPACE_FROZEN`, `WRITER_LOCKED`, `KNOWLEDGE_ENTRY_ALREADY_EXISTS`, `CANDIDATE_CONSUMED`, `IMPORT_CONFLICT`, `SOURCE_RETIRED`, `MIGRATION_REQUIRED` |

### Write Lint refusals and read-only prechecks

Every external write (`capture` / `mind_capture`, `knowledge put` / `mind_knowledge_put`, `source write` / `mind_source_write`, `cognition append` / `mind_cognition_append`, and `memory update` / `mind_memory_update`) runs the shared deterministic Write Lint. A refusal surfaces a top-level `code` of `WRITE_LINT_FAILED` with exit code `2`; MCP tool calls return `isError: true` with the same JSON error envelope. `details` keeps `code`, `retry_class`, and `violations[]`; every violation item carries `rule`, `field`, `message`, and a remediation `hint`, and secret values are never echoed:

```json
{
  "code": "WRITE_LINT_FAILED",
  "message": "write failed lint checks",
  "details": {
    "code": "WRITE_LINT_FAILED",
    "retry_class": "terminal",
    "violations": [
      {
        "rule": "secret_leak",
        "field": "content.structured",
        "message": "content looks like a credential or secret",
        "hint": "remove secrets and credentials before writing"
      }
    ]
  }
}
```

Representative rules include `secret_leak`, `blank_content`, `placeholder_content`, `text_too_long`, `empty_shell_knowledge`, `unauthorized_field`, `illegal_control_char`, `provenance_invalid`, and `evidence_unavailable`; each hint tells the caller how to repair the write. Read-only prechecks never write: `lint-write`, `--dry-run` on the external write commands, and `mind_lint_write` call `Mind::lint_write` and write nothing. A clean precheck returns `{"ok": true, "violations": []}`; when violations exist the precheck returns the `WRITE_LINT_FAILED` error envelope (exit `2`; MCP `isError: true`) with `details.violations[]`.

## Run the `mindcore mcp` stdio server

`mindcore mcp` implements line-delimited JSON-RPC 2.0 over `stdin` and `stdout`.

- Handles `initialize`, `notifications/initialized` (notifications receive no response), `ping`, `tools/list`, and `tools/call`.
- Strips trailing `\r\n` and `\n`, so Windows CRLF framing matches POSIX LF framing.
- Writes only JSON-RPC response lines to `stdout`. Diagnostics and errors go strictly to `stderr`.
- Negotiates the MCP protocol version against `2025-06-18`, `2025-03-26`, and `2024-11-05`, defaulting to `2024-11-05`.
- Returns tool successes with `isError: false` and structured failures with `isError: true`, carrying the same JSON error envelope in `content[0].text`.

### Default least-privilege tools

These tools are exposed in `tools/list` for the default provider-free binary.

1. `mind_status`
2. `mind_recall_context`
3. `mind_recall`
4. `mind_search`
5. `mind_knowledge_list`
6. `mind_knowledge_get`
7. `mind_knowledge_retired`, which lists retired knowledge entries (`limit` default `50`, `1..=512`, optional `cursor`; mirrors CLI `knowledge retired`)
8. `mind_knowledge_history`, which walks one entry's supersession history chain (`entry_id`; mirrors CLI `knowledge history`)
9. `mind_cognition_read`
10. `mind_frame`, which accepts either a complete `request` object or ergonomic fields starting with `subject`
11. `mind_read_source`
12. `mind_source_passage`
13. `mind_capture`, which requires `subject`, `content`, `idempotency_key`, and typed provenance (`source_kind` default `document_span` with `extensions.mindcore.{source_id, quote_span}`, or `conversation_ref`/`manual_note` via `source_ref`, JSON, or complete `extensions.mindcore` members for the same `provenance_kind` without `source_ref`; conflicting `provenance_kind` and byte fields for non-document kinds are refused); optional `auto_promote` boolean (default `false`) requires `--allow-admin-writes`, live `review` + `records_write` grants, runs in `read_write` or pure-SQLite `shared_sqlite` when `--journal-dir` is omitted, and refuses `READ_ONLY_SECONDARY` in `read_only` or when `--journal-dir` is attached in `shared_sqlite`
14. `mind_candidates_list`, which mirrors CLI `candidates list` (`subject`, optional `status` `pending|consumed`, `limit`, `cursor`; requires a live `review` grant)
15. `mind_lint_write`, a read-only Write Lint precheck (`kind` `memory|knowledge|cognition|document`; payload `content`, `entry`, `record`, or `text`, optional `subject`, `context`, `extensions`; shorthand knowledge/cognition fields accepted) that writes nothing, returns `{"ok": bool, "violations": [...]}`, and returns `WRITE_LINT_FAILED` with per-violation hints when violations exist

### Opt-in administrative write tools

These tools stay hidden from `tools/list` and fail on `tools/call` with `ADMIN_WRITES_DISABLED` unless you pass `--allow-admin-writes`.
Every call is still checked against live SQLite grants inside Mindcore.

1. `mind_review`, which settles a pending memory candidate from either a complete raw `decision` object or shorthand `action` (`promote|fragment|drop`) plus optional `rationale`/`reason`, `content_override`, `kind`, `fragments` (raw and shorthand mixing returns `INVALID_INPUT`)
2. `mind_knowledge_put`, which writes a knowledge entry from either a complete raw `entry` object or shorthand fields (raw and shorthand mixing returns `INVALID_INPUT`)
3. `mind_cognition_append`, which appends one validated cognition record from either a raw `record` object or shorthand fields (`statement`, `evidence`, `record_id`, `kind`, `holder_id`, `target_id`, `q_value`, `assessor_id`, `assessed_at`, `effective_at`; mixing returns `INVALID_INPUT`); requires `expected_carrier_revision` and `idempotency_key` and returns `{record_id, carrier_revision, append_seq, receipt, replayed}`
4. `mind_knowledge_supersede`
5. `mind_knowledge_revoke`
6. `mind_adopt`
7. `mind_write_receipt`
8. `mind_source_write`, which writes one bare-Git source document (`entry_id` starting `spec.`, exact UTF-8 `content`, `request_id`, optional `expected_base_revision`)
9. `mind_memory_update`, which updates one live memory record's content (`record_id`, `expected_revision`, `idempotency_key`, `content` JSON object; mirrors CLI `memory update`)
10. `mind_memory_delete`, which tombstones one live memory record (`record_id`, `expected_revision`, `idempotency_key`, optional `reason`; mirrors CLI `memory delete`)

### LLM-friendly schemas and shorthand inputs

`mind_knowledge_put`, `mind_cognition_append`, and `mind_review` advertise complete JSON Schemas with descriptions, enums, defaults, and required fields. Each accepts a complete raw object (`entry`, `record`, or `decision`) or ergonomic shorthand fields; raw inputs remain backward compatible, and supplying both returns `INVALID_INPUT`.

- `mind_knowledge_put` shorthand: `canonical_name` (or `title`), `summary`, `content`/`text`, `entry_type` (default `"fact"`), `entry_id` (optional; deterministic `ke.<slug>-<hash>` from canonical_name + idempotency_key), `status` (default `"confirmed"`), `schema_version` (default `1`), `revision` (default `1`), `tags`, `source_id` (default `manual:<entry_id>`), `source_anchor`; requires `idempotency_key`.
- `mind_cognition_append` shorthand: `statement`, `evidence` (array of id strings or `{kind,id}` objects), `record_id` (deterministic default), `kind` (`"belief"`), `holder_id` (default the Mind carrier), `target_id` (default `prop_<record_id>`), `q_value` (default `0.8`), `assessor_id` (default current principal), `assessed_at`/`effective_at` (default now RFC 3339); requires `expected_carrier_revision` and `idempotency_key`.
- `mind_review` shorthand: `action` (`promote|fragment|drop`) plus optional `rationale`/`reason`, `content_override`, `kind`, `fragments`; requires `candidate_id` and `idempotency_key`.

### Capability-gated tools (host-composed binaries and opt-in embed only)

The default `mindcore` binary never advertises these tools.
A binary composed with `MindcoreCliBuilder` exposes them only when the matching provider is installed; an `embed`-feature build exposes `mind_reindex_vectors` only when an embedder is configured:

- `mind_absorb` appears when a `Reasoner` is injected and settles one capture through it.
- `mind_deliberate` appears when a `Reasoner` is injected and the `deliberation` Cargo feature is enabled; its arguments are `target`, optional `evidence` (array of `{"id","text"}`), and optional `timeout_ms`.
- `mind_reindex_vectors` appears when the opt-in `embed` Cargo feature is compiled and an embedder is configured (injected or via `--embed-endpoint` + `--embed-model` / `MINDCORE_EMBED_ENDPOINT` + `MINDCORE_EMBED_MODEL`); it takes no arguments, is admin-only, and returns `{document_sections, knowledge_entries, memory_records, batches}`. When unconfigured it is absent from `tools/list` and `Unknown tool`.

Reasoner-backed settlements publish through the journal, so configure `MINDCORE_JOURNAL_DIR` (or `--journal-dir`) on a composed binary that settles through `mind_absorb` / `mind_deliberate`.
Live SQLite grants still govern every call.

## Opt-in embed feature

The `mindcore-cli` crate has an opt-in `embed` Cargo feature (`default = []`, so it is not enabled by default) and optional `mindcore-embed` HTTP dependency. The default build links no HTTP client; building with `--features embed` enables non-credential `--embed-endpoint`/`--embed-model` (or `MINDCORE_EMBED_ENDPOINT`/`MINDCORE_EMBED_MODEL`) configuration and the `reindex` command plus `mind_reindex_vectors` tool. No API key or credential variable is accepted. Both endpoint and model must be set; partial configuration returns `INVALID_INPUT` even when a host injected an `Embedder`. When both are set, the embedder is constructed and probed once for its dimension when a Mind is actually opened/executed (a CLI command or MCP tool call) and injected into the runtime providers; `--help`, `--skill`, and `tools/list` advertisement use pure configuration and never contact the endpoint. The embedder enables vector reindex plus hybrid `search`, `frame`, and `recall-context`.

Advertisement follows the same truthful rules: when compiled with `embed` and configured (endpoint + model or an injected `Embedder`), `--help` advertises `reindex`, `--skill` appends the configured-embedder section, and admin `tools/list` includes `mind_reindex_vectors`; all three compute advertisement from pure configuration without probing the endpoint, `--skill` prints and exits `0` even with complete or partial embed configuration, and unconfigured builds hide all of them.

### Configure an MCP client

Add a server entry like this example to your MCP client configuration.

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

## Compose your own CLI and MCP binary

`mindcore-cli` exposes `MindcoreCliBuilder` and `MindcoreApp` so a downstream consumer can build its own binary around the same CLI, stdio MCP server, and agent skill. `MindcoreApp::execute(Command::Mcp)` returns a structured `INVALID_INPUT` error directing library callers to `serve_stdio` (the stdio server loop is not an inline command).

```rust
let app = MindcoreCliBuilder::new()
    .providers(MindProviders { embedder, reasoner, policy_hook, lens: None })
    .ingest_providers(ingest_providers)
    .adoption_route(adoption_route)
    .host_services(host_services)
    .server_name("acme-mind")
    .server_version("acme-cli")
    .mcp_command("acme-mind-mcp")
    .skill_addendum("Acme addendum shown by `--skill`.")
    .custom_tool(CustomTool::new(
        "acme_ping",
        "Reply with pong.",
        json!({"type": "object", "properties": {}}),
        |_| Ok(json!({"pong": true})),
    ))
    .build();
std::process::exit(app.run());
```

`MindcoreCliBuilder` accepts the full `MindProviders` bundle (`embedder`, `reasoner`, `policy_hook`, `lens`), optional `IngestProviders`, `AdoptionRoute`, and `HostServices`, custom server name/version, an MCP executable command (`mcp_command`, separate from the `server_name` config key), a skill addendum, and any number of `CustomTool` handlers (each may be marked `.admin_only(true)`).
The runnable example is [`crates/mindcore-cli/examples/custom_provider_cli.rs`](../crates/mindcore-cli/examples/custom_provider_cli.rs), built with `cargo build -p mindcore-cli --examples --features deliberation`.

Capabilities are advertised truthfully (`advertise-only-what-is-installed`):

- The default `mindcore` binary injects no providers and never advertises `absorb` or `deliberate` in CLI help, `--skill`, or MCP `tools/list`; invoking `absorb` fails with `CAPABILITY_UNAVAILABLE` (CLI) or `Unknown tool` (MCP). On a default build without the `deliberation` Cargo feature, `deliberate` is an unrecognized subcommand (`INVALID_INPUT`, exit `2`); a build with the `deliberation` feature but no installed `Reasoner` hides it from `--help` and returns `CAPABILITY_UNAVAILABLE`.
- A composed binary's `--skill` output appends only the capability sections for installed providers (`SKILL_REASONER.md`, and `SKILL_DELIBERATION.md` with the `deliberation` feature) plus the consumer `skill_addendum`.
- Injecting a `Reasoner` unlocks `absorb` and `mind_absorb`.
- Injecting a `Reasoner` with the opt-in `deliberation` Cargo feature unlocks `deliberate` and `mind_deliberate`. The feature forwards `mindcore-runtime/deliberation` and keeps every build 100% network-free (no HTTP client, no Tokio).
- Injecting an `Embedder` makes `recall-context` hybrid-rank memory (embedder plus optional reasoner permutation), makes `frame` embed its retrieval text into the runtime retrieval channel as the query vector, and makes `search` run hybrid admitted document ranking; without an `Embedder`, `search` falls back to lexical ranking. See the [mindcore-embed README](../crates/mindcore-embed/README.md) for an embedder you can pass with `.embedder(...)` or `MindProviders`.
- Reasoner-backed settlements (`absorb`, `deliberate`, `mind_absorb`, `mind_deliberate`) publish through a journal; configure `--journal-dir` or `MINDCORE_JOURNAL_DIR`.
- The opt-in `embed` feature (not in `default`) adds non-credential `--embed-endpoint`/`--embed-model` configuration and advertises `reindex` / `mind_reindex_vectors` only when an embedder is configured; default builds stay network-free.

## Run a quick workflow

Export your connection variables, initialize if needed, then inspect status, recall context, and capture a memory with provenance.

```sh
export MINDCORE_AUTHORITY_ROOT=/path/to/authority
export MINDCORE_TENANT=acme
export MINDCORE_MIND_ID=mind_project
export MINDCORE_PRINCIPAL_ID=agent_worker

mindcore init --json
mindcore status --json
mindcore recall-context --subject subj_project --query "release policy" --max-tokens 2048 --json
mindcore capture \
  --subject subj_project \
  --content "Mindcore CLI uses CRLF-safe stdio MCP framing." \
  --idempotency-key cap-001 \
  --source-id docs/cli-mcp \
  --quote-span '{"byte_start":0,"byte_end":46}' \
  --json
```

`mindcore init --json` prints a `mcp_config` object with the same server entry as above, populated from your flags and containing zero credentials. The config key is the server name (`mindcore`, or `server_name` on a composed binary) while the executable `command` is separate (`mindcore`, or the builder's `mcp_command`); the emitted `env` includes `MINDCORE_MODE` and, when configured, `MINDCORE_JOURNAL_DIR` so reasoner settlement and journal semantics are preserved.
Write source documents that `search`, `source read`, and `source passage` serve with admin writes:

```sh
mindcore --allow-admin-writes source write \
  --entry-id spec.policy \
  --text "# Policy\n\nConcurrent WAL reads stay lock-free.\n" \
  --request-id src-write-1 --json
```

Precheck a write without writing, append a cognition record, and (with `--features embed`) reindex vectors:

```sh
mindcore --json lint-write --kind document --text "Concurrent WAL reads stay lock-free."
mindcore --json capture \
  --subject subj_project \
  --content "Precheck only." \
  --idempotency-key cap-dry \
  --source-id spec.policy \
  --quote-span '{"byte_start":0,"byte_end":8}' \
  --dry-run --json
mindcore --allow-admin-writes --json cognition append \
  --record-json '{"kind":"belief"}' \
  --expected-carrier-revision 1 \
  --idempotency-key cog-001
# Embed-only (requires `--features embed` and configured endpoint + model):
# mindcore --allow-admin-writes --json reindex
```

## Find the agent skill

- `.agents/skills/mindcore/SKILL.md` is a thin repository entry point that tells agents to run `mindcore --skill`, so instructions never drift from the installed binary.
- [`crates/mindcore-cli/SKILL.md`](../crates/mindcore-cli/SKILL.md) is the embedded source returned by `mindcore --skill` (the default binary prints it verbatim; a configured `embed` build or composed binary appends capability sections for installed providers and its `skill_addendum` from pure configuration without network I/O), guarded by automated drift tests in `crates/mindcore-cli` under both the default and `--features embed` builds.
