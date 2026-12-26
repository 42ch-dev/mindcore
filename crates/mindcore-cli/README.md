# mindcore-cli

`mindcore-cli` builds the standalone `mindcore` binary: a cross-platform (macOS, Linux, Windows) CLI, zero-daemon stdio MCP server, and embedded agent skill backed directly by Mindcore's SQLite and bare-Git storage.

## Install

```sh
cargo install mindcore-cli
```

From a repository checkout:

```sh
cargo install --locked --path crates/mindcore-cli
```

## Key capabilities

- **Zero-daemon stdio MCP (`mindcore mcp`)** — line-delimited JSON-RPC server over stdin/stdout with no sidecar daemon, Unix socket, TCP port, or Node runtime. Framing is CRLF-safe (strips trailing `\r\n` and `\n`), diagnostics go strictly to stderr, and protocol version negotiation matches the supported MCP list.
- **Least-privilege tool set by default** — exposes read/inspection tools and provenance-backed `mind_capture`. Administrative write tools (`mind_review`, `mind_knowledge_put`, `mind_adopt`, `mind_write_receipt`) stay hidden and refused unless `--allow-admin-writes` is passed on the command line (flag-only, never from env) and every call is still checked against live SQLite grants.
- **Embedded agent skill (`mindcore --skill`)** — prints the compiled-in [`SKILL.md`](https://github.com/42ch-dev/mindcore/blob/main/crates/mindcore-cli/SKILL.md) contract verbatim so agent instructions stay aligned with the installed binary.
- **Connection configuration without credentials** — configure via flags or `MINDCORE_*` environment variables (`MINDCORE_AUTHORITY_ROOT`, `MINDCORE_TENANT`, `MINDCORE_MIND_ID`, `MINDCORE_PRINCIPAL_ID`, optional `MINDCORE_JOURNAL_DIR`, optional `MINDCORE_MODE`).
- **Multi-process access modes (`--mode` / `MINDCORE_MODE`)** — `auto` (default), `read_only`, or `read_write`, mapping directly onto `mindcore_runtime::OpenMode`.
- **Structured errors and stable exit codes** — pass `--json` for machine-readable stdout and a single JSON error envelope `{ "code", "message", "details" }` on stderr, with documented stable exit codes.

## Quick usage

```sh
mindcore --skill
mindcore status --json
mindcore mcp
```

## Documentation

- [CLI and stdio MCP reference](https://github.com/42ch-dev/mindcore/blob/main/docs/cli-mcp.md)
- [Embedded agent skill (`SKILL.md`)](https://github.com/42ch-dev/mindcore/blob/main/crates/mindcore-cli/SKILL.md)
- [Storage compatibility](https://github.com/42ch-dev/mindcore/blob/main/docs/storage-compatibility.md)
- [SemVer and compatibility policy](https://github.com/42ch-dev/mindcore/blob/main/docs/semver.md)
- [License (Apache-2.0)](https://github.com/42ch-dev/mindcore/blob/main/LICENSE)
