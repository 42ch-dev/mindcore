# `mindcore` — Single-Binary Mindcore CLI & stdio MCP Server

`mindcore` is the standalone CLI, stdio JSON-RPC 2.0 MCP server, and embedded agent skill for interacting directly with a Mindcore tenant authority over SQLite + bare-Git storage (no sidecar daemon, no Node runtime, no network transport).

Run `mindcore --skill` at any time to print the embedded specification from the running binary (capability sections are appended only when the matching capability is installed/configured).

## Environment Variables & Global Flags

No credentials are accepted or read. All connection parameters may be supplied as flags (before or after the subcommand) or via `MINDCORE_*` environment variables:

| Flag | Environment Variable | Required | Description |
| --- | --- | --- | --- |
| `--authority-root <PATH>` | `MINDCORE_AUTHORITY_ROOT` | Yes (except `--skill` / `--version`) | Root directory containing `tenants/<tenant>/authority.sqlite3`. |
| `--journal-dir <PATH>` | `MINDCORE_JOURNAL_DIR` | No | Optional durable journal directory for two-phase settlement (e.g. `review`, `absorb`, `absorb-pending`, `consolidate`); omit it to use the pure-SQLite single-transaction settlement path where supported. |
| `--tenant <TOKEN>` | `MINDCORE_TENANT` | Yes (except `--skill` / `--version`) | Tenant token matching `^[a-z0-9][a-z0-9_-]{0,62}$`. |
| `--mind-id <ID>` | `MINDCORE_MIND_ID` | Yes (except `mind create` / `mind list` / `--skill` / `--version`) | Target Mind identifier (required by `init`). |
| `--principal-id <ID>` | `MINDCORE_PRINCIPAL_ID` | Yes (except `--skill` / `--version`) | Authenticated principal identifier evaluated against live SQLite grants. |
| `--mode <MODE>` | `MINDCORE_MODE` | No (default: `auto`) | SQLite open mode: `auto`, `read_only` (`read-only`), or `read_write` (`read-write`). |
| `--embed-endpoint <URL>` | `MINDCORE_EMBED_ENDPOINT` | No (only with `--features embed`) | Opt-in, non-credential OpenAI-compatible embeddings endpoint. Compiled only with the `embed` Cargo feature (not in `default`). Requires `--embed-model`; partial config returns `INVALID_INPUT`. |
| `--embed-model <NAME>` | `MINDCORE_EMBED_MODEL` | No (only with `--features embed`) | Opt-in, non-credential embedding model name. Compiled only with the `embed` Cargo feature (not in `default`). Requires `--embed-endpoint`. |
| `--json` | — | No | Emit structured JSON on stdout and structured JSON errors on stderr. |
| `--allow-admin-writes` | — | No | **Flag-only.** Explicitly enables admin write subcommands and MCP admin tools. |
| `--skill` | — | No | Print this embedded `SKILL.md` to stdout and exit `0` (appends capability sections for installed/configured capabilities; never performs network I/O). |
| `--version` | — | No | Print the binary version and exit `0`. |

`MINDCORE_EMBED_ENDPOINT` and `MINDCORE_EMBED_MODEL` exist only under `--features embed` and configure a non-credential OpenAI-compatible embedder. The default build remains 100% network-free with no HTTP client; no API key or other credential is accepted.

## Multi-Process Concurrency Semantics

