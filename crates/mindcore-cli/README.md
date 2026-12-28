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
- The default tool set follows least privilege: read and inspection tools including `mind_candidates_list`, `mind_frame`, `mind_knowledge_retired`, `mind_knowledge_history`, provenance-backed `mind_capture`, and source reads. Administrative write tools (`mind_review`, `mind_knowledge_put`, `mind_knowledge_supersede`, `mind_knowledge_revoke`, `mind_adopt`, `mind_write_receipt`, `mind_source_write`, `mind_memory_update`, and `mind_memory_delete`) stay hidden and refused unless you pass `--allow-admin-writes` on the command line. Passing `--auto-promote` to `capture` or `auto_promote: true` to `mind_capture` also requires `--allow-admin-writes` and live `review` plus `records_write` grants. Environment variables never enable `--allow-admin-writes`, and live SQLite grants still govern every call.
- CLI commands cover lifecycle bootstrap and inspection (`init`, `mind create|list|get`, `subject ensure`, `grant list`, `candidates list`, `frame`, `status`, `recall-context`, `recall`, `search` (hybrid lexical-plus-vector ranking when an `Embedder` is installed, lexical fallback otherwise), `knowledge list|get|retired|history`, `cognition`, `source read|passage`, and `capture` with typed provenance (`document_span` default, `conversation_ref`, `manual_note`) via `--source-kind`/`--source-ref` or `--extensions-json`) and admin writes (`grant issue|revoke`, `review`, `knowledge put|supersede|revoke`, `adopt`, `write-receipt`, `source write`, `source import`, and `memory update|delete`).
- `mindcore-cli` is also a composable library: `MindcoreCliBuilder` / `MindcoreApp` let downstream consumers inject `MindProviders` (including `Embedder` and `Reasoner`), `IngestProviders`, `AdoptionRoute`, `HostServices`, custom server name/version, a skill addendum, and custom MCP tool handlers, and call `MindcoreApp::serve_stdio` to run the composed stdio MCP server (`MindcoreApp::execute(Command::Mcp)` refuses with `INVALID_INPUT` directing callers to `serve_stdio`). Advertise-only-what-is-installed keeps reasoner-backed `absorb`/`deliberate` out of the default binary; the opt-in `deliberation` Cargo feature forwards `mindcore-runtime/deliberation` while staying network-free (no HTTP client or Tokio dependency).
- `mindcore --skill` prints the compiled-in [`SKILL.md`](https://github.com/42ch-dev/mindcore/blob/main/crates/mindcore-cli/SKILL.md) contract for the default binary; a composed binary appends `SKILL_REASONER.md` (when a `Reasoner` is installed) and `SKILL_DELIBERATION.md` (with `deliberation` plus a `Reasoner`) plus any skill addendum, so agent instructions match the installed binary.
- You configure connections without credentials by passing flags or setting `MINDCORE_*` environment variables. Supported variables are `MINDCORE_AUTHORITY_ROOT`, `MINDCORE_TENANT`, `MINDCORE_MIND_ID` (required by `init`; optional for `mind create` and `mind list`), `MINDCORE_PRINCIPAL_ID`, optional `MINDCORE_JOURNAL_DIR`, and optional `MINDCORE_MODE`. `mindcore init` idempotently creates the authority root, tenant, Mind, and default subject and prints a credential-free MCP config.
- Multi-process access modes use `--mode` or `MINDCORE_MODE` and map to `mindcore_runtime::OpenMode`. Accepted values are `auto` as the default, `read_only`, and `read_write`. Under `shared_sqlite`, pure-SQLite `review`, `memory update`, `memory delete`, and `capture --auto-promote` run concurrently when `--journal-dir` is omitted; attaching `--journal-dir` keeps two-phase projection `read_write`-only.
- Pass `--json` for machine-readable stdout. On failure, the command prints one JSON error envelope `{ "code", "message", "details" }` on stderr and exits with a documented stable exit code.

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
