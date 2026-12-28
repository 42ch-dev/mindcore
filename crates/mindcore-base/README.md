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

Typed capture provenance (`document_span`, `conversation_ref`, `manual_note` under `extensions.mindcore`) is validated in `mindcore-runtime` and classified in `mindcore-spi`: only `document_span` is a file anchor with byte coordinates, while `conversation_ref` and `manual_note` are attribution anchors without byte spans.

## Documentation

- [Mind model and persistence spec](https://github.com/42ch-dev/mindcore/blob/main/.agents/specs/architecture/mind-model.md)
- [Concepts and record model](https://github.com/42ch-dev/mindcore/blob/main/docs/concepts.md)
- [SemVer and compatibility policy](https://github.com/42ch-dev/mindcore/blob/main/docs/semver.md)
- [Apache-2.0 license](https://github.com/42ch-dev/mindcore/blob/main/LICENSE)
