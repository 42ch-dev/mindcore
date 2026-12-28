# mindcore-nshm

`mindcore-nshm` is an entry-point crate providing the typed Native Shell module registered under the `"mindcore"` specifier. It targets in-process Native Shell and TypeScript hosts. It calls `mindcore-runtime` in-process with no daemon, socket, or network transport. It exposes one authenticated client and its Mind handles.

## Integration

Add the module to a Native Shell host with this command:

```sh
nsh add mindcore-nshm
```

## Exported API

The module exports two classes, `MindcoreClient` and `MindHandle`.

### `MindcoreClient`

Open a client with `MindcoreClient.open(options: OpenClientOptions)`. Pass `authorityRoot`, `tenant`, and `principalId`, plus optional `journalDir`, `adoptionRoute`, and `mode`. The `mode` option uses `OpenModeKind` with values `"read_write"`, `"read_only"`, or `"auto"`.

- `accessMode()` returns `AccessModeKind` with values `"read_write"`, `"shared_sqlite"`, or `"read_only"` (gated by `writer_ready` so `"read_write"` is reported only after writer setup finishes), and `tryPromoteWriter()` attempts writer promotion in place.
- `createMind`, `listMinds`, `getMind`, and `openMind` manage Mind lifecycles, and `openMindAs(mindId, principalId)` opens a cell principal's granted handle.
- Rust hosts can call `client.set_embedder(Option<Arc<dyn Embedder>>)` (available without Cargo features, not exported to JavaScript) to install an `Embedder` for handles opened afterwards, enabling hybrid Memory ranking and vector-aware frame retrieval on those handles. Already-open handles keep the providers snapshot they were opened with, and `set_embedder(None)` clears the capability. `set_providers` installs a `Reasoner` and stays gated by the `deliberation` feature.
- `MindcoreClient.parseRefusal(error)` returns `MindcoreRefusal | null` and keeps both `code` and `details`.

### `MindHandle`

A `MindHandle` provides these operations:

- Typed reads cover single and paged Knowledge, `listRetiredKnowledge(limit, cursor)` (kernel `knowledge_list_retired` pages of superseded/revoked entries with retirement metadata), `knowledgeHistory(entryId)` (kernel `knowledge_history_chain` bounded lineage and revision checkpoints with `cycle`/`truncated` flags), `cognitionRead`, `recall`, `recordsList`, `listCandidates`, `assembleMindFrame`, and `recallContext` with optional `knowledgeReserve`. Both retired/history reads run under live `knowledge_read` in every access mode, including `"read_only"` and `"shared_sqlite"`.
- `assembleMindFrame` returns `MindFrameView` with `cognition` (`null` when omitted), `facts` (`fact_knowledge` items, `[]` when absent), and `completenessFlags.retrievalReadiness` (`{ lexical, vector, truncated }` or `null`, with `lexical`/`vector` `"served"` or `"unavailable"`). `recallContext` excludes the cognition carrier from Knowledge packing and `tokens_used` while keeping snapshot digests unchanged.
- Keyed writes return provenance-backed receipts, including `supersedeKnowledge`, `revokeKnowledge`, `review`, `updateRecord` (`{ idempotencyKey, recordId, expectedRevision, content }`), and `deleteRecord` (`{ idempotencyKey, recordId, expectedRevision, reason? }`). When `journalDir` is omitted, `review`, `updateRecord`, and `deleteRecord` run pure-SQLite settlement in one transaction in both `"read_write"` and `"shared_sqlite"` modes (gated by live `review` / `records_write` grants and `expectedRevision`); configuring `journalDir` keeps two-phase projection `"read_write"`-only. Capture supports typed provenance via `extensions.mindcore.provenance_kind` (`document_span`, `conversation_ref`, `manual_note`) without fabricated byte spans for non-document anchors.
- Grant helpers manage access grants.
- `deliberate` is available when you enable the `deliberation` feature.

The crate bundles its checked API compatibility manifest under `nsh-api/` (maintained with `nsh compat record` and verified by `nsh compat check`).

## Cargo features

The crate defines these Cargo features:

- `default = []` produces a persistence-only build. It depends on `mindcore-runtime` with `default-features = false` and `features = ["spoke"]`, so it omits `deliberation` and serving transport.
- `deliberation` forwards `mindcore-runtime/deliberation`, exports `handle.deliberate` and its data transfer objects, and enables the Rust-only `MindcoreClient::set_providers` function.

## Documentation

- [The Native Shell form](https://github.com/42ch-dev/mindcore/blob/main/docs/quickstart.md#the-native-shell-form)
- [Native Shell module specification](https://github.com/42ch-dev/mindcore/blob/main/.agents/specs/architecture/native-shell-module.md)
- [SemVer and compatibility policy](https://github.com/42ch-dev/mindcore/blob/main/docs/semver.md)
- [Apache-2.0 license](https://github.com/42ch-dev/mindcore/blob/main/LICENSE)