- `auto` (default): opens `read_write` when uncontended; when another process holds the companion writer lock, serves `shared_sqlite` (`AccessMode::SharedSqlite`).
  - **Allowed concurrently** under `shared_sqlite` (single-tx SQLite atomic writes): `capture` / `capture_with_receipt`, `ensure_subject`, `fence_subject`, `issue_grant`, `revoke_grant`, and pure-SQLite `review` / `capture --auto-promote` / `mind_capture` (`auto_promote: true`) / `absorb` / `absorb-pending` **when `--journal-dir` is omitted** (gated by live `review` grant; `capture --auto-promote` also checks live `records_write`; `absorb` / `absorb-pending` require an installed `Reasoner`). Absent a journal dir, `consolidate` also runs per item under `shared_sqlite` only for `--target cognition` (`knowledge` and `both` require `read_write`).
  - **Still `read_write`-only -> `READ_ONLY_SECONDARY` (exit `3`)**: `mind create`, `review` / `capture --auto-promote` / `mind_capture` (`auto_promote: true`) / `absorb` / `absorb-pending` / `consolidate` **when `--journal-dir` is attached** (2-phase file projection, or exclusive-writer settlement for consolidation), 2-phase settlement of unsettled write receipts (read-only lookups via `write-receipt` / `mind_write_receipt` work in `shared_sqlite` and `read_only` modes without exclusive `read_write` ownership, still requiring `--allow-admin-writes` and live grants), `knowledge put`, `knowledge supersede`, `knowledge revoke`, `adopt`, and all bare-Git/`ingest` operations.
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
| `2` | Invalid input / usage error | `INVALID_INPUT`, `INVALID_STATUS`, `CURSOR_INVALID`, `WRITE_LINT_FAILED` |
| `3` | Authorization / permission refusal | `NOT_AUTHORIZED`, `READ_ONLY_SECONDARY`, `ADMIN_WRITES_DISABLED`, `SUBJECT_FENCED`, `HARD_LINK_REFUSED` |
| `4` | Missing resource / uninitialized store | `NOT_FOUND`, `KNOWLEDGE_ENTRY_NOT_FOUND`, `NOT_INITIALIZED` |
| `5` | Conflict / lock / frozen state | `IDEMPOTENCY_CONFLICT`, `REVISION_CONFLICT`, `STORED_REVISION_STALE`, `SPACE_FROZEN`, `WRITER_LOCKED`, `KNOWLEDGE_ENTRY_ALREADY_EXISTS`, `CANDIDATE_CONSUMED`, `IMPORT_CONFLICT`, `SOURCE_RETIRED`, `MIGRATION_REQUIRED` |

### Write Lint Refusals (`WRITE_LINT_FAILED`)

Every external write — `capture` / `mind_capture`, `knowledge put` / `mind_knowledge_put`, `source write` / `mind_source_write`, `cognition append` / `mind_cognition_append`, and `memory update` / `mind_memory_update` — runs the shared deterministic Write Lint. A refusal surfaces a top-level `code` of `WRITE_LINT_FAILED` with exit code `2` (stdout stays empty). MCP tool calls return `isError: true` with the same JSON error envelope in `content[0].text`. `details` keeps `code`, `retry_class`, and `violations[]`:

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

Every `details.violations[]` item carries `rule`, `field`, `message`, and a remediation `hint`; secret values are never echoed. Representative rules and hints:

| Rule | Remediation hint |
| --- | --- |
| `secret_leak` | Remove secrets and credentials before writing. |
| `blank_content` | Provide non-empty content before writing. |
| `placeholder_content` | Replace TODO/TBD markers with the actual content. |
| `text_too_long` | Split or shorten the content so it stays within the text-size limit. |
| `empty_shell_knowledge` | Provide a body summary, attributes, state, or content for the entry. |
| `unauthorized_field` | Remove facade-owned `collection`, `owner`, or `viewpoint` fields; the opened Mind supplies them. |
| `illegal_control_char` | Remove C0/C1 control characters; only newline, carriage return, and tab are allowed. |
| `provenance_invalid` | Fix `extensions.mindcore` typed provenance (`document_span`, `conversation_ref`, or `manual_note`) and its required coordinates/members. |
| `evidence_unavailable` | Cite a memory or knowledge id that exists in this Mind and that this caller can live-read. |

Read-only prechecks never write: `lint-write` (CLI), `--dry-run` on the external write commands, and `mind_lint_write` (MCP) call `Mind::lint_write` and write nothing. A clean precheck returns `{"ok": true, "violations": []}`; when violations exist the precheck returns the `WRITE_LINT_FAILED` error envelope (CLI exit `2`; MCP `isError: true`) whose `details.violations[]` carries `rule`, `field`, `message`, and `hint`.

## CLI Subcommands

### Truthful Capability Advertisement & Host Composition

