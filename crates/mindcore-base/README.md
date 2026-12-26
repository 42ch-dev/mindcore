# mindcore-base

`mindcore-base` is an internal foundation crate of Mindcore, published publicly because crates.io requires transitive dependencies in the public dependency graph to be published alongside entry crates — most users should depend on an entry-point crate instead: [`mindcore-runtime`](https://github.com/42ch-dev/mindcore/blob/main/crates/mindcore-runtime/README.md) (Rust), [`mindcore-nshm`](https://github.com/42ch-dev/mindcore/blob/main/crates/mindcore-nshm/README.md) (Native Shell / TypeScript), or [`mindcore-cli`](https://github.com/42ch-dev/mindcore/blob/main/crates/mindcore-cli/README.md) (CLI / stdio MCP).

## What it provides

Storage-agnostic domain core with zero I/O, defining Mindcore's record, knowledge, cognition, and boundary types:

- `boundary` — caller identity type (`CallerId`).
- `cognition` — cognition carrier records, ordering, and append validation.
- `ids` — strongly typed identifiers (`MindId`, `SpaceId`, minting helpers).
- `ir` — intermediate representations, wire conversions, and borrowed-transaction repository traits.
- `knowledge` — scoped knowledge entry rules, provenance anchors, and adoption write port.
- `memory` — scoped recall query types.

## Documentation

- [Concepts and record model](https://github.com/42ch-dev/mindcore/blob/main/docs/concepts.md)
- [SemVer and compatibility policy](https://github.com/42ch-dev/mindcore/blob/main/docs/semver.md)
- [License (Apache-2.0)](https://github.com/42ch-dev/mindcore/blob/main/LICENSE)
