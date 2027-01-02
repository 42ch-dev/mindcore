# Use the CLI and stdio MCP server

Use `mindcore` (built by the `mindcore-cli` crate) to access a Mindcore tenant authority directly over SQLite and bare-Git storage.
The single binary runs a CLI, a stdio JSON-RPC 2.0 MCP server, and an embedded agent skill.

It needs no sidecar daemon, Unix socket, TCP port, or Node runtime.
In its default build it links no `libp2p`, `spoke-connect`, HTTP client, or Tokio, because it depends on `mindcore-base` and `mindcore-runtime` with `default-features = false, features = ["spoke"]` and polls on a single-threaded executor. The default build is network-free. The opt-in `embed` Cargo feature (not in `default`) adds an OpenAI-compatible HTTP embedder (`mindcore-embed`) and the `reindex` command plus the `mind_reindex_vectors` tool.
The binary runs on macOS, Linux, and Windows.
The same crate is also a Rust library. Downstream consumers build their own CLI and stdio MCP binary with `MindcoreCliBuilder` and `MindcoreApp` and inject providers, server identity, a skill addendum, and custom MCP tools (see [Compose your own CLI and MCP binary](#compose-your-own-cli-and-mcp-binary)).

To print the embedded contract, run `mindcore --skill`. The source is [`crates/mindcore-cli/SKILL.md`](../crates/mindcore-cli/SKILL.md). A default build prints that file verbatim. A build or composed binary with a configured or injected capability appends the matching capability sections from pure configuration, with no network I/O.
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
| `--journal-dir <PATH>` | `MINDCORE_JOURNAL_DIR` | No | Optional durable journal directory for two-phase settlement (`review`, `absorb`, `absorb-pending`, `consolidate`). Omit it for single-transaction pure-SQLite settlement where supported. |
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
  Pure-SQLite `review`, `capture --auto-promote`, `mind_capture` with `auto_promote: true`, `absorb`, `absorb-pending`, `consolidate`, `mind_absorb`, `mind_absorb_pending`, `mind_consolidate`, `deliberate`, and `mind_deliberate` also run concurrently under `shared_sqlite` when `--journal-dir` is omitted (gated by a live `review` grant for `review`, `capture --auto-promote`, `absorb`, and `absorb-pending` paths; `capture --auto-promote` also requires live `records_write`; `absorb`, `absorb-pending`, `consolidate`, `deliberate`, and `mind_deliberate` require an installed `Reasoner`; `consolidate` / `mind_consolidate` and `deliberate` / `mind_deliberate` require live `recall`, `knowledge_read`, and `knowledge_write` grants, and under `shared_sqlite` `consolidate` / `mind_consolidate` admit only `--target cognition` / `target: "cognition"` while `knowledge` and `both` require `read_write`, and `deliberate` / `mind_deliberate` also require the `deliberation` Cargo feature).
  Read-only receipt lookups via `write-receipt` and `mind_write_receipt` also work in `shared_sqlite` and `read_only` modes without exclusive `read_write` ownership (still requiring `--allow-admin-writes` and live grants).
  Operations that require `read_write` fail with `READ_ONLY_SECONDARY` (exit `3`).
  Those operations are `mind create`, `review` / `capture --auto-promote` / `mind_capture` with `auto_promote: true` / `absorb` / `absorb-pending` / `consolidate` / `mind_absorb` / `mind_absorb_pending` / `mind_consolidate` / `deliberate` / `mind_deliberate` when `--journal-dir` is attached (two-phase file projection, or exclusive-writer settlement for consolidation and deliberation), two-phase settlement of unsettled write receipts, publisher-bound `memory update` / `memory delete` (pure-SQLite updates and deletions settle under `shared_sqlite` when `--journal-dir` is omitted), `knowledge put`, `knowledge supersede`, `knowledge revoke`, `adopt`, and all bare-Git and `ingest` operations.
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
| `escalations list` | List live escalation markers for this Mind (`{"escalations": [MindEscalation]}`). Default least-privilege tier; requires a live unrestricted space `recall` grant. Does not require `--allow-admin-writes`. | Global flags only. |
| `frame` | Assemble a deterministic `MindFrame` via the authenticated frame composition. | `--request-json` or `--file` (complete replay payload), or ergonomic flags: `--subject`, `--counterparty-id`, `--scene-ctx`, `--query`, `--selection`, `--max-items`, `--k`, `--per-document-cap`, `--budget`, `--min-reserve`, `--now`, `--host-ext-json`, `--watermark-json`. |
| `status` | Verify authority access, effective `access_mode`, `mind_status`, `carrier_entry_id`, `collection`, and `allow_admin_writes`. | Global flags only. |
| `recall-context` | Pack a budgeted `ContextPack` of memory records and knowledge entries; the registered cognition carrier is excluded from the Knowledge slot and token charge. | `--subject`, `--selection` (default `{"mode":"subject_all"}`, with modes `subject_all`, `shared_only`, and `selected_contexts`), `--max-items` (default `20`), `--max-bytes`, `--query`, `--cursor`, `--max-tokens` (default `2048`), and optional `--knowledge-reserve` (Knowledge byte reserve clamped to `--max-tokens`. When omitted and both slots exist, defaults to an equal bidirectional water-filling split, and unused bytes flow back to memory). |
| `recall` | Recall live memory records for a subject. | `--subject`, `--selection` (default `{"mode":"subject_all"}`), `--max-items` (default `20`), `--max-bytes`, `--query`, `--cursor`. |
| `search` | Rank admitted document sections matching a query; hybrid ranking when an `Embedder` is installed, lexical fallback otherwise. | `--query`, `--limit` (default `10`). |
| `knowledge list` | List admitted knowledge entries, with keyset pagination when `--limit` or `--cursor` is supplied (`--cursor` without `--limit` defaults page size to `50`). | `--limit`, `--cursor`. |
| `knowledge get` | Fetch one knowledge entry, optionally at a pinned revision. | `--entry-id`, `--revision`. |
| `knowledge retired` | List retired (superseded or revoked) non-document knowledge entries. Output carries `entries` and `next_cursor`. | `--limit` (default `50`, `1..=512`), optional opaque `kr1.` `--cursor`. |
| `knowledge history` | Walk one entry's persisted supersession history chain. Output carries `entry_id`, `nodes`, `cycle`, and `truncated`. | `--entry-id`. |
| `cognition` | Read derived cognition records and `MindState`. | Global flags only. |
| `lint-write` | Read-only Write Lint precheck for one external write. Takes full JSON payloads only, with no shorthand flags. A clean input prints `{"ok": true, "violations": []}` and exits `0`; non-empty violations fail with the `WRITE_LINT_FAILED` error envelope (exit `2`, per-violation hints in `details.violations[]`) and write nothing. | `--kind memory\|knowledge\|cognition\|document`; payload `--content-json` (memory object), `--entry-json` (full `KnowledgeEntry`), `--record-json` (full cognition record object), `--text` (document text), or `--file`; memory options `--subject`, `--context`, `--extensions-json`. |
| `source read` | Read a source document at the authorized head or a pinned version. | `--entry-id`, `--version`. |
| `source passage` | Cut a UTF-8 byte-range passage from a pinned source document version. | `--entry-id`, `--version`, `--byte-start`, `--byte-end`. |
| `absorb` | Settle one capture through a host-injected `Reasoner` (host-composed binaries only; never advertised by the default binary). Returns `{response, receipt, replayed}`. | Same flags as `capture` without `--auto-promote`. Without `--journal-dir`, each candidate settles through the public write boundaries in its own transaction under `read_write` and pure-SQLite `shared_sqlite` (`read_only` refuses `READ_ONLY_SECONDARY`); `--journal-dir` / `MINDCORE_JOURNAL_DIR` remains supported for the two-phase journal publisher path. |
| `absorb-pending` | Sweep and settle already-pending candidates for one subject through a host-injected `Reasoner` (host-composed binaries only; never advertised by the default binary). Returns `{items, has_more, next_cursor}`; each item carries `candidate_id`, `status`, and `record_ids` when settled or `escalation` (`candidate_id`, `rationale`, `cited_record_ids`) when escalated. | `--subject`, optional `--context`, optional `--max-candidates` (default `32`, range `1..=256`), mandatory `--idempotency-key`, optional opaque `--cursor` from a previous `next_cursor`, optional `--skip-escalated` (default `false`). Follows the same per-candidate settlement rule as `absorb`: each candidate settles in its own write-boundary transaction, not one transaction across the sweep. |
| `consolidate` | Explicitly consolidate one subject's live Memory records into Knowledge and Cognition through a host-injected `Reasoner` (host-composed binaries only; never advertised by the default binary). Returns `{items, settled_knowledge_ids, superseded_knowledge_ids, settled_cognition_ids, escalations, has_more, replayed, next_cursor}`. Reads stay pure; repeated keys replay with zero provider calls. | `--subject`, optional `--context`, optional `--max-records` (default `32`, range `1..=256`), optional `--target` (`knowledge`, `cognition`, or `both`; default `both`), mandatory `--idempotency-key`, optional opaque `--cursor` from a previous `next_cursor`; each cursor page requires a fresh `--idempotency-key` (reusing a key with another cursor refuses `IDEMPOTENCY_CONFLICT`). Settles per item through the public write boundaries with a target-specific pre-provider guard: without `--journal-dir`, `shared_sqlite` admits only `cognition` while `knowledge`/`both` require `read_write`; `read_only` refuses `READ_ONLY_SECONDARY`. |
| `deliberate` | Deliberate one cognition target over explicit evidence (host-composed binaries with the `deliberation` Cargo feature and an injected `Reasoner`; never advertised by the default binary). | `--target-json` or `--file`, optional `--evidence-json` (JSON array of `{"id","text"}`, default `[]`), optional `--timeout-ms` (default `30000`), optional `--idempotency-key` for replaying the same deliberation. Without `--journal-dir`, settlement runs in pure SQLite under `read_write` and pure-SQLite `shared_sqlite` (`read_only` refuses `READ_ONLY_SECONDARY`); with `--journal-dir` attached it requires exclusive `read_write` ownership. |
| `capture` | Capture one memory with a mandatory idempotency key and typed provenance. `--source-kind` defaults to `document_span` (`--source-id` plus `--quote-span`). Stays pending by default; `--auto-promote` is an explicit pure-storage/migration escape hatch (prefer `absorb` / `absorb-pending` when a `Reasoner` is installed). | `--subject`, `--content` or `--content-json`, `--context`, `--kind-hint`, `--occurred-at` (RFC 3339), `--idempotency-key` (`1..=128` bytes, no control characters), `--source-kind document_span\|conversation_ref\|manual_note` (default `document_span`), `--source-ref` (`conversation_id:turn_id:message_id` or JSON object with those fields for `conversation_ref`; `author_id:note` with first `:` splitting or JSON object with `author_id`/`note` for `manual_note`), or `--extensions-json` supplying `extensions.mindcore` provenance. Non-document `--source-kind` values accept complete `extensions.mindcore` members for the same `provenance_kind` without `--source-ref`, and a conflicting `provenance_kind` is refused (`INVALID_INPUT`). Non-document kinds refuse `--source-id`/`--quote-span` and byte fields with `INVALID_INPUT` and never fabricate byte spans. Opt-in `--auto-promote` requires `--allow-admin-writes`, pre-checks live `review` + `records_write` grants before capturing so authorization failure leaves no pending candidate, runs in `read_write` and pure-SQLite `shared_sqlite` when `--journal-dir` is omitted, and refuses `READ_ONLY_SECONDARY` in `read_only` or when `--journal-dir` is attached in `shared_sqlite`. Read-only `--dry-run` runs Write Lint and writes nothing. It prints `{"ok": true, "violations": []}` on a clean input and returns the `WRITE_LINT_FAILED` refusal when lint finds violations. No admin flag is needed, even with `--auto-promote`, and a dry-run never promotes. |

### Administrative writes

Pass `--allow-admin-writes` on the command line to enable these subcommands.
Without that flag, they fail with `ADMIN_WRITES_DISABLED` (exit `3`).
Even with the flag set, every call is checked against live SQLite grants.

| Subcommand | Purpose | Key flags |
| --- | --- | --- |
| `grant issue` | Issue a grant in the target Mind. | `--grantee`, `--capability` (repeatable or comma-separated), optional `--subject`, `--context-id` (repeatable or comma-separated), `--shared-access` (requires at least one `--context-id`), `--expires-at` (RFC 3339), `--idempotency-key`. |
| `grant revoke` | Revoke an existing grant with optimistic concurrency check. | `--grant-id`, `--expected-revision`, `--idempotency-key`. |
| `review` | Settle a pending memory candidate. | `--candidate-id`, `--decision-json` or `--file`, and `--idempotency-key` (pure-SQLite in `shared_sqlite` when `--journal-dir` is omitted; attaching `--journal-dir` in `shared_sqlite` refuses `READ_ONLY_SECONDARY`). |
| `cognition append` | Append one validated cognition record through `Mind::cognition_append`. The runtime enforces live grants, idempotent replay, provenance, cited-evidence existence and live readability, the carrier revision fence, and Write Lint. Returns `{record_id, carrier_revision, append_seq, receipt, replayed}`. Takes a full cognition record JSON only, with no shorthand flags. `cognition` without a subcommand remains the read path. | `--record-json` (full record object) or `--file`, `--expected-carrier-revision` (must be `> 0` when not `--dry-run`), mandatory `--idempotency-key`, optional read-only `--dry-run`. |
| `knowledge put` | Write a knowledge entry with an optional optimistic concurrency check. | `--entry-json` or `--file`, `--expected-base-revision`, `--idempotency-key`, optional read-only `--dry-run`. |
| `knowledge supersede` | Mark a live knowledge entry superseded by another live entry. | `--entry-id`, `--expected-base-revision`, `--superseding-entry-id`, `--idempotency-key`. |
| `knowledge revoke` | Withdraw a live knowledge entry without a successor. | `--entry-id`, optional `--expected-base-revision`, `--idempotency-key`. |
| `adopt` | Adopt a shared knowledge entry from a `KnowledgeAdoptRequest`. | `--request-json` or `--file`. |
| `write-receipt` | Resolve a write receipt in the `memory`, `document`, or `knowledge` namespace. | `--kind memory\|document\|knowledge`, `--operation`, `--idempotency-key`, `--request-id`, `--digest`. |
| `source write` | Write one bare-Git source document (`spec.*`) searchable by `search` and readable via `source read` / `source passage`. | `--entry-id`, `--text` or `--file`, optional `--expected-base-revision`, `--request-id`, optional read-only `--dry-run`. |
| `source import` | Import one or more UTF-8 source files as a create-only batch. `--file` paths are normalized into a valid relative display path (absolute roots, drive prefixes, and `.`/`..` segments removed); a path with no valid relative form returns a structured `INVALID_INPUT` instead of dropping provenance. | `--batch-id`, repeatable `--file`. |
| `memory update` | Update one live memory record's content with optimistic concurrency. | `--record-id`, `--expected-revision`, `--idempotency-key`, `--content-json` or `--file` content JSON object, optional read-only `--dry-run` (`space_id` is forced by the runtime; requires live `records_write`). |
| `memory delete` | Tombstone one live memory record with optimistic concurrency (content is emptied and the tombstone retained). | `--record-id`, `--expected-revision`, `--idempotency-key`, optional `--reason` (requires live `records_write`). |
| `escalations dismiss` | Dismiss one escalation marker (returns the dismissed `MindEscalation` JSON). Admin tier: requires `--allow-admin-writes` and a live space-wide `review` or `admin` grant; `Mind::dismiss_escalation` enforces the same unrestricted space grant and refuses `READ_ONLY_SECONDARY` on a read-only handle. | `--escalation-id`. |
| `retention stats` | Report retained receipt, journal, escalation, and candidate counts (8 fields: `pending_receipts`, `settled_receipts`, `settled_receipts_with_payload`, `applied_journal_rows`, `unsettled_journal_rows`, `escalation_markers`, `pending_candidates`, `consumed_candidates`). Journal states are `pending`, `applied`, `quarantined`, and `deferred`: `applied_journal_rows` counts every `state = 'applied'` row, `unsettled_journal_rows` counts every `state <> 'applied'` row, and `escalation_markers` counts only active `state = 'applied'` escalation markers: the three escalation ops (`mindcore.absorb.escalation`, `mindcore.consolidate.escalation`, `mindcore.deliberate.escalation`) whose `receipt_id` has no applied `mindcore.escalation.dismissed` row, plus applied `mindcore.absorb.decision` rows whose `$.escalations` array has at least one item whose `{receipt_id}:{candidate_id}` escalation id has no applied dismissal row, so a non-applied escalation row, a dismissed op marker, and a fully dismissed absorb decision are not markers. Admin tier: requires `--allow-admin-writes` and a live space-wide grant carrying the `admin` capability (the capability `minds::create` provisions by default); reads work in `read_only`, `shared_sqlite`, and `read_write` but still require that live admin grant. | Global flags only. |
| `retention compact` | Compact expired settled receipt payloads, expired applied journal rows, and expired pending candidates in one transaction. Only `state = 'applied'` journal rows past the cutoff are deleted; non-applied rows, `mindcore.escalation.dismissed` rows, and active escalation markers survive, while the three escalation ops with an applied dismissal of their `receipt_id` and `mindcore.absorb.decision` rows whose `$.escalations` items are all dismissed (or empty/missing) are reclaimable like ordinary applied rows. Admin tier: requires `--allow-admin-writes`, a live space-wide `admin` grant, a writable SQLite mode (`read_only` refuses `READ_ONLY_SECONDARY`), and a non-frozen space (`SPACE_FROZEN`); returns `{settled_receipts_compacted, applied_journal_rows_pruned, expired_candidates_swept}`. | Optional `--now <RFC3339>` (default current UTC time). |

`--dry-run` is supported on `capture`, `knowledge put`, `cognition append`, `memory update`, and `source write` (`memory delete` has no `--dry-run`). It runs `Mind::lint_write` over the command's payload and writes nothing to SQLite or Git. A dry-run on `knowledge put` or `cognition append` also accepts only full JSON (`--entry-json` or `--record-json`), just like the real write.

- Admin commands keep their admin gate on a dry-run. `knowledge put`, `cognition append`, `memory update`, and `source write` all check `--allow-admin-writes` before running `--dry-run` and fail with `ADMIN_WRITES_DISABLED` (exit `3`) without it.
- `capture --dry-run` needs no admin flag. `capture --auto-promote --dry-run` is also exempt from `--allow-admin-writes` and never promotes.
- Required flags and JSON still have to parse, including `--idempotency-key` and `--expected-carrier-revision` on `cognition append`. A dry-run skips write-side checks that do not belong to lint, such as idempotency-key byte validation, the `> 0` carrier revision check, and the current-revision fence. For `cognition append`, it also checks cited evidence for `evidence_unavailable` because that is part of `Mind::lint_write`.
- A clean dry-run prints `{"ok": true, "violations": []}` and exits `0`. A dirty one returns the `WRITE_LINT_FAILED` envelope below with exit `2` and writes nothing.

### Embed-only reindex

When the binary is built with `--features embed` and a non-credential embedding endpoint and model are configured (`--embed-endpoint` + `--embed-model`, or `MINDCORE_EMBED_ENDPOINT` + `MINDCORE_EMBED_MODEL`), `reindex` becomes available (admin-gated):

| Subcommand | Purpose | Key flags |
| --- | --- | --- |
| `reindex` | Embed and store vectors for document sections, live knowledge entries, and live memory records under the configured embedding identity via `Mind::reindex_vectors`. Returns `{document_sections, knowledge_entries, memory_records, batches}`. Advertised in `--help`, `--skill`, and admin `tools/list` only when compiled with `embed` and configured from pure configuration without probing the endpoint. Invoking `reindex` while unconfigured fails with `CAPABILITY_UNAVAILABLE` (exit `2`). | `--allow-admin-writes` (checked after the configured gate); global `--embed-endpoint` and `--embed-model` or `MINDCORE_EMBED_ENDPOINT` and `MINDCORE_EMBED_MODEL`. |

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
| `2` | Invalid input or usage error | `INVALID_INPUT`, `INVALID_STATUS`, `CURSOR_INVALID`, `WRITE_LINT_FAILED`, `CAPABILITY_UNAVAILABLE` |
| `3` | Authorization or permission refusal | `NOT_AUTHORIZED`, `READ_ONLY_SECONDARY`, `ADMIN_WRITES_DISABLED`, `SUBJECT_FENCED`, `HARD_LINK_REFUSED` |
| `4` | Missing resource or uninitialized store | `NOT_FOUND`, `KNOWLEDGE_ENTRY_NOT_FOUND`, `NOT_INITIALIZED` |
| `5` | Conflict, lock, or frozen state | `IDEMPOTENCY_CONFLICT`, `REVISION_CONFLICT`, `STORED_REVISION_STALE`, `SPACE_FROZEN`, `WRITER_LOCKED`, `KNOWLEDGE_ENTRY_ALREADY_EXISTS`, `CANDIDATE_CONSUMED`, `IMPORT_CONFLICT`, `SOURCE_RETIRED`, `MIGRATION_REQUIRED` |

### Write Lint refusals and read-only prechecks

The write subcommands and MCP tools call into `Mind` operations that run the shared deterministic Write Lint (see [Concepts: Write Lint](concepts.md#write-lint) for the covered writes and rules). On the CLI, `capture`, `knowledge put`, `source write`, `source import`, `cognition append`, `memory update`, `review` overrides, `absorb` on a composed binary, and `consolidate`'s settlement writes all reach that gate, as do `mind_capture`, `mind_knowledge_put`, `mind_source_write`, `mind_cognition_append`, `mind_memory_update`, and `mind_consolidate`'s settlement writes over MCP. A refused write surfaces top-level `code: "WRITE_LINT_FAILED"` and exit code `2` on the CLI. MCP tool calls return `isError: true` with the same JSON error envelope. `details` carries `code`, `retry_class`, and `violations[]`. Every violation item has `rule`, `field`, `message`, and a remediation `hint`, and secret values are never echoed:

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

Representative rules include `secret_leak`, `blank_content`, `placeholder_content`, `text_too_long`, `empty_shell_knowledge`, `unauthorized_field`, `illegal_control_char`, `provenance_invalid`, and `evidence_unavailable`. Read the full rule contract in [`mind-model.md`](../.agents/specs/architecture/mind-model.md) and [`facade.md`](../.agents/specs/architecture/facade.md#the-operations).

Three read-only prechecks call `Mind::lint_write` and write nothing: CLI `lint-write`, CLI `--dry-run` on the supported writes, and MCP `mind_lint_write`. None of them returns a dirty `{"ok": false, ...}` report on stdout:

- A clean precheck returns `{"ok": true, "violations": []}` (CLI prints it to stdout and exits `0`, and MCP returns it with `isError: false`).
- When violations exist, all three return the `WRITE_LINT_FAILED` refusal above: CLI exit `2` with stderr output (one JSON line under `--json`, stdout empty), and MCP `isError: true` with the JSON error envelope in `content[0].text`.
- Structural input errors are also refused. Malformed JSON in `--entry-json` fails as `INVALID_INPUT` on CLI `lint-write`, and a malformed cognition record that passes pure lint rules fails record validation in `Mind::lint_write`.

CLI `lint-write` takes full payloads only. It has no shorthand flags: `--kind knowledge` requires `--entry-json` (or `--file`) containing a complete `KnowledgeEntry` JSON object, `--kind cognition` requires `--record-json` (or `--file`) containing a complete cognition record object, and `--kind memory` requires `--content-json` (or `--file`) containing a memory content JSON object. `--kind document` takes `--text` or `--file`.

MCP `mind_lint_write` accepts `content` (a string or JSON object), `entry`, `record`, or `text` for the matching `kind`, plus optional `subject`, `context`, and `extensions`. For `knowledge` and `cognition` it builds the entry or record from the same shorthand fields accepted by `mind_knowledge_put` and `mind_cognition_append`, then lints it. `mind_lint_write` is part of the default least-privilege tool set and does not require `--allow-admin-writes`.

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
13. `mind_capture`, which requires `subject`, `content`, `idempotency_key`, and typed provenance (`source_kind` default `document_span` with `extensions.mindcore.{source_id, quote_span}`, or `conversation_ref`/`manual_note` via `source_ref`, JSON, or complete `extensions.mindcore` members for the same `provenance_kind` without `source_ref`; conflicting `provenance_kind` and byte fields for non-document kinds are refused); optional `auto_promote` boolean (default `false`, an explicit pure-storage/migration escape hatch; prefer `mind_absorb` / `mind_absorb_pending` when a `Reasoner` is installed) requires `--allow-admin-writes`, live `review` + `records_write` grants, runs in `read_write` or pure-SQLite `shared_sqlite` when `--journal-dir` is omitted, and refuses `READ_ONLY_SECONDARY` in `read_only` or when `--journal-dir` is attached in `shared_sqlite`
14. `mind_candidates_list`, which mirrors CLI `candidates list` (`subject`, optional `status` `pending|consumed`, `limit`, `cursor`; requires a live `review` grant)
15. `mind_lint_write`, a read-only Write Lint precheck (`kind` `memory|knowledge|cognition|document`; payload `content`, `entry`, `record`, or `text`, optional `subject`, `context`, `extensions`, and shorthand knowledge or cognition fields) that writes nothing. It returns `{"ok": true, "violations": []}` on a clean input and `WRITE_LINT_FAILED` with `isError: true` and per-violation hints when lint finds violations.
16. `mind_escalations_list`, which lists live escalation markers as `{"escalations": [MindEscalation]}` (closed `{}` arguments; requires a live unrestricted space `recall` grant; mirrors CLI `escalations list`)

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
11. `mind_escalation_dismiss`, which dismisses one escalation marker (`escalation_id`, closed; requires `--allow-admin-writes` and a live space-wide `review` or `admin` grant; mirrors CLI `escalations dismiss`)
12. `mind_retention_stats`, which reports retained receipt, journal, escalation, and candidate counts (closed `{}` arguments; requires `--allow-admin-writes` and a live space-wide `admin` grant; mirrors CLI `retention stats`)
13. `mind_retention_compact`, which compacts expired receipts, journal rows, and pending candidates (optional `now` RFC 3339 string, closed; requires `--allow-admin-writes` and a live space-wide `admin` grant; mirrors CLI `retention compact`)

### LLM-friendly schemas and shorthand inputs

`mind_knowledge_put`, `mind_cognition_append`, and `mind_review` advertise complete JSON Schemas with descriptions, enums, defaults, and required fields. Each accepts a complete raw object (`entry`, `record`, or `decision`) or shorthand fields. Raw inputs remain compatible, and supplying both returns `INVALID_INPUT`. `mind_lint_write` also accepts shorthand knowledge and cognition fields so an agent can precheck the same shorthand payload it plans to write. This shorthand belongs to MCP only. On the CLI, `knowledge put` and `cognition append` take `--entry-json` and `--record-json` full JSON objects (or `--file`), and `lint-write` likewise takes full JSON with no shorthand flags.

- `mind_knowledge_put` shorthand: `canonical_name` (or `title`), `summary`, `content`/`text`, `entry_type` (default `"fact"`), `entry_id` (optional; deterministic `ke.<slug>-<hash>` from canonical_name + idempotency_key), `status` (default `"confirmed"`), `schema_version` (default `1`), `revision` (default `1`), `tags`, `source_id` (default `manual:<entry_id>`), `source_anchor`; requires `idempotency_key`.
- `mind_cognition_append` shorthand: `statement`, `evidence` (array of id strings or `{kind,id}` objects), `record_id` (deterministic default), `kind` (`"belief"`), `holder_id` (default the Mind carrier), `target_id` (default `prop_<record_id>`), `q_value` (default `0.8`), `assessor_id` (default current principal), `assessed_at`/`effective_at` (default now RFC 3339); requires `expected_carrier_revision` and `idempotency_key`.
- `mind_review` shorthand: `action` (`promote|fragment|drop`) plus optional `rationale`/`reason`, `content_override`, `kind`, `fragments`; requires `candidate_id` and `idempotency_key`.

### Capability-gated tools (host-composed binaries and opt-in embed only)

The default `mindcore` binary never advertises these tools.
A binary composed with `MindcoreCliBuilder` exposes them only when the matching provider is installed; an `embed`-feature build exposes `mind_reindex_vectors` only when an embedder is configured:

- `mind_absorb` appears when a `Reasoner` is injected and settles one capture through it.
- `mind_absorb_pending` appears when a `Reasoner` is injected and sweeps already-pending candidates for one subject; its arguments are `subject`, optional `context`, optional `max_candidates` (default `32`, range `1..=256`), mandatory `idempotency_key`, optional `cursor`, and optional `skip_escalated` (default `false`), and it returns the same `{items, has_more, next_cursor}` report shape as `absorb-pending`.
- `mind_consolidate` appears when a `Reasoner` is injected and explicitly consolidates one subject's live Memory records into Knowledge and Cognition; its arguments are `subject`, optional `context`, optional `max_records` (default `32`, range `1..=256`), optional `target` (`knowledge`, `cognition`, or `both`; default `both`), mandatory `idempotency_key`, and optional `cursor`, and it returns the same report shape as `consolidate`. Each cursor page requires a fresh `idempotency_key`; reusing a key with another cursor refuses `IDEMPOTENCY_CONFLICT`.
- `mind_deliberate` appears when a `Reasoner` is injected and the `deliberation` Cargo feature is enabled; its arguments are `target`, optional `evidence` (array of `{"id","text"}`), optional `timeout_ms`, and optional `idempotency_key`.
- `mind_reindex_vectors` appears when the opt-in `embed` Cargo feature is compiled and an embedder is configured (injected or via `--embed-endpoint` + `--embed-model` / `MINDCORE_EMBED_ENDPOINT` + `MINDCORE_EMBED_MODEL`); it takes no arguments, is admin-only, and returns `{document_sections, knowledge_entries, memory_records, batches}`. When unconfigured it is absent from `tools/list` and `Unknown tool`.

`absorb`, `absorb-pending`, `consolidate`, `mind_absorb`, `mind_absorb_pending`, and `mind_consolidate` run pure-SQLite settlement when `--journal-dir` / `MINDCORE_JOURNAL_DIR` is omitted (`read_write` and pure-SQLite `shared_sqlite`; `read_only` refuses `READ_ONLY_SECONDARY`); for `consolidate` / `mind_consolidate`, `shared_sqlite` admits only `--target cognition` (or `target: "cognition"`), while `knowledge` and `both` require `read_write`; configuring `--journal-dir` switches `absorb` and `absorb-pending` to the exclusive two-phase journal publisher path and requires exclusive `read_write` for `consolidate` as well. `deliberate` and `mind_deliberate` run pure-SQLite settlement when `--journal-dir` is omitted (`read_write` and pure-SQLite `shared_sqlite`; `read_only` refuses `READ_ONLY_SECONDARY`) and require exclusive `read_write` when `--journal-dir` is attached.
Live SQLite grants still govern every call.

## Opt-in embed feature

`mindcore-cli` declares `default = []` and an opt-in `embed` Cargo feature (`embed = ["dep:mindcore-embed"]`). The dependency uses `mindcore-embed` with `default-features = false, features = ["http"]`, so `embed` adds `HttpEmbedder` over `ureq` and rustls without `local-discover`. The default build links no HTTP client and performs no network I/O. `mindcore-cli` also has an opt-in `deliberation` feature (`deliberation = ["mindcore-runtime/deliberation"]`) that forwards the runtime's reasoner-driven settlement leg and stays network-free. See the feature table in [SemVer](semver.md#cargo-features).

Building with `--features embed` adds non-credential `--embed-endpoint` and `--embed-model` (or `MINDCORE_EMBED_ENDPOINT` and `MINDCORE_EMBED_MODEL`) plus `reindex` and `mind_reindex_vectors`. It accepts no API key or credential variable. Both endpoint and model must be set, and partial configuration returns `INVALID_INPUT` even when a host injected an `Embedder`. Binary `mcp` checks this before it starts serving stdio. When both values are set and the host injected no embedder, `mindcore` constructs the HTTP embedder and probes it once for its dimension when a Mind is opened or executed, then injects it into the runtime providers. An injected `Embedder` wins over flag configuration. The configured or injected embedder enables vector `reindex` (only with the `embed` feature), hybrid `search`, query vector embedding for `frame`, and hybrid `recall-context`.

Advertisement follows what is installed without probing the endpoint:

- `reindex` appears in `--help`, the embed section is appended by `--skill`, and `mind_reindex_vectors` appears in `tools/list` when `--allow-admin-writes` is set only when the binary is compiled with `embed` and an embedder is configured (complete endpoint and model) or injected into the composition. All three checks read pure configuration.
- `--help` and `--skill` never probe or open a store. With partial embed configuration they still succeed (`--skill` exits `0`) and omit the embed capability.
- When compiled without `embed`, all three surfaces hide the capability: `reindex` is not a compiled subcommand (an unknown subcommand returns `INVALID_INPUT`, exit `2`), and `mind_reindex_vectors` is absent from `tools/list` and returns `Unknown tool`.
- When compiled with `embed` but unconfigured and with no injected embedder, all three surfaces also hide the capability: CLI `reindex` returns `CAPABILITY_UNAVAILABLE` (exit `2`), and MCP `mind_reindex_vectors` returns `Unknown tool`.
- `mind_reindex_vectors` takes no arguments, is admin-only, and returns `{document_sections, knowledge_entries, memory_records, batches}` from `Mind::reindex_vectors`. See [Semantic retrieval and vectors](concepts.md#semantic-retrieval-and-vectors) and [`embedding-vector-store.md`](../.agents/specs/data/embedding-vector-store.md) for backfill freshness and admission rules.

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
    .providers(MindProviders { embedder, reasoner, policy_hook, lens: None, prompt_extensions: Vec::new() })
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

`MindcoreCliBuilder` accepts the full `MindProviders` bundle (`embedder`, `reasoner`, `policy_hook`, `prompt_extensions`, `lens`), optional `IngestProviders`, `AdoptionRoute`, and `HostServices`, custom server name and version, an MCP executable command (`mcp_command`, separate from the `server_name` config key), a skill addendum, and any number of `CustomTool` handlers (each may be marked `.admin_only(true)`). It also adds `.prompt_extension(...)` / `.prompt_extensions(...)` (Layer 3 modules appended to every opened Mind's prompt composition), `.human_review_policy()` (installs `HumanReviewPolicy`), and `.bounded_auto_policy()` (explicitly selects `BoundedAutoPolicy`); a `MindProviders` with no `policy_hook` keeps the runtime's `BoundedAutoPolicy` default, and an explicit `.policy_hook(...)` is never overwritten. For an embedder alone, `.embedder(Arc<dyn Embedder>)` is shorthand for setting `MindProviders.embedder`. An injected embedder is available regardless of whether `embed` was compiled, because `search`, `frame`, and `recall-context` take their embedder from `MindProviders`. Only `reindex` and `mind_reindex_vectors` require the `embed` Cargo feature on top of a configured or injected embedder.
The runnable example is [`crates/mindcore-cli/examples/custom_provider_cli.rs`](../crates/mindcore-cli/examples/custom_provider_cli.rs), built with `cargo build -p mindcore-cli --examples --features deliberation`; it relies on the default `BoundedAutoPolicy` and attaches one Layer 3 `PromptExtension` through `.prompt_extension(...)`.

Capabilities are advertised truthfully (`advertise-only-what-is-installed`):

- The default `mindcore` binary injects no providers and never advertises `absorb`, `absorb-pending`, `consolidate`, or `deliberate` in CLI help, `--skill`, or MCP `tools/list`; invoking `absorb`, `absorb-pending`, or `consolidate` fails with `CAPABILITY_UNAVAILABLE` (CLI) or `Unknown tool` (MCP). On a default build without the `deliberation` Cargo feature, `deliberate` is an unrecognized subcommand (`INVALID_INPUT`, exit `2`); a build with the `deliberation` feature but no installed `Reasoner` hides it from `--help` and returns `CAPABILITY_UNAVAILABLE`.
- A composed binary's `--skill` output appends only the capability sections for installed providers (`SKILL_REASONER.md` when a `Reasoner` or `Judge` is installed, `SKILL_JUDGE_MD` when a `Judge` is installed, and `SKILL_DELIBERATION_MD` with a `Reasoner` plus the `deliberation` feature) plus the consumer `skill_addendum`.
- Injecting a `Reasoner` or a System One `Judge` (`.judge(Arc<dyn Judge>)`) unlocks `absorb`, `absorb-pending`, `consolidate`, `mind_absorb`, `mind_absorb_pending`, and `mind_consolidate`. Under `(Some(Judge), None)`, non-generative judgment legs run through `Judge` while generative or uncertain legs hold `Pending` or return `ReasonerUnavailable`. See [`judge-capability.md`](../.agents/specs/architecture/judge-capability.md) and the outer [`mindcore-judge`](../crates/mindcore-judge/README.md) adapter README.
- Injecting a `Reasoner` with the opt-in `deliberation` Cargo feature unlocks `deliberate` and `mind_deliberate` (`Judge` alone never unlocks them). The feature forwards `mindcore-runtime/deliberation` and keeps every build 100% network-free (no HTTP client, no Tokio).
- Injecting an `Embedder` makes `recall-context` hybrid-rank memory with the embedder (no reasoner call), makes `frame` embed its retrieval text into the runtime retrieval channel as the query vector, and makes `search` run hybrid admitted document ranking; without an `Embedder`, `search` falls back to lexical ranking. See the [mindcore-embed README](../crates/mindcore-embed/README.md) for an embedder you can pass with `.embedder(...)` or `MindProviders`.
- `absorb`, `absorb-pending`, `consolidate`, `mind_absorb`, `mind_absorb_pending`, and `mind_consolidate` run pure-SQLite settlement when `--journal-dir` / `MINDCORE_JOURNAL_DIR` is omitted (`read_write` and pure-SQLite `shared_sqlite`; `read_only` refuses `READ_ONLY_SECONDARY`), and for `consolidate` / `mind_consolidate` `shared_sqlite` admits only `--target cognition` (or `target: "cognition"`) while `knowledge` and `both` require `read_write`; `--journal-dir` switches `absorb` and `absorb-pending` to the exclusive two-phase journal publisher path and requires exclusive `read_write` for `consolidate` as well. `deliberate` and `mind_deliberate` run pure-SQLite settlement when `--journal-dir` is omitted (`read_write` and pure-SQLite `shared_sqlite`; `read_only` refuses `READ_ONLY_SECONDARY`) and require exclusive `read_write` when `--journal-dir` is attached. The bundled [`custom_provider_cli.rs`](../crates/mindcore-cli/examples/custom_provider_cli.rs) example shows zero-boilerplate `BoundedAutoPolicy` settlement and a Layer 3 `PromptExtension`.
- The opt-in `embed` feature (not in `default`) adds non-credential `--embed-endpoint` and `--embed-model` configuration and advertises `reindex` and `mind_reindex_vectors` only when an embedder is configured or injected. Default builds link no HTTP client and stay network-free. See [Opt-in embed feature](#opt-in-embed-feature).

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

Precheck writes without writing anything, or pass `--dry-run` on a write command:

```sh
# Clean document precheck: prints {"ok": true, "violations": []} and exits 0.
mindcore --json lint-write --kind document --text "Concurrent WAL reads stay lock-free."

# Dirty document precheck: exits 2 and prints WRITE_LINT_FAILED on stderr (stdout stays empty).
mindcore --json lint-write --kind document --text "TODO"

# Capture dry-run: lints content and provenance, writes nothing, needs no admin flag.
mindcore --json capture \
  --subject subj_project \
  --content "Precheck only." \
  --idempotency-key cap-dry \
  --source-id spec.policy \
  --quote-span '{"byte_start":0,"byte_end":8}' \
  --dry-run

# Knowledge dry-run (admin-gated, full KnowledgeEntry JSON only) follows the same rules.
```

To append a cognition record from the CLI, pass a complete record JSON in `--record-json` whose `holder` is `{ "kind": "knowledge_entry", "namespace": "mindcore", "id": "<carrier_entry_id>" }` and whose `view` is `"current"`. Read `carrier_entry_id` from `mindcore status --json`, and pass the carrier's current `revision` as `--expected-carrier-revision` (`> 0`). Appending requires `--allow-admin-writes` and live `knowledge_write`. With an `embed` build and configured endpoint and model, backfill vectors with `mindcore --allow-admin-writes --json reindex`. See [`facade.md`](../.agents/specs/architecture/facade.md#the-operations) and [`mindcore-cli.md`](../.agents/specs/applications/mindcore-cli.md) for the normative record and CLI contracts.

## Find the agent skill

- `.agents/skills/mindcore/SKILL.md` is a thin repository entry point that tells agents to run `mindcore --skill`, so instructions never drift from the installed binary.
- [`crates/mindcore-cli/SKILL.md`](../crates/mindcore-cli/SKILL.md) is the embedded source returned by `mindcore --skill` (the default binary prints it verbatim; a configured `embed` build or composed binary appends capability sections for installed providers and its `skill_addendum` from pure configuration without network I/O), guarded by automated drift tests in `crates/mindcore-cli` under both the default and `--features embed` builds.
