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
- `frame` defines `MindFrame` (with optional `cognition` and `fact_knowledge` layers beside `m1`/`m1_proc` and `m2`), `FrameSession`, `CompletenessFlags` (carrying optional `retrieval_readiness`), and typed `SuppressionReason`.
- `frame` also defines `FactKnowledgeCandidate { item, text, vector: Option<Vec<f32>> }` and `FrameSnapshot::fact_knowledge_candidates(&RetrievalInput)`. The default returns an empty vector so an implementation that overrides only `fact_knowledge()` keeps deterministic `entry_id` order. `vector` is populated only when a stored Knowledge vector matches the query's exact serving identity.
- Frame assembly query-ranks `fact_knowledge` candidates with BM25 (`k1 = 1.2`, `b = 0.75`) over the shared CJK and ASCII tokenizer, fused by reciprocal rank (`k = 60`) with vector ranks when a query vector and matching candidate vectors exist. An empty query keeps deterministic `entry_id` order. Candidates pack after `m2` and `cognition` from the remaining budget, over-budget items are named in `completeness_flags.truncated`, and `retrieval_readiness.vector` becomes `ChannelReadiness::Served` when fact candidates rank by vector or the section channel ranked a matching vector.
- `retrieval` defines `RetrievalReadiness` (`lexical`, `vector`, and `truncated`), `VectorQuery`, and `ChannelReadiness` (`served` vs `unavailable`) so frames and retrieval calls report lexical-only versus hybrid ranking explicitly.
- Typed provenance helpers (`memory_provenance_kind` / `memory_anchor_provenance_kind`) classify `document_span`, `conversation_ref`, and `manual_note` anchors. `document_span` requires a valid `quote_span` with `{start, end}` or `{byte_start, byte_end}` unsigned coordinates and `start <= end`. `conversation_ref` and `manual_note` require non-empty anchor fields and refuse `source_id`, `quote_span`, byte offset fields, and a wire `span`. Only `document_span` proofs require source-document byte-span re-verification at release.
- `KnowledgeReadPlan` configures bounded Knowledge page reads and optional `knowledge_reserve` byte budgeting for `recall_context`, which excludes the registered cognition carrier from Knowledge packing and budget while retaining it in the snapshot pin digest.

## Cargo features

`default = ["deliberation"]` includes `SpiMindWorkflows::deliberate`, its prompt schema, and the `deliberate_snapshot` and `commit_cognition` ports on `WorkflowBinding`. Set `default-features = false` to disable `deliberation` for hosts that do not run reasoner-driven deliberation.

## Documentation

- [Concepts and record model](https://github.com/42ch-dev/mindcore/blob/main/docs/concepts.md)
- [SemVer and compatibility policy](https://github.com/42ch-dev/mindcore/blob/main/docs/semver.md)
- [Apache-2.0 license](https://github.com/42ch-dev/mindcore/blob/main/LICENSE)
