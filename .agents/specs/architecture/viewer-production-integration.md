# Architecture: Viewer production integration

## Scope

This page describes the production extension exercised by Mind Viewer: the public Native Shell operations, persisted profile and source metadata, step/answer continuation, evidence reference sets and settlement rules. The v1 import, constructor and driver behavior remains compatible. Host-specific framing and destination rules are application duties described by the Viewer application spec.

## Current state

### Public Native Shell surface

`MindHandle` exposes `importDocuments`, `sourceIdentities`, `startIngest`, `ingestStep`, `ingestAnswer`, `ingestStatus`, `listIngestRuns`, `runContributions`, `readSource`, `sourcePassage` and `profile`. `MindcoreClient.saveProfile` writes the definition. Types and declarations are generated from Rust in `crates/mindcore-nshm`; no hand-written parallel declaration or generic request envelope exists.

`ProfileInput` has `name`, `tags`, `description` and `aliases`. A profile includes a digest and saved timestamp. `MindInfo` includes a production state of `unfinished_setup`, `blank`, `readable`, `interrupted` or `unavailable`. A cell principal without supplemental read access sees `unavailable` without counts or run data.

`StartIngestRequest` takes either a fresh import result or ordered `SourcePin`s for mixed/already-present material. `RoleRequest` contains `callId`, optional `documentId`, role, system prompt, output schema and JSON payload. `IngestStep` is either a role request or a finished status. `IngestAnswerInput` pairs the run and call identity with an output or failure reply.

`RunContributions` returns memory ids, knowledge ids, cognition append sequences and revised cognition sequences. `EvidenceRef` identifies a document version, byte span and digest. Records settled before the evidence contract return `null` evidence.

The module enforces input bounds before storage: at most 2,000 documents per query/import; relative control-free paths without `..`; bounded source notes, tags, aliases and descriptions. The profile is written once under live space-wide `admin`; conflicting content returns `IDEMPOTENCY_CONFLICT`, while identical content replays. The library derives one primary subject from the Mind id and refuses an occupied key rather than adopting it.

### Persistence and recovery

| Fact | Durable location | Recovery rule |
|---|---|---|
| Profile | `mind_profiles` | One immutable profile per space; missing profile is `unfinished_setup` and refuses new-contract production with `PROFILE_ABSENT` |
| Source bytes | Existing document gate | Create-only; full digest determines identity and duplicate admission |
| Display path | Source anchor extension | First admitted relative path survives reopen and does not affect canonical bytes |
| Run | `ingest_runs` | Initiating caller lists and continues the same run |
| Receipt and date anchors | First chunk's access metadata | Settled documents are not asked again |
| Role checkpoints | `ingest_chunks` | Inputs and replies are revalidated on resume |
| Proposal outcomes | `ingest_proposals` | Uncertain settlement retries under the same identity |
| Judgment batches | `ingest_batches` | Checkpointed output is revalidated, not regenerated |

One unfinished perspective run per Mind is allowed for every requester. Another caller cannot take over or inspect it. An offline owner may explicitly abandon an exact unfinished run after all workers stop; the run becomes terminal `failed` with `abandoned: true` and its evidence remains.

Changed bytes create a new version. Same-content aliases deduplicate by full digest in stable order. An import receipt covers its batch only; mixed or already-present selections use ordered pins resolved against the same Mind's visible committed bytes. A present but unfinished document remains eligible for analysis.

### Methodology and evidence

The methodology identifier is `mindcore-perspective-v2`. A document receives an access decision (`experienced`, `learned`, `receipt`, `own_record` or `none`) with unique receipt and date quotes. Documents are processed in ordinal order through access, extraction, review and settlement; judgments follow once document role work is complete. One role call runs at a time.

Every evidence anchor references one pinned document version of the same Mind. Fact spans support item sentences, receipt spans grant document access and date spans bound `as_of`. Admitted citations refer only to settled items of that Mind and resolve to the same pinned bytes.

The library validates receipt quotes, fact locations, date locations, admitted citations, judgment supersession and closed schemas before a proposal exists. A `prior` or judgment evidence id must be visible and settled. A judgment citing only earlier visible evidence and repeating the current statement appends nothing. A changed statement appends cognition and retains the earlier record byte for byte.

The reviewer decision schema declares one closed object per decision instead of action-specific alternatives: `index`, `action` (`accept`, `reject` or `revise`), `reason`, nullable `content`, and nullable `kind` for the claim-review role (the judgment reviewer declares no `kind`). Every declared property is required and an absent replacement is explicit `null`, so strict structured-output providers accept the schema; no anchor, evidence or other source member is declared anywhere. The library decoder enforces the per-action rules: `accept` and `reject` refuse a non-null `kind` or `content`, `revise` requires a non-null `content` with non-empty `text`, and unknown members are refused.

Access input is bounded to a whole small document or bounded head and tail windows. Extraction uses bounded UTF-8 chunks. The module bounds facts, citations, claims, judgment batch input and outputs as declared by the generated contract and runtime validation. Date quotes are refused rather than truncated.

### Settlement and compatibility

A document is `settled` only when every chunk is committed or rejected and no proposal is retryable. `nothing_to_infer` is a valid receipt/settlement outcome. `uncertain` covers a failed role without checkpoint or uncertain settlement; `failed` covers other terminal failures. Only a settled document contributes to counts.

`ingestStep` returns the next role request or finishes settlement. `ingestAnswer` validates and checkpoints a reply. Repeating a call id with the same reply replays; another reply returns `IDEMPOTENCY_CONFLICT`. A failed reply creates no checkpoint. Revision conflicts re-read the carrier and retry under the same key. Omitted replacement members and explicit `null` both decode as absent, so replies checkpointed by earlier runs replay unchanged while unknown members and invalid types remain refused.

The v1 methodology, imports without a profile, Rust constructors, multi-subject Minds and v1 driver order keep their behavior. `PROFILE_ABSENT` and `RUN_IN_PROGRESS` apply only to the new entry points. Migrations are additive. Deliberation remains disabled; production does not call `Mind::deliberate` or inject a provider into the module.

## Invariants

- Generated declarations, runtime operations and independent consumer expectations remain one contract.
- Caller-supplied digests, paths, receipts or evidence ids never replace live authority and pinned source resolution.
- Settlement writes use existing keyed writes and idempotent replay; evidence and history are never deleted to complete a run.
- Cross-Mind, cross-principal and cross-version evidence is refused.
- Structural validity is not semantic model quality; the hand-annotated baseline is the oracle for the latter.
- Host-specific transport rules do not enter the library API.

## Where it lives

- Native Shell surface: `crates/mindcore-nshm/`
- Runtime methodology and journal: `crates/mindcore-runtime/src/ingest/` and related production modules
- Persistence and migrations: `crates/mindcore-sqlite/`, `crates/mindcore-runtime/src/spoke/`
- Consumer oracle: `fixtures/native-shell-consumer/`
- Annotated fixture: `fixtures/viewer-baseline/`, `fixtures/viewer-intake/`
- Application integration: `apps/mind-viewer/`

## Change obligations

Update this page with any exported operation, DTO, refusal, persisted row, checkpoint rule, evidence bound or compatibility change. Update generated declarations and the independent consumer in the same change. Host framing and user-visible behavior belong to the application spec, not this page.