The default `mindcore` binary installs no reasoning provider, so it exposes only lightweight persistence, retrieval, document, and lifecycle capabilities. Capability-gated commands and tools are advertised only by a host-composed binary that installs the matching provider (or, for `reindex` / `mind_reindex_vectors`, by an `embed`-feature build with a configured embedder); on the default binary they are absent from `--help`, `--skill`, and `tools/list`, and invoking one returns `CAPABILITY_UNAVAILABLE` when the command is compiled in, an unrecognized-subcommand `INVALID_INPUT` error when its Cargo feature is absent, or `Unknown tool` over MCP. Document `search` is embedder-aware: with an injected `Embedder` it ranks lexically plus by vector and falls back to lexical ranking when no embedder is installed or the embedder is unavailable.

Downstream consumers compose their own CLI + stdio MCP binary through the `mindcore-cli` library (`MindcoreCliBuilder` / `MindcoreApp`): inject `MindProviders` (`embedder`, `reasoner`, `judge`, `policy_hook`, `lens`), optional `IngestProviders`, `AdoptionRoute`, `HostServices`, custom server name/version, an MCP executable command, a skill addendum, and custom MCP tool handlers. Advertise-only-what-is-installed rules:

- Injecting a `Reasoner` or a System One `Judge` unlocks `absorb`, `absorb-pending`, and `consolidate` (and their MCP tools), and `--skill` appends the matching capability section. Under `(Some(Judge), None)`, non-generative judgment legs run through `Judge` while generative or uncertain legs hold `Pending` or require a `Reasoner`. Settlement does not require `--journal-dir`: without it, `absorb` and `absorb-pending` settle each candidate through the public write boundaries in its own transaction under `read_write` and pure-SQLite `shared_sqlite`, while `consolidate` settles per item through the public write boundaries (only `cognition` under `shared_sqlite`; `knowledge` and `both` require `read_write`); `read_only` and journal-attached `shared_sqlite` refuse `READ_ONLY_SECONDARY`. Each `consolidate --cursor` page requires a fresh `idempotency_key` (reusing a key with another cursor refuses `IDEMPOTENCY_CONFLICT`). Configuring `--journal-dir` remains supported for the two-phase publisher path.
- Injecting a `Reasoner` with the opt-in `deliberation` Cargo feature additionally unlocks its deliberation commands and tools (still 100% network-free; settlement follows the pure-SQLite path without `--journal-dir` and requires exclusive `read_write` when `--journal-dir` is attached).
- Injecting an `Embedder` makes `recall-context` hybrid-rank memory with the embedder (no reasoner call), makes `frame` embed its retrieval text into the runtime's hybrid section retrieval, and makes `search` run hybrid ranking; without an embedder, `search` falls back to lexical ranking. An `Embedder` compiled with `--features embed` also unlocks `reindex` / `mind_reindex_vectors` (see "Opt-in Embed Feature").

### Lifecycle Bootstrap, Inspection, Recall & Precheck (default least-privilege)

