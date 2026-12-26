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
- The default tool set follows least privilege and exposes read tools, inspection tools, and provenance-backed `mind_capture`. The administrative write tools `mind_review`, `mind_knowledge_put`, `mind_adopt`, and `mind_write_receipt` stay hidden and refused unless you pass `--allow-admin-writes` on the command line. Environment variables never enable `--allow-admin-writes`, and live SQLite grants still govern every call.
- `mindcore --skill` prints the compiled-in [`SKILL.md`](https://github.com/42ch-dev/mindcore/blob/main/crates/mindcore-cli/SKILL.md) contract unchanged so agent instructions match the installed binary.
- You configure connections without credentials by passing flags or setting `MINDCORE_*` environment variables. Supported variables are `MINDCORE_AUTHORITY_ROOT`, `MINDCORE_TENANT`, `MINDCORE_MIND_ID`, `MINDCORE_PRINCIPAL_ID`, optional `MINDCORE_JOURNAL_DIR`, and optional `MINDCORE_MODE`.
- Multi-process access modes use `--mode` or `MINDCORE_MODE` and map to `mindcore_runtime::OpenMode`. Accepted values are `auto` as the default, `read_only`, and `read_write`.
- Pass `--json` for machine-readable stdout. On failure, the command prints one JSON error envelope `{ "code", "message", "details" }` on stderr and exits with a documented stable exit code.

## Quick usage

Run these commands to print the skill, inspect status, or start the stdio MCP server:

```sh
mindcore --skill
mindcore status --json
mindcore mcp
```

## Documentation

- [CLI and stdio MCP reference](https://github.com/42ch-dev/mindcore/blob/main/docs/cli-mcp.md)
- [Embedded agent skill `SKILL.md`](https://github.com/42ch-dev/mindcore/blob/main/crates/mindcore-cli/SKILL.md)
- [Storage compatibility](https://github.com/42ch-dev/mindcore/blob/main/docs/storage-compatibility.md)
- [SemVer and compatibility policy](https://github.com/42ch-dev/mindcore/blob/main/docs/semver.md)
- [Apache-2.0 license](https://github.com/42ch-dev/mindcore/blob/main/LICENSE)
