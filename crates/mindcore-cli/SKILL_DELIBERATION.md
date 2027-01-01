## Installed Capability: Deliberation

This composed binary installs a `Reasoner` with the `deliberation` Cargo feature, so the following capabilities are available. Settlement uses the pure-SQLite single-transaction path when `--journal-dir` / `MINDCORE_JOURNAL_DIR` is omitted (`read_write` and pure-SQLite `shared_sqlite`; `read_only` refuses `READ_ONLY_SECONDARY`); `--journal-dir` remains supported for the exclusive two-phase journal publisher path.

### CLI Subcommands

- `deliberate` — deliberate one cognition target over explicit evidence: `--target-json` or `--file`, optional `--evidence-json` (JSON array of `{"id","text"}`, default `[]`), optional `--timeout-ms` (default `30000`), and optional `--idempotency-key` for replaying the same deliberation.

### MCP Tools

- `mind_deliberate` — deliberate one cognition target over explicit evidence; arguments are `target`, optional `evidence` (array of `{"id","text"}`), optional `timeout_ms`, and optional `idempotency_key`.