- `init` — idempotently create the authority root, tenant, Mind (uses global `--mind-id`), and default subject (`--subject`, default `default`; optional `--display-name`), and emit a copy-ready, credential-free MCP client configuration JSON (`mcp_config`).
- `mind create` — create a new Mind in the tenant authority (uses global `--mind-id` if provided, optional `--display-name`; activates the tenant idempotently; requires `read_write` access mode). Does not require a pre-existing Mind.
- `mind list` — list Minds visible to `--principal-id` (does not require `--mind-id`).
- `mind get` — read metadata for a single Mind (uses global `--mind-id`).
- `subject ensure` — idempotently get or create a subject (`--subject`, optional `--kind-ns` + `--kind-id`). Gated by live SQLite `capture` or `admin` grant (does not require `--allow-admin-writes`).
- `grant list` — list grants visible to `--principal-id` (admin sees all; others see own; optional `--grantee`, `--subject`, `--limit`, `--cursor`).
- `candidates list` — list memory candidates for a subject (`--subject`, optional `--status pending|consumed`, `--limit`, `--cursor`; requires live `review` grant).
- `escalations list` — list live escalation markers for this Mind; output carries `{"escalations": [...]}`. Default least-privilege tier; requires a live unrestricted space `recall` grant.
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
- `lint-write` — read-only Write Lint precheck for one external write without writing anything (`--kind memory|knowledge|cognition|document`; payload flags `--content-json`, `--entry-json`, `--record-json`, `--text`, or `--file`; memory options `--subject`, `--context`, `--extensions-json`). Prints `{"ok": bool, "violations": [...]}`; non-empty violations exit `2` with top-level `WRITE_LINT_FAILED` and per-violation `hint`. Writes nothing and needs no admin flag.
- `source read` — read a source document (`--entry-id`, optional `--version`).
- `source passage` — cut a UTF-8 byte-range passage (`--entry-id`, `--version`, `--byte-start`, `--byte-end`).
- `capture` — capture one memory with **mandatory** `--idempotency-key` (1..=128 bytes, no control chars) and typed provenance. `--source-kind` defaults to `document_span` (`--source-id` + `--quote-span` JSON object); `conversation_ref` takes `--source-ref conversation_id:turn_id:message_id` (or a JSON object with `conversation_id`, `turn_id`, `message_id`); `manual_note` takes `--source-ref author_id:note` (first `:` splits; note may contain colons, or a JSON object with `author_id`, `note`). Non-document kinds refuse `--source-id`/`--quote-span` and byte fields (`INVALID_INPUT`, never forge byte spans). Non-document `--source-kind` accepts complete `extensions.mindcore` members for the same `provenance_kind` without `--source-ref`; a conflicting `provenance_kind` is refused (`INVALID_INPUT`). `--extensions-json` passes through an extension object with `extensions.mindcore` typed provenance. Default stays pending. Opt-in `--auto-promote` is an explicit pure-storage/migration escape hatch (prefer `absorb` / `absorb-pending` when a `Reasoner` is installed, see the appended Reasoner capability section): it immediately promotes captured candidate(s), requires `--allow-admin-writes`, pre-checks live `review` + `records_write` grants before capturing (no dangling pending candidate on missing grant), runs in `read_write` and pure-SQLite `shared_sqlite` (when `--journal-dir` is omitted), and refuses `READ_ONLY_SECONDARY` in `read_only` or when `--journal-dir` is attached in `shared_sqlite`. Optional read-only `--dry-run` runs Write Lint and prints `{"ok": bool, "violations": [...]}` without writing (no admin flag required).

### Administrative Writes (require explicit `--allow-admin-writes` + live SQLite grants)

