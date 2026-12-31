---
name: mindcore
description: Use when interacting with a Mindcore tenant authority via the `mindcore` CLI or stdio MCP server (`mindcore mcp`). Delegates to `mindcore --skill` for the authoritative contract.
sync_commit: "f78666023f50da1bcd0d90c9b2f851512adc85bb"
covered_paths:
  - "crates/mindcore-cli/SKILL.md"
  - "docs/cli-mcp.md"
---

# mindcore

Run `mindcore --skill` before invoking Mindcore CLI commands or configuring `mindcore mcp`.

That command prints the exact specification embedded in the installed binary (flags, `MINDCORE_*` environment variables, multi-process access modes, `--json` error envelope, exit codes `1`–`5`, subcommands, least-privilege and `--allow-admin-writes` MCP tools, and workflow examples).

If `mindcore` is not on `PATH`, read [crates/mindcore-cli/SKILL.md](../../../crates/mindcore-cli/SKILL.md) or [docs/cli-mcp.md](../../../docs/cli-mcp.md).
