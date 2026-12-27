# Specs

Current-state specifications of the Mindcore repository. Each page describes the state that is true now; history lives in Git and in the ADR tree.

| Spec | Covers |
| --- | --- |
| [`architecture/mind-model.md`](architecture/mind-model.md) | The Mind model, record transitions, and the embedded SQLite persistence contract |
| [`architecture/storage-ir-boundary.md`](architecture/storage-ir-boundary.md) | The storage-independent IR, its wire codec fidelity rule, and the repository transaction boundary |
| [`architecture/facade.md`](architecture/facade.md) | The in-process facade over a Mind: operations, transactions, and the review fold |
| [`architecture/serving-principal-routing.md`](architecture/serving-principal-routing.md) | Persisted Mind-registry routing, fail-closed create admission and the recall knowledge slot |
| [`architecture/daemon-kernel.md`](architecture/daemon-kernel.md) | The sidecar daemon: config, the store lock, framing, lifecycle, composition and shutdown |
| [`architecture/native-shell-module.md`](architecture/native-shell-module.md) | The typed `"mindcore"` Native Shell module: client and handle lifecycles, refusals, paged reads, keyed writes and the headless consumer fixture |
| [`architecture/viewer-production-integration.md`](architecture/viewer-production-integration.md) | The production profile, source metadata, step/answer continuation, evidence reference sets and settlement contract exercised by Mind Viewer |
| [`applications/mind-viewer.md`](applications/mind-viewer.md) | The Native Shell Viewer: definition, intake, consent, reasoning, reading, recovery and responsive keyboard behavior |
| [`applications/mindcore-cli.md`](applications/mindcore-cli.md) | The single-binary Mindcore CLI, stdio MCP server, and embedded `--skill` contract |
| [`architecture/spoke-standardisation-cohort.md`](architecture/spoke-standardisation-cohort.md) | SPOKE view/hydration, v1 identity, compact issuance, retained extensions and old-client conformance |
| [`architecture/scoped-knowledge-parity.md`](architecture/scoped-knowledge-parity.md) | Shared scoped Knowledge facade, SPOKE and Native Shell surfaces, and their parity coverage |
| [`architecture/serving-seam.md`](architecture/serving-seam.md) | Signed Connect serving: Knowledge face, workflow tools, and the store shape they require |
| [`architecture/knowledge-write-entry.md`](architecture/knowledge-write-entry.md) | The write entry's orchestration: intent lifecycle, publication witness, receipt decider, attribution trailers, dependency findings, sweeper, startup activation |
| [`architecture/knowledge-tenant-authority.md`](architecture/knowledge-tenant-authority.md) | The write entry's admission half: tenant selection, the gate, the wire split, claim-routed reads, export, and the startup phase |
| [`architecture/knowledge-layered-read-contract.md`](architecture/knowledge-layered-read-contract.md) | The SPI layered-read admission contract: candidate set, LKR handle, shared-container authority, refusal and change obligations |
| [`architecture/knowledge-projection-engine.md`](architecture/knowledge-projection-engine.md) | The derived projection set, per-document cursor, idempotent apply, catch-up, compiler stamp, head-inventory adoption, read discipline and rebuild path |
| [`architecture/knowledge-derived-views.md`](architecture/knowledge-derived-views.md) | Container derivation without an independent identity, cache identity and privilege separation, evidence and review decisions, and inbound lineage index |
| [`architecture/reference-renderer-and-host-policy.md`](architecture/reference-renderer-and-host-policy.md) | The optional reference crate: rendering a frame and a routed pack into text, purity boundary, declared probe inputs and reference read-path policy |
| [`data/cognition-record-storage.md`](data/cognition-record-storage.md) | Per-record cognition storage, the carrier head, and its CAS/projection rules |
| [`data/embedding-vector-store.md`](data/embedding-vector-store.md) | Identity-keyed record vectors, the query slot, and the exact-scoring read/fill order |
| [`data/store-schema.md`](data/store-schema.md) | The appended migrations `MindStore::open` applies, the tables they create, and the append-only policy for changing them |
| [`data/knowledge-lifecycle.md`](data/knowledge-lifecycle.md) | Revision history, replay by nearest checkpoint, adoption over two ports, and retirement by marker |
| [`data/transfer-bundle-chunking.md`](data/transfer-bundle-chunking.md) | What an export bundle carries, how it is chunked and reassembled, and what import staging and activation accept |
| [`testing/test-invariants.md`](testing/test-invariants.md) | Non-obvious fixture premises, observed-state discipline and timing windows the crate test suites depend on |
| [`testing/eval-contract.md`](testing/eval-contract.md) | Evaluation corpus buckets, manifest and derivation rules, question schema, validator, metric formulas and the status-quo baseline |
| [`testing/router-benchmark-pre-registration.md`](testing/router-benchmark-pre-registration.md) | Router benchmark pre-registration: arms, probe source and licence, pinned models, budgets, tokeniser, thresholds, hardware class, abstention set, row definitions, the frozen routing contract artefacts and their digests |
| [`testing/soft-procedure-slot-pre-registration.md`](testing/soft-procedure-slot-pre-registration.md) | Soft-procedure slot pre-registration: the reserved `procedure` kind, `B_proc` and its tokeniser, the `M1` part order, truncation and oversized-descriptor shapes, the collision scan and the Phase 1A exclusion |