- `grant issue` — issue a grant (`--grantee`, `--capability` repeatable/comma-separated, optional `--subject`, `--context-id` repeatable/comma-separated, `--shared-access` requiring at least one `--context-id`, `--expires-at`, `--idempotency-key`).
- `grant revoke` — revoke a grant (`--grant-id`, `--expected-revision`, `--idempotency-key`).
- `review` — settle a pending memory candidate (`--candidate-id`, `--decision-json` or `--file`, `--idempotency-key`). Runs in `read_write` or pure-SQLite `shared_sqlite` when `--journal-dir` is omitted; attaching `--journal-dir` in `shared_sqlite` refuses `READ_ONLY_SECONDARY` (exit `3`).
- `cognition append` — append one validated cognition record through `Mind::cognition_append` (`--record-json` or `--file`, `--expected-carrier-revision <u64>`, mandatory `--idempotency-key`, optional read-only `--dry-run`). Requires `--allow-admin-writes` and live SQLite grants; mandatory provenance, cited-evidence existence/readability, carrier revision, and idempotent replay are enforced by the runtime. Returns `{record_id, carrier_revision, append_seq, receipt, replayed}`; refusals distinguish Write Lint/evidence failures (`WRITE_LINT_FAILED`), auth/gate failures (`ADMIN_WRITES_DISABLED`, `NOT_AUTHORIZED`), and schema/revision/idempotency failures (`INVALID_INPUT`, `REVISION_CONFLICT`/`STORED_REVISION_STALE`, `IDEMPOTENCY_CONFLICT`).
- `knowledge put` — write a knowledge entry (`--entry-json` or `--file`, optional `--expected-base-revision`, `--idempotency-key`, optional read-only `--dry-run`).
- `knowledge supersede` — mark a live knowledge entry superseded by another live entry (`--entry-id`, `--expected-base-revision`, `--superseding-entry-id`, `--idempotency-key`). Refuses carriers, reserved document entries, missing/retired entries, and stale revisions (`STORED_REVISION_STALE`).
- `knowledge revoke` — withdraw a live knowledge entry without a successor (`--entry-id`, optional `--expected-base-revision`, `--idempotency-key`). Refuses carriers, reserved document entries, missing/retired entries, and stale revisions (`STORED_REVISION_STALE`).
- `adopt` — adopt a shared knowledge entry (`--request-json` or `--file`).
- `write-receipt` — resolve a write receipt (`--kind memory|document|knowledge`, `--operation`/`--idempotency-key` or `--request-id`/`--digest`).
- `source write` — write one bare-Git source document (`spec.*`) searchable by `search` and readable via `source read`/`source passage` (`--entry-id`, `--text` or `--file`, optional `--expected-base-revision`, `--request-id`, optional read-only `--dry-run`).
- `source import` — import one or more UTF-8 source files as a create-only batch (`--batch-id`, repeatable `--file`).
- `memory update` — update one live memory record's content (`--record-id`, `--expected-revision`, `--idempotency-key`, `--content-json` or `--file` content JSON object, optional read-only `--dry-run`; requires live `records_write`).
- `memory delete` — tombstone one live memory record (`--record-id`, `--expected-revision`, `--idempotency-key`, optional `--reason`; requires live `records_write`).
- `escalations dismiss` — admin write: dismiss one escalation marker (`--escalation-id`). Requires `--allow-admin-writes` and a live space-wide `review` or `admin` grant; `Mind::dismiss_escalation` enforces the same unrestricted space grant and refuses `READ_ONLY_SECONDARY` on a read-only handle; returns the dismissed escalation JSON.
- `retention stats` — admin read: report retained receipt, journal, escalation, and candidate counts (8 fields). Requires `--allow-admin-writes` and a live space-wide `admin` grant.
- `retention compact` — admin write: compact expired receipts, applied journal rows, and expired pending candidates (`--now <RFC3339>` optional, default current UTC time). Requires `--allow-admin-writes` and a live space-wide `admin` grant; returns `{settled_receipts_compacted, applied_journal_rows_pruned, expired_candidates_swept}`.

`--dry-run` on admin external writes still requires `--allow-admin-writes` first; it runs the same Write Lint precheck, prints `{"ok": bool, "violations": [...]}`, and writes nothing.

### Opt-in Embed Feature (`--features embed`)

The crate has an opt-in `embed` Cargo feature (not in `default`; default builds stay 100% network-free with no HTTP client). Build with `cargo build -p mindcore-cli --features embed`. Under `embed`, two non-credential global flags/env vars configure an OpenAI-compatible HTTP embedder: `--embed-endpoint` / `MINDCORE_EMBED_ENDPOINT` and `--embed-model` / `MINDCORE_EMBED_MODEL`. No API key or other credential is accepted. Both must be set; partial configuration returns `INVALID_INPUT` even when a host injected an `Embedder`. When both are set, the embedder is constructed and probed once for its dimension when a Mind is actually opened/executed (a CLI command or MCP tool call); `--help`, `--skill`, and `tools/list` advertisement use pure configuration and never contact the endpoint. The embedder enables vector reindex plus hybrid `search`, `frame`, and `recall-context`.

- `reindex` — embed-only and capability-gated (admin-gated, requires `--allow-admin-writes` and a configured embedder): embed and store vectors for document sections, live knowledge entries, and live memory records under the configured embedding identity. Returns `{document_sections, knowledge_entries, memory_records, batches}`. Mirrors `Mind::reindex_vectors`. Advertised only when compiled with `embed` and configured; unconfigured -> `CAPABILITY_UNAVAILABLE`, feature absent -> unrecognized subcommand (`INVALID_INPUT`).
- `mind_reindex_vectors` — embed-only, configured-only admin MCP tool (requires `--allow-admin-writes`; no arguments): same reindex operation over MCP, returning `{document_sections, knowledge_entries, memory_records, batches}`. Advertised in admin `tools/list` only when compiled with `embed` and configured; otherwise absent and `Unknown tool`.

