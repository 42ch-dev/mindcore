## Installed Capability: Reasoner-Backed Settlement

This composed binary installs a `Reasoner`, so the following capabilities are available. Settlements publish through the journal, so configure `MINDCORE_JOURNAL_DIR` (or `--journal-dir`).

### CLI Subcommands

- `absorb` — settle one capture through the installed `Reasoner`: `--subject`, `--content` or `--content-json`, `--context`, `--kind-hint`, `--occurred-at`, `--idempotency-key`, and typed provenance via `--source-kind`/`--source-ref` (or `--source-id` + `--quote-span` / `--extensions-json`).

### MCP Tools

- `mind_absorb` — settle one capture through the installed `Reasoner`; same argument shape as `mind_capture`, without `auto_promote`.
