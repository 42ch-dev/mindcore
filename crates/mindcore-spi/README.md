# mindcore-spi

`mindcore-spi` is an internal foundation crate of Mindcore, published publicly because crates.io requires transitive dependencies in the public dependency graph to be published alongside entry crates — most users should depend on an entry-point crate instead: [`mindcore-runtime`](https://github.com/42ch-dev/mindcore/blob/main/crates/mindcore-runtime/README.md) (Rust), [`mindcore-nshm`](https://github.com/42ch-dev/mindcore/blob/main/crates/mindcore-nshm/README.md) (Native Shell / TypeScript), or [`mindcore-cli`](https://github.com/42ch-dev/mindcore/blob/main/crates/mindcore-cli/README.md) (CLI / stdio MCP).

## What it provides

Capability and workflow contract traits pinned to published SPOKE DTOs, with no storage backend, network layer, or model SDK:

- `SpiMindWorkflows` and `WorkflowBinding` — workflow orchestration over DTO-only storage bindings (`recall_context`, `absorb`, `route_recall`, and feature-gated `deliberate`).
- `Reasoner`, `PromptReasoner`, `Embedder`, `PolicyHook`, and `DomainLens` — host-supplied reasoning, embedding, policy, and domain-lens seams.
- `HostServices` — timer and blocking-work execution ownership passed in by the host.
- `DocumentStore` and related knowledge/adoption traits — backend-neutral document and lineage contracts.

## Cargo features

- `default = ["deliberation"]` — includes `SpiMindWorkflows::deliberate`, its prompt schema, and the `deliberate_snapshot` / `commit_cognition` ports on `WorkflowBinding`.
- Use `default-features = false` to disable `deliberation` for persistence-only builds.

## Documentation

- [Concepts and record model](https://github.com/42ch-dev/mindcore/blob/main/docs/concepts.md)
- [SemVer and compatibility policy](https://github.com/42ch-dev/mindcore/blob/main/docs/semver.md)
- [License (Apache-2.0)](https://github.com/42ch-dev/mindcore/blob/main/LICENSE)