Advertisement rules: `--help` advertises `reindex`, `--skill` appends the configured-embedder section, and admin `tools/list` includes `mind_reindex_vectors` only when `embed` is compiled and an embedder is configured (via endpoint + model flags/env or an injected `Embedder`). Advertisement is computed from pure configuration with no network probe: `--skill` prints and exits `0` even with complete or partial embed configuration, and `tools/list` never probes; the probe happens when a command or tool call actually opens a Mind. Without a configured embedder, `reindex` and `mind_reindex_vectors` are absent from `--help`, `--skill`, and `tools/list`.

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
13. `mind_capture` — requires `idempotency_key` and typed provenance (`source_kind` default `document_span` with `extensions.mindcore.{source_id, quote_span}`, or `conversation_ref`/`manual_note` with `source_ref`, JSON, or complete `extensions.mindcore` members for the same `provenance_kind` without `source_ref`; conflicting `provenance_kind` and byte fields for non-document kinds are refused); optional `auto_promote` boolean (default `false`) is an explicit pure-storage/migration escape hatch (prefer the Reasoner-backed settlement tools when a `Reasoner` is installed) that requires `--allow-admin-writes`, live `review` + `records_write` grants, runs in `read_write` or pure-SQLite `shared_sqlite` (no `--journal-dir`), and refuses `READ_ONLY_SECONDARY` in `read_only` or when `--journal-dir` is attached in `shared_sqlite`
14. `mind_candidates_list` — list memory candidates for a subject (`subject`, optional `status` `pending|consumed`, `limit`, `cursor`; requires live `review` grant; mirrors CLI `candidates list`)
15. `mind_lint_write` — read-only Write Lint precheck (`kind`: `memory`, `knowledge`, `cognition`, or `document`; payload `content`, `entry`, `record`, or `text`, optional `subject`, `context`, `extensions`; shorthand knowledge/cognition fields also accepted); returns `{ok, violations}` and writes nothing; non-empty violations return `WRITE_LINT_FAILED` with per-violation `hint`

16. `mind_escalations_list` — list live escalation markers (`{}` closed schema; requires a live unrestricted space `recall` grant; mirrors CLI `escalations list`)

### Admin Write Tools (hidden from `tools/list` and refused on `tools/call` unless `--allow-admin-writes`)

1. `mind_review` — settle a pending memory candidate; provide either a complete raw `decision` object or shorthand `action` (`promote`, `fragment`, or `drop`) plus optional `rationale`/`reason`, `content_override`, `kind`, `fragments` (never both; mixing returns `INVALID_INPUT`); requires `candidate_id` and `idempotency_key`
2. `mind_knowledge_put` — write a knowledge entry; provide either a complete raw `entry` object or shorthand fields (`canonical_name`/`title`, `summary`, `content`/`text`, `entry_id`, `entry_type`, `status`, `schema_version`, `revision`, `tags`, `source_id`, `source_anchor`); requires `idempotency_key` and optional `expected_base_revision`; raw and shorthand mixing returns `INVALID_INPUT`
3. `mind_cognition_append` — append one validated cognition record from either a raw `record` object or shorthand fields (`statement`, `evidence`, `record_id`, `kind`, `holder_id`, `target_id`, `q_value`, `assessor_id`, `assessed_at`, `effective_at`; mixing returns `INVALID_INPUT`); requires `expected_carrier_revision` and `idempotency_key`; returns `{record_id, carrier_revision, append_seq, receipt, replayed}`
4. `mind_knowledge_supersede`
5. `mind_knowledge_revoke`
6. `mind_adopt`
7. `mind_write_receipt`
8. `mind_source_write` — write one bare-Git source document (`entry_id` starting `spec.`, exact UTF-8 `content`, `request_id`, optional `expected_base_revision`)
9. `mind_memory_update` — update one live memory record's content (`record_id`, `expected_revision`, `idempotency_key`, `content` JSON object; requires live `records_write`; mirrors CLI `memory update`)
10. `mind_memory_delete` — tombstone one live memory record (`record_id`, `expected_revision`, `idempotency_key`, optional `reason`; requires live `records_write`; mirrors CLI `memory delete`)
11. `mind_escalation_dismiss` — dismiss one escalation marker (`escalation_id`; requires `--allow-admin-writes` and a live space-wide `review` or `admin` grant; mirrors CLI `escalations dismiss`)
12. `mind_retention_stats` — report retained receipt, journal, escalation, and candidate counts (`{}` closed schema; requires `--allow-admin-writes` and a live space-wide `admin` grant; mirrors CLI `retention stats`)
13. `mind_retention_compact` — compact expired receipts, journal rows, and pending candidates (optional `now` RFC 3339 string; requires `--allow-admin-writes` and a live space-wide `admin` grant; mirrors CLI `retention compact`)

