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

Open a client with `MindcoreClient.open(options: OpenClientOptions)`. Pass `authorityRoot`, `tenant`, and `principalId`, plus optional `journalDir`, `adoptionRoute`, `mode`, `settlementPolicy`, and `promptExtensions`. The `mode` option uses `OpenModeKind` with values `"read_write"`, `"read_only"`, or `"auto"`. `settlementPolicy` uses `SettlementPolicyKind` with values `"bounded_auto"` (the default when omitted) or `"human_review"` and selects how validated memory candidates settle. `promptExtensions` accepts `PromptExtensionInput` items, each with `id`, `title`, `content`, and an optional `taskKinds` filter; the authority validates them and appends them after built-in methodology modules.

- `accessMode()` returns `AccessModeKind` with values `"read_write"`, `"shared_sqlite"`, or `"read_only"` (gated by `writer_ready` so `"read_write"` is reported only after writer setup finishes), and `tryPromoteWriter()` attempts writer promotion in place.
- `createMind`, `listMinds`, `getMind`, and `openMind` manage Mind lifecycles, and `openMindAs(mindId, principalId)` opens a cell principal's granted handle.
- Rust hosts can call `client.set_embedder(Option<Arc<dyn Embedder>>)` (available without Cargo features, not exported to JavaScript) to install an `Embedder` for handles opened afterwards, enabling hybrid Memory ranking, `reindexVectors`, and vector-aware frame retrieval on those handles. Already-open handles keep the providers snapshot they were opened with, and `set_embedder(None)` clears the capability. `set_providers` installs a `Reasoner` and stays gated by the `deliberation` feature.
- TypeScript hosts can install an embedder from JavaScript with the separate [`mindcore-embed-nshm`](https://github.com/42ch-dev/mindcore/blob/main/crates/mindcore-embed-nshm/README.md) module (`"mindcore-embed"`): `attach(client, config)` sets the client embedder for handles opened afterwards, and `embed(config, text)` returns a query vector view you can pass to `handle.search`. `MindcoreClient` itself exports no additional JavaScript methods for vector reindexing, linting, or cognition append; those all live on `MindHandle`.
- `MindcoreClient.parseRefusal(error)` returns `MindcoreRefusal | null` and keeps both `code` and `details`.

### `MindHandle`

A `MindHandle` provides these operations:

- Typed reads cover single and paged Knowledge, `listRetiredKnowledge(limit, cursor)` (kernel `knowledge_list_retired` pages of superseded/revoked entries with retirement metadata), `knowledgeHistory(entryId)` (kernel `knowledge_history_chain` bounded lineage and revision checkpoints with `cycle`/`truncated` flags), `cognitionRead`, `recall`, `recordsList`, `listCandidates`, `assembleMindFrame`, and `recallContext` with optional `knowledgeReserve`. Both retired/history reads run under live `knowledge_read` in every access mode, including `"read_only"` and `"shared_sqlite"`.
- `assembleMindFrame` returns `MindFrameView` with `cognition` (`null` when omitted), `facts` (`fact_knowledge` items, `[]` when absent), and `completenessFlags.retrievalReadiness` (`{ lexical, vector, truncated }` or `null`, with `lexical`/`vector` `"served"` or `"unavailable"`). `recallContext` excludes the cognition carrier from Knowledge packing and `tokens_used` while keeping snapshot digests unchanged.
- Keyed writes return provenance-backed receipts, including `supersedeKnowledge`, `revokeKnowledge`, `review`, `updateRecord` (`{ idempotencyKey, recordId, expectedRevision, content }`), and `deleteRecord` (`{ idempotencyKey, recordId, expectedRevision, reason? }`). When `journalDir` is omitted, `review`, `updateRecord`, and `deleteRecord` run pure-SQLite settlement in one transaction in both `"read_write"` and `"shared_sqlite"` modes (gated by live `review` / `records_write` grants and `expectedRevision`); configuring `journalDir` keeps two-phase projection `"read_write"`-only. Capture supports typed provenance via `extensions.mindcore.provenance_kind` (`document_span`, `conversation_ref`, `manual_note`) without fabricated byte spans for non-document anchors.
- Grant helpers manage access grants.
- `search(query: string, limit: number, vector?: FrameVectorQuery | null): Promise<SearchHitView[]>` ranks admitted document sections and runs live in every access mode, including `"read_only"`. `limit` must be at least `1`, otherwise it refuses `INVALID_INPUT` with `details.reason = "SEARCH_LIMIT_INVALID"`. When you pass `vector`, it must contain finite numbers and an `identity` with non-empty `providerId`, `modelId`, and `modelVersion` or it refuses `INVALID_INPUT` with `details.reason = "VECTOR_QUERY_INVALID"`. An explicit `vector` calls `Mind::search_with_vector` without calling the host embedder. Omitting `vector` or passing `null` calls `Mind::search`, which uses the host embedder when installed and lexical ranking otherwise. Each `SearchHitView` carries `collection`, `entryId`, `version`, `sectionId`, `spanStart`, `spanEnd`, `spanDigest`, and `score`. A `FrameVectorQueryView` returned by `embed()` from `"mindcore-embed"` matches `FrameVectorQuery` structurally and can be passed as the third argument directly.
- `lintWrite(input: WriteLintInput): Promise<WriteLintReportView>` runs the read-only Write Lint precheck in every access mode and writes nothing. `kind` is `"memory"`, `"knowledge"`, `"cognition"`, or `"document"`. Knowledge requires `entry`, cognition requires `record`, and document requires `text`, otherwise it refuses `INVALID_INPUT` with `details.reason = "WRITE_LINT_INPUT_INVALID"`. Memory defaults `subject` to `""` and `content` to `null`. The result is `{ ok, violations }`: content rule failures resolve with `ok: false` and the violation items. Authority shape refusals, such as a cognition record that passes pure lint but fails record validation, reject the Promise with the structured refusal instead of resolving `ok: false`.
- `cognitionAppend(input: CognitionAppendInput): Promise<CognitionAppendResultView>` takes `{ record, expectedCarrierRevision, idempotencyKey }` and returns `{ recordId, carrierRevision, appendSeq, receipt, replayed }`. It runs in `"read_write"` and `"shared_sqlite"` modes and refuses `"read_only"` with code `INTERNAL_ERROR` and `details.reason = "READ_ONLY_SECONDARY"` (`details.retry_class = "retryable"`). It appends under operation `"cognition.append"` with live `knowledge_write` admission, Write Lint, cited-evidence existence and live readability, and the carrier revision fence. The same key with the same request replays with `replayed: true`; the same key with a different request refuses `IDEMPOTENCY_CONFLICT`. A Write Lint failure refuses `INVALID_INPUT` with `details.code = "WRITE_LINT_FAILED"`, and secret values are never echoed.
- `reindexVectors(): Promise<ReindexVectorsReportView>` returns `{ documentSections, knowledgeEntries, memoryRecords, batches }`. It requires writable SQLite (`"read_write"` or `"shared_sqlite"`) and refuses `"read_only"` with code `INTERNAL_ERROR` and `details.reason = "READ_ONLY_SECONDARY"`. Without a serving embedder identity installed on the handle it resolves with an all-zero report and performs no SQL or provider work.

### Pull-based Reasoner bridge

`MindHandle` exposes a pull-based reasoner bridge that lets a JavaScript host supply the model while Rust owns the workflow. Default builds include the absorb and pending-sweep bridges without any Cargo feature:

- Without features: `absorb`, `absorbStep(input: AbsorbWriteRequest): Promise<AbsorbStep>` and `absorbAnswer(input: AbsorbAnswerInput): Promise<AbsorbStep>`, plus `absorbPending(input: AbsorbPendingInput)`, `absorbPendingStep(input: AbsorbPendingInput): Promise<AbsorbPendingStep>`, and `absorbPendingAnswer(input: AbsorbAnswerInput): Promise<AbsorbPendingStep>`.
- With the `deliberation` feature: `deliberate`, `deliberateStep(input: DeliberateInput): Promise<DeliberateStep>`, and `deliberateAnswer(input: DeliberateAnswerInput): Promise<DeliberateStep>`.

Each bridge step has `kind` of type `ReasonerStepKind` (`"needs"` or `"finished"`) and optional `request`, `result`, and `error` fields:

1. Start a run with `absorbStep`, `absorbPendingStep`, or `deliberateStep`, which requires exclusive `"read_write"` writer mode. The handle runs the workflow on a background task with a pull-based reasoner and returns the first step. The `*Answer` calls continue the active run.
2. On `kind: "needs"`, `request` is a `ReasonerStepRequest` with `callId`, `taskKind`, `systemPrompt`, `userPayload`, and `outputSchema`. Compute the model reply and call `absorbAnswer({ callId, verdict })`, `absorbPendingAnswer({ callId, verdict })`, or `deliberateAnswer({ callId, verdict })` to advance to the next step of the matching workflow.
3. On `kind: "finished"`, `result` holds the workflow outcome when it succeeded, or `error` holds a `MindcoreRefusal` when the workflow failed, hit an authority refusal, or was cancelled. Workflow failures, authority refusals, and cancellation during the run resolve as a `"finished"` step with `error` rather than rejecting the Promise.

Bridge lifetime and concurrency rules:

- One bridged run can be active per handle. Starting another while one is unfinished refuses `INVALID_INPUT` with `details.reason = "REASONER_RUN_IN_PROGRESS"`.
- Each reasoner call uses a fresh `callId`. Answering with a mismatched `callId` refuses `INVALID_INPUT` with `details.reason` of `"NO_PENDING_REASONER_CALL"` or `"REASONER_CALL_MISMATCH"` without disturbing the active run. Answering with no active pending call refuses `INVALID_INPUT` with `"NO_PENDING_REASONER_CALL"`.
- Each `*Answer` call verifies the active run's workflow kind before consuming its pending call. An `*Answer` call whose active run has another `RunKind` refuses `INVALID_INPUT` with `details.reason = "REASONER_RUN_MISMATCH"` and `details.retry_class = "terminal"` without disturbing the active run, whose pending call stays answerable by its matching method.
- Closing or disposing the handle, closing the client, or dropping the host's pending Promise cancels the run and wakes waiters. The cancelled run finishes with an `error` whose `code` is `INTERNAL_ERROR`, `details.reason` is `"REASONER_CANCELLED"`, and `details.retry_class` is `"terminal"`. For a `deliberateStep` run, reaching the deadline from its `timeoutMs` budget finishes the run with `INTERNAL_ERROR`, `details.kind: "deadline_exceeded"`, and `details.retry_class: "retryable"`.
- Calls after close refuse `INVALID_INPUT` with `details.reason = "HANDLE_CLOSED"` (`details.retry_class = "terminal"`).

The crate bundles its checked API compatibility manifest under `nsh-api/` (maintained with `nsh compat record` and verified by `nsh compat check`).

## Cargo features

The crate defines these Cargo features:

- `default = []` builds without `deliberation` and serving transport, but it is not persistence-only: it still exports search, `lintWrite`, `cognitionAppend`, `reindexVectors`, and the `absorbStep`/`absorbAnswer` and `absorbPendingStep`/`absorbPendingAnswer` pull-based bridges. It depends on `mindcore-runtime` with `default-features = false` and `features = ["spoke"]`.
- `deliberation` forwards `mindcore-runtime/deliberation`, adds `handle.deliberate`, `handle.deliberateStep`, and `handle.deliberateAnswer` plus their data transfer objects, and enables the Rust-only `MindcoreClient::set_providers` function.

## Documentation

- [The Native Shell form](https://github.com/42ch-dev/mindcore/blob/main/docs/quickstart.md#the-native-shell-form)
- [Native Shell module specification](https://github.com/42ch-dev/mindcore/blob/main/.agents/specs/architecture/native-shell-module.md)
- [SemVer and compatibility policy](https://github.com/42ch-dev/mindcore/blob/main/docs/semver.md)
- [Apache-2.0 license](https://github.com/42ch-dev/mindcore/blob/main/LICENSE)
