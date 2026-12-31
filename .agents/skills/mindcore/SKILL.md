---
name: mindcore
description: Use when interacting with a Mindcore tenant authority via the `mindcore` CLI or stdio MCP server (`mindcore mcp`). Delegates to `mindcore --skill` for the authoritative contract.
sync_commit: "eecfbc9f7a5d57e50fdaa4d3d09e0cddf5b68c40"
covered_paths:
  - "crates/mindcore-cli/SKILL.md"
  - "docs/cli-mcp.md"
---

# mindcore

Run `mindcore --skill` before invoking Mindcore CLI commands or configuring `mindcore mcp`.

That command prints the exact specification embedded in the installed binary (flags, `MINDCORE_*` environment variables, multi-process access modes, `--json` error envelope, exit codes `1`–`5`, subcommands, least-privilege and `--allow-admin-writes` MCP tools, and workflow examples).

If `mindcore` is not on `PATH`, read [crates/mindcore-cli/SKILL.md](../../../crates/mindcore-cli/SKILL.md) or [docs/cli-mcp.md](../../../docs/cli-mcp.md).
