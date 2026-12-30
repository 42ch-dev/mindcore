# mindcore-cli

`mindcore-cli` is an entry-point crate that builds the standalone `mindcore` binary for macOS, Linux, and Windows. The binary provides a command-line interface, a stdio Model Context Protocol server without a daemon, and an embedded agent skill. It uses Mindcore's SQLite and bare-Git storage directly.

## Install

Install the crate from crates.io with Cargo:

```sh
cargo install mindcore-cli
```

Install the crate from a repository checkout with Cargo:

```sh
cargo install --locked --path crates/mindcore-cli
```

## Capabilities

The `mindcore` binary provides these capabilities:

- `mindcore mcp` runs a line-delimited JSON-RPC server over stdin and stdout without a sidecar daemon, Unix socket, TCP port, or Node runtime. It strips trailing `\r\n` and `\n` line endings and writes diagnostics only to stderr. Protocol version negotiation matches the supported MCP list.
- The default MCP tool set follows least privilege with 15 tools: read and inspection tools including `mind_status`, `mind_candidates_list`, `mind_frame`, `mind_knowledge_retired`, `mind_knowledge_history`, `mind_cognition_read`, and source reads, plus provenance-backed `mind_capture` and read-only `mind_lint_write`. Ten administrative write tools (`mind_review`, `mind_knowledge_put`, `mind_cognition_append`, `mind_knowledge_supersede`, `mind_knowledge_revoke`, `mind_adopt`, `mind_write_receipt`, `mind_source_write`, `mind_memory_update`, and `mind_memory_delete`) stay hidden from `tools/list` and refuse calls unless you pass `--allow-admin-writes` on the command line. Calling a hidden admin tool without that flag returns `ADMIN_WRITES_DISABLED` with MCP `isError: true`. Passing `--auto-promote` to `capture` or `auto_promote: true` to `mind_capture` also requires `--allow-admin-writes` and live `review` plus `records_write` grants. Environment variables never enable `--allow-admin-writes`, and live SQLite grants still govern every call.
- CLI commands cover lifecycle bootstrap and inspection (`init`, `mind create|list|get`, `subject ensure`, `grant list`, `candidates list`, `frame`, `status`, `recall-context`, `recall`, `search` (hybrid lexical-plus-vector ranking when an `Embedder` is installed, lexical fallback otherwise), `knowledge list|get|retired|history`, `cognition` read, `source read|passage`, read-only `lint-write`, and `capture` with typed provenance (`document_span` default, `conversation_ref`, `manual_note`) via `--source-kind`/`--source-ref` or `--extensions-json`) and admin writes (`grant issue|revoke`, `review`, `knowledge put|supersede|revoke`, `cognition append`, `adopt`, `write-receipt`, `source write`, `source import`, and `memory update|delete`). An `embed` build with a configured embedder adds `reindex` and `mind_reindex_vectors`.
- MCP tools with structured payloads support LLM-friendly shorthand in addition to raw JSON objects: `mind_knowledge_put` accepts `entry` or shorthand fields such as `canonical_name` (or `title`) and `summary`, `mind_review` accepts `decision` or `action` shorthand, and `mind_cognition_append` accepts `record` or belief shorthand. Supplying both the raw object and shorthand fields returns `INVALID_INPUT`. `mind_lint_write` also accepts shorthand knowledge and cognition fields. Full field defaults are listed in the [CLI and stdio MCP reference](https://github.com/42ch-dev/mindcore/blob/main/docs/cli-mcp.md#llm-friendly-schemas-and-shorthand-inputs).
- `mindcore-cli` is also a composable library: `MindcoreCliBuilder` / `MindcoreApp` let downstream consumers inject `MindProviders` (including `Embedder` and `Reasoner`), a single `Embedder` via the `MindcoreCliBuilder::embedder(Arc<dyn Embedder>)` shorthand, `IngestProviders`, `AdoptionRoute`, `HostServices`, custom server name and version, a skill addendum, and custom MCP tool handlers. Call `MindcoreApp::serve_stdio` to run the composed stdio MCP server; passing `Command::Mcp` to `MindcoreApp::execute` refuses with `INVALID_INPUT` and directs callers to `serve_stdio`. Advertise-only-what-is-installed keeps reasoner-backed `absorb` and `deliberate` out of the default binary. The opt-in `deliberation` Cargo feature forwards `mindcore-runtime/deliberation` while staying network-free with no HTTP client or Tokio dependency. Cargo features are `default = []`, `deliberation`, and `embed`; the opt-in `embed` feature links `mindcore-embed` HTTP support.
- `mindcore --skill` prints the compiled-in [`SKILL.md`](https://github.com/42ch-dev/mindcore/blob/main/crates/mindcore-cli/SKILL.md) contract and appends capability sections only for installed capabilities: [`SKILL_REASONER.md`](https://github.com/42ch-dev/mindcore/blob/main/crates/mindcore-cli/SKILL_REASONER.md) when a `Reasoner` enables `absorb`, [`SKILL_DELIBERATION.md`](https://github.com/42ch-dev/mindcore/blob/main/crates/mindcore-cli/SKILL_DELIBERATION.md) with the `deliberation` feature plus a `Reasoner`, and the embed section `SKILL_EMBED_MD` (headed `## Vector Reindex (configured embedder)`) when `reindex` is installed. Any host `skill_addendum` is appended last. Capability sections are chosen from pure configuration with no network I/O.
- You configure connections without credentials by passing flags or setting `MINDCORE_*` environment variables. Supported variables are `MINDCORE_AUTHORITY_ROOT`, `MINDCORE_TENANT`, `MINDCORE_MIND_ID` (required by `init`; optional for `mind create` and `mind list`), `MINDCORE_PRINCIPAL_ID`, optional `MINDCORE_JOURNAL_DIR`, and optional `MINDCORE_MODE`. An `embed` build also reads optional `MINDCORE_EMBED_ENDPOINT` and `MINDCORE_EMBED_MODEL`. `mindcore init` idempotently creates the authority root, tenant, Mind, and default subject and prints a credential-free MCP config.
- Multi-process access modes use `--mode` or `MINDCORE_MODE` and map to `mindcore_runtime::OpenMode`. Accepted values are `auto` as the default, `read_only`, and `read_write`. Under `shared_sqlite`, pure-SQLite `review`, `memory update`, `memory delete`, and `capture --auto-promote` run concurrently when `--journal-dir` is omitted; attaching `--journal-dir` keeps two-phase projection `read_write`-only.
- Pass `--json` for machine-readable stdout. On failure with `--json`, stderr gets one JSON line `{ "code", "message", "details" }` and stdout stays empty. Without `--json`, stderr prints `CODE: message`. Exit codes are stable: `1` for internal errors, `2` for invalid input (including `WRITE_LINT_FAILED` and usage errors), `3` for authorization and permission refusals (`NOT_AUTHORIZED`, `READ_ONLY_SECONDARY`, `ADMIN_WRITES_DISABLED`), `4` for missing resources or uninitialized stores, and `5` for conflicts, writer locks, or frozen spaces.

## Write Lint and prechecks

External content writes run deterministic Write Lint before committing. A lint refusal has code `WRITE_LINT_FAILED` with `details` carrying `"code": "WRITE_LINT_FAILED"`, `"retry_class": "terminal"`, and `"violations"` where each item holds `rule`, `field`, `message`, and a remediation `hint`. Secret values are never echoed. See the [Write Lint reference](https://github.com/42ch-dev/mindcore/blob/main/docs/cli-mcp.md#write-lint-refusals-and-read-only-prechecks).

Three read-only prechecks run the same checks without writing:

- `mindcore lint-write` needs no `--allow-admin-writes` flag. Pass `--kind memory|knowledge|cognition|document` and a payload from `--content-json`, `--entry-json`, `--record-json`, `--text`, or `--file`. Memory lint also accepts `--subject`, `--context`, and `--extensions-json`. The CLI `lint-write` command accepts no shorthand: knowledge requires a complete `KnowledgeEntry` JSON and cognition requires a complete cognition record JSON.
- `--dry-run` on `capture`, `knowledge put`, `cognition append`, `memory update`, and `source write` (not `memory delete`) runs Write Lint and writes nothing. Admin subcommands with `--dry-run` still require `--allow-admin-writes`. `capture --auto-promote --dry-run` needs no admin flag and never promotes. Dry runs skip write-side checks such as idempotency key validation and the positive `expected_carrier_revision` check.
- MCP `mind_lint_write` is one of the 15 default least-privilege tools. It takes `kind` and the matching payload: `content` (a string or JSON object for memory), `entry` for knowledge, `record` for cognition, or `text` for document, plus optional `subject`, `context`, and `extensions`. It accepts shorthand knowledge and cognition fields. When rules find violations it returns `isError: true` with `WRITE_LINT_FAILED` in `content[0].text` rather than an `{ ok: false }` success payload.

A clean CLI or MCP precheck returns `{"ok": true, "violations": []}`. When violations exist, `lint-write`, `--dry-run`, and `mind_lint_write` report the `WRITE_LINT_FAILED` error: exit code `2` on the CLI with per-violation `hint` values in `details.violations`, or `isError: true` over MCP.

## Cognition append

Appending a cognition record is an administrative write on both entry points. Bare `cognition` with no subcommand remains the read path.

- CLI `cognition append` requires `--allow-admin-writes`, `--record-json` or `--file` for the record object, `--expected-carrier-revision` (must be greater than `0` on a real write), and `--idempotency-key`. Optional `--dry-run` runs lint only. A committed write returns `{record_id, carrier_revision, append_seq, receipt, replayed}`.
- MCP `mind_cognition_append` is admin-only and appears in `tools/list` only with `--allow-admin-writes`. It requires `expected_carrier_revision` and `idempotency_key` and returns `{record_id, carrier_revision, append_seq, receipt, replayed}` (or `isError: true` on refusal). Supply either a raw `record` object or shorthand fields: `statement`, `evidence` (an array of id strings or `{kind, id}` objects), `record_id` (deterministic default), `kind` (`"belief"`), `holder_id` (defaults to the Mind carrier), `target_id` (defaults to `prop_<record_id>`), `q_value` (`0.8`), `assessor_id` (current principal), and `assessed_at` or `effective_at` (current RFC 3339 time). Shorthand requires a non-empty `statement`. Mixing raw `record` with shorthand fields returns `INVALID_INPUT`.

Both paths delegate to `Mind::cognition_append`, which enforces live `knowledge_write` grants, idempotent replay for operation `"cognition.append"` (same key and request returns `replayed: true`; same key and different request refuses with a conflict), cited evidence existence and live readability, and the carrier revision fence. Any refusal leaves storage unchanged.

## Opt-in embed feature

The `embed` Cargo feature is off by default. `default = []` links no HTTP client and stays network-free. Enable embeddings when installing:

```sh
cargo install mindcore-cli --features embed
cargo install --locked --path crates/mindcore-cli --features embed
```

`embed` adds non-credential `--embed-endpoint` and `--embed-model` flags (or `MINDCORE_EMBED_ENDPOINT` and `MINDCORE_EMBED_MODEL`) for an OpenAI-compatible HTTP endpoint. No API key or credential flag or variable is accepted. Both values must be set: partial configuration returns `INVALID_INPUT` even when a host injected an `Embedder`. When both are set and no `Embedder` is injected, an HTTP embedder is constructed and probed once for its dimension when a Mind is opened to execute a command or MCP tool call. An injected `Embedder` takes precedence over endpoint flags.

`reindex` and `mind_reindex_vectors` rebuild vector caches under the configured embedding identity:

- `reindex` is an admin command with no arguments of its own and requires `--allow-admin-writes`. `mind_reindex_vectors` is its admin-only MCP tool and takes no arguments. Both return `{document_sections, knowledge_entries, memory_records, batches}` from `Mind::reindex_vectors`.
- Both are advertised only when `embed` is compiled and an embedder is configured (either both endpoint and model set, or an `Embedder` injected through `MindcoreCliBuilder::embedder` or `providers`). When configured, `reindex` appears in `--help`, `--skill` appends the `SKILL_EMBED_MD` section, and admin `tools/list` includes `mind_reindex_vectors`. All three check pure configuration without probing the endpoint, and `--skill` exits `0` without network calls.
- When unconfigured, they stay hidden. Without the `embed` feature, `reindex` is not a compiled subcommand. In an `embed` build without a configured embedder, CLI `reindex` fails with `CAPABILITY_UNAVAILABLE` (exit `2`), and MCP omits `mind_reindex_vectors` from `tools/list` and answers `Unknown tool` to `tools/call`.

## Quick usage

Run these commands to print the skill, inspect status, or start the stdio MCP server:

```sh
mindcore --skill
mindcore init --json
mindcore status --json
mindcore mcp
```

## Documentation

- [CLI and stdio MCP reference](https://github.com/42ch-dev/mindcore/blob/main/docs/cli-mcp.md)
- [Embedded agent skill `SKILL.md`](https://github.com/42ch-dev/mindcore/blob/main/crates/mindcore-cli/SKILL.md)
- [Storage compatibility](https://github.com/42ch-dev/mindcore/blob/main/docs/storage-compatibility.md)
- [SemVer and compatibility policy](https://github.com/42ch-dev/mindcore/blob/main/docs/semver.md)
- [Apache-2.0 license](https://github.com/42ch-dev/mindcore/blob/main/LICENSE)
