# mindcore-spi

`mindcore-spi` is an internal foundation crate of Mindcore. Because crates.io requires public transitive dependencies on the registry, Mindcore publishes this crate with the entry-point crates. Most users should depend on an entry-point crate instead:

- [`mindcore-runtime`](https://github.com/42ch-dev/mindcore/blob/main/crates/mindcore-runtime/README.md) for Rust hosts.
- [`mindcore-nshm`](https://github.com/42ch-dev/mindcore/blob/main/crates/mindcore-nshm/README.md) for Native Shell and TypeScript hosts.
- [`mindcore-cli`](https://github.com/42ch-dev/mindcore/blob/main/crates/mindcore-cli/README.md) for the command-line tool and stdio MCP server.

## What it provides

This crate defines capability and workflow contract traits pinned to published SPOKE data transfer objects, or DTOs. It includes no storage backend, network layer, or model SDK:

- `SpiMindWorkflows` and `WorkflowBinding` define workflows over DTO-only storage bindings for `recall_context`, `absorb`, `route_recall`, and feature-gated `deliberate`.
- `Reasoner`, `PromptReasoner`, `Embedder`, `PolicyHook`, and `DomainLens` define host-supplied traits for reasoning, embedding, policy, and domain lenses.
- `HostServices` passes timer and blocking-work execution ownership from the host.
- `DocumentStore` and related knowledge and adoption traits define backend-neutral document and lineage contracts.
- `frame` defines `MindFrame`, `FrameSession`, `CompletenessFlags`, and typed `SuppressionReason`.
- `KnowledgeReadPlan` configures bounded Knowledge page reads and optional `knowledge_reserve` byte budgeting for `recall_context`.

## Cargo features

`default = ["deliberation"]` includes `SpiMindWorkflows::deliberate`, its prompt schema, and the `deliberate_snapshot` and `commit_cognition` ports on `WorkflowBinding`. Set `default-features = false` to disable `deliberation` for persistence-only builds.

## Documentation

- [Concepts and record model](https://github.com/42ch-dev/mindcore/blob/main/docs/concepts.md)
- [SemVer and compatibility policy](https://github.com/42ch-dev/mindcore/blob/main/docs/semver.md)
- [Apache-2.0 license](https://github.com/42ch-dev/mindcore/blob/main/LICENSE)