Every admin call is still checked against live SQLite grants inside Mindcore. Capability-gated tools installed by a host-composed binary or the opt-in `embed` feature are likewise checked against live SQLite grants; this default binary advertises none of them unless installed and configured.

### Shorthand Inputs (LLM-Friendly MCP Schemas)

`mind_knowledge_put`, `mind_cognition_append`, and `mind_review` advertise complete JSON Schemas with descriptions, enums, defaults, and required fields. Each accepts either a complete raw object (`entry`, `record`, or `decision`) or ergonomic shorthand fields; raw objects remain 100% backward compatible. Supplying raw and shorthand together returns `INVALID_INPUT`.

- `mind_knowledge_put` shorthand: `canonical_name` (or `title`), `summary`, `content`/`text`, `entry_type` (default `"fact"`), `entry_id` (optional; deterministic `ke.<slug>-<hash>` from canonical_name + idempotency_key), `status` (default `"confirmed"`), `schema_version` (default `1`), `revision` (default `1`), `tags`, `source_id` (default `manual:<entry_id>`), `source_anchor`; requires `idempotency_key`.
- `mind_cognition_append` shorthand: `statement`, `evidence` (array of id strings — `ke.*` defaults to `knowledge_entry`, `rec*` to `memory_record` — or `{kind,id}` objects), `record_id` (default deterministic `cog_<hash>`), `kind` (`"belief"`), `holder_id` (default the Mind carrier entry id, reported as `carrier_entry_id` by `mind_status`), `target_id` (default `prop_<record_id>`), `q_value` (default `0.8`), `assessor_id` (default current principal), `assessed_at`/`effective_at` (default now RFC 3339; pass explicit timestamps when replaying, since idempotent replay requires identical record fields); requires `expected_carrier_revision` and `idempotency_key`. Cite only existing, live-readable evidence ids.
- `mind_review` shorthand: `action` (`promote`, `fragment`, or `drop`) plus optional `rationale`/`reason`, `content_override`, `kind`, `fragments`; requires `candidate_id` and `idempotency_key`. When both `rationale` and `reason` are supplied they must match (`INVALID_INPUT` otherwise).

Example MCP shorthand calls (cite an existing evidence id for `mind_cognition_append`):

```json
{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"mind_knowledge_put","arguments":{"canonical_name":"Gate Policy","summary":"The gate closes at dusk.","tags":["policy"],"idempotency_key":"kp-1"}}}
{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"mind_cognition_append","arguments":{"statement":"The gate closes at dusk.","evidence":["ke.example"],"expected_carrier_revision":1,"idempotency_key":"cog-1"}}}
{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"mind_review","arguments":{"candidate_id":"cand_1","action":"drop","rationale":"duplicate","idempotency_key":"rev-1"}}}
```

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

### 5. Precheck, cognition append, and configured reindex

```sh
mindcore --json lint-write --kind document --text "Concurrent WAL reads stay lock-free."
mindcore --json capture \
  --subject subj_project \
  --content "Precheck only." \
  --idempotency-key cap-dry \
  --source-id spec.policy \
  --quote-span '{"byte_start":0,"byte_end":8}' \
  --dry-run
mindcore --allow-admin-writes --json cognition append \
  --record-json '{"kind":"belief"}' \
  --expected-carrier-revision 1 \
  --idempotency-key cog-001
# Embed-only (requires `--features embed` plus configured endpoint and model):
# mindcore --allow-admin-writes --json reindex
```

### 6. Register as an MCP server (least-privilege by default)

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
