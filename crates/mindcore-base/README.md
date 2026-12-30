# mindcore-base

`mindcore-base` is an internal foundation crate of Mindcore. Because crates.io requires public transitive dependencies on the registry, Mindcore publishes this crate with the entry-point crates. Most users should depend on an entry-point crate instead:

- [`mindcore-runtime`](https://github.com/42ch-dev/mindcore/blob/main/crates/mindcore-runtime/README.md) for Rust hosts.
- [`mindcore-nshm`](https://github.com/42ch-dev/mindcore/blob/main/crates/mindcore-nshm/README.md) for Native Shell and TypeScript hosts.
- [`mindcore-cli`](https://github.com/42ch-dev/mindcore/blob/main/crates/mindcore-cli/README.md) for the command-line tool and stdio MCP server.

## What it provides

This crate holds the storage-agnostic domain core and performs no input or output. It defines these modules for Mindcore's record, knowledge, cognition, and boundary types:

- `boundary` defines the caller identity type `CallerId`.
- `cognition` defines cognition carrier records, ordering, append validation, and `derive_mind_state` / `MindStateView` deriving the carrier's current `MindState` surfaced in the unified `MindFrame` `cognition` layer.
- `ids` defines typed identifiers `MindId` and `SpaceId` and provides minting helpers.
- `ir` defines intermediate representations, wire conversions, and borrowed-transaction repository traits.
- `knowledge` defines scoped knowledge entry rules, provenance anchors, and the adoption write port.
- `memory` defines scoped recall query types.
- `tokenize` defines deterministic CJK and ASCII lexical tokenization used by Memory and Knowledge ranking.
- `write_lint` defines the pure Write Lint rules and report types.

Typed capture provenance (`document_span`, `conversation_ref`, `manual_note` under `extensions.mindcore`) is validated in `mindcore-runtime` and classified in `mindcore-spi`: only `document_span` is a file anchor with byte coordinates, while `conversation_ref` and `manual_note` are attribution anchors without byte spans.

## Write Lint

`write_lint` runs the shared deterministic write rules with zero LLM calls, zero network access, and zero I/O. Secret values are never echoed in messages or hints.

Each finding is a `WriteLintViolation { rule, field, message, hint }`. Build a `WriteLintReport { ok, violations }` with `WriteLintReport::from_violations`, which sorts violations by `(field, rule, message)`, deduplicates them, and sets `ok` when `violations` is empty.

`MAX_TEXT_BYTES` is `65_536` bytes, the capture text ceiling. `lint_text(field, text)` checks the content floor plus length, secret, and control-character rules. `lint_document(text)` reports on field `"bytes"` and checks the content floor, secret, and control-character rules without the `MAX_TEXT_BYTES` ceiling, because documents keep their own size contract.

| Rule id constant | Value | What it flags |
| --- | --- | --- |
| `RULE_SECRET_LEAK` | `"secret_leak"` | Secret or credential-shaped content |
| `RULE_BLANK_CONTENT` | `"blank_content"` | Empty or whitespace-only text where a floor applies |
| `RULE_PLACEHOLDER_CONTENT` | `"placeholder_content"` | Placeholder-only markers such as `TODO` or `TBD` |
| `RULE_TEXT_TOO_LONG` | `"text_too_long"` | Text exceeding `MAX_TEXT_BYTES` |
| `RULE_EMPTY_SHELL_KNOWLEDGE` | `"empty_shell_knowledge"` | Knowledge entry with no summary, attributes, state, or computable content |
| `RULE_UNAUTHORIZED_FIELD` | `"unauthorized_field"` | Caller-supplied `collection`, `owner`, or `viewpoint` owned by the Mind facade |
| `RULE_ILLEGAL_CONTROL_CHAR` | `"illegal_control_char"` | C0/C1 control characters other than `\n`, `\r`, and `\t` |
| `RULE_PROVENANCE_INVALID` | `"provenance_invalid"` | Provenance that breaks the typed provenance contract |
| `RULE_EVIDENCE_UNAVAILABLE` | `"evidence_unavailable"` | Cited cognition evidence missing or not live-readable by the caller |

`WRITE_LINT_FAILED` (`"WRITE_LINT_FAILED"`) is the refusal details code callers attach to failed write lint checks.

Structured entry points cover the write targets:

- `lint_knowledge(entry)` checks Knowledge rules, including `empty_shell_knowledge` and the summary floor on nonblank summaries.
- `lint_memory(content, extensions)` and `lint_memory_content(content)` check capture content and, when present, `extensions.mindcore` provenance. Missing or whitespace-only `content.text` emits no `blank_content` because capture treats it as the zero-candidate drop path. `structured` and `cognition` subtrees are scanned for keys and string values with the length, secret, and control-character rules.
- `lint_cognition_record(record)` scans every string value in a cognition record with the floor and text rules.
- `lint_provenance_namespace(namespace)` and `lint_provenance(extensions)` validate typed provenance under `extensions.mindcore`.
- `lint_unauthorized_fields(object)` flags top-level `collection`, `owner`, and `viewpoint`.

For cited cognition evidence, `cited_evidence(record)` returns the sorted, distinct `CitedEvidence { kind, id }` items named in `basis.evidence`, and `evidence_unavailable_violation(&evidence)` builds the matching `evidence_unavailable` violation. `mindcore-base` does not read storage itself, so callers such as `Mind::lint_write` check existence and live readability and pass missing or unreadable references through that helper.

## Documentation

- [Mind model and persistence spec](https://github.com/42ch-dev/mindcore/blob/main/.agents/specs/architecture/mind-model.md)
- [Concepts and record model](https://github.com/42ch-dev/mindcore/blob/main/docs/concepts.md)
- [SemVer and compatibility policy](https://github.com/42ch-dev/mindcore/blob/main/docs/semver.md)
- [Apache-2.0 license](https://github.com/42ch-dev/mindcore/blob/main/LICENSE)
