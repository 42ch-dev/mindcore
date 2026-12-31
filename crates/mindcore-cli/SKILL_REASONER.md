## Installed Capability: Reasoner-Backed Settlement

This composed binary installs a `Reasoner`, so the following capabilities are available. Settlement runs in a single SQLite transaction under `read_write` and pure-SQLite `shared_sqlite` when `--journal-dir` / `MINDCORE_JOURNAL_DIR` is omitted (`read_only` refuses `READ_ONLY_SECONDARY`); configuring `--journal-dir` remains supported and uses the two-phase journal publisher path (exclusive `read_write`).

### CLI Subcommands

- `absorb` — settle one capture through the installed `Reasoner`: `--subject`, `--content` or `--content-json`, `--context`, `--kind-hint`, `--occurred-at`, `--idempotency-key`, and typed provenance via `--source-kind`/`--source-ref` (or `--source-id` + `--quote-span` / `--extensions-json`). Returns `{response, receipt, replayed}`.
- `absorb-pending` — sweep and settle already-pending candidates for one subject: `--subject`, optional `--context`, optional `--max-candidates` (default `32`, range `1..=256`), and mandatory `--idempotency-key`. Returns `{items, has_more}` where each item carries `candidate_id`, `status`, and `record_ids` (when settled) or `escalation` (when escalated).
- `consolidate` — consolidate stable Memory records into Knowledge and Cognition for one subject: `--subject`, optional `--context`, optional `--max-records` (default `32`, range `1..=256`), optional `--target knowledge|cognition|both` (default `both`), and mandatory `--idempotency-key`. Returns `{items, settled_knowledge_ids, superseded_knowledge_ids, settled_cognition_ids, escalations, has_more, replayed}`.

### MCP Tools

- `mind_absorb` — settle one capture through the installed `Reasoner`; same argument shape as `mind_capture`, without `auto_promote`.
- `mind_absorb_pending` — sweep and settle already-pending candidates for one subject; arguments are `subject`, optional `context`, optional `max_candidates` (default `32`, range `1..=256`), and mandatory `idempotency_key`; returns the same `{items, has_more}` report shape as `absorb-pending`.
- `mind_consolidate` — consolidate stable Memory records into Knowledge and Cognition; arguments are `subject`, optional `context`, optional `max_records` (default `32`, range `1..=256`), optional `target` (`"knowledge"`, `"cognition"`, or `"both"`, default `"both"`), and mandatory `idempotency_key`; returns the same `{items, settled_knowledge_ids, superseded_knowledge_ids, settled_cognition_ids, escalations, has_more, replayed}` report shape as `consolidate`.
