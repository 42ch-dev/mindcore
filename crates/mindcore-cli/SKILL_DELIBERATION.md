## Installed Capability: Deliberation

This composed binary installs a `Reasoner` with the `deliberation` Cargo feature, so the following capabilities are available. Settlements publish through the journal, so configure `MINDCORE_JOURNAL_DIR` (or `--journal-dir`).

### CLI Subcommands

- `deliberate` — deliberate one cognition target over explicit evidence: `--target-json` or `--file`, optional `--evidence-json` (JSON array of `{"id","text"}`, default `[]`), optional `--timeout-ms` (default `30000`).

### MCP Tools

- `mind_deliberate` — deliberate one cognition target over explicit evidence; arguments are `target`, optional `evidence` (array of `{"id","text"}`), and optional `timeout_ms`.
