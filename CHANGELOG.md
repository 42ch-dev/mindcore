# Changelog

## [0.7.1] - 2027-01-02

_No user-visible changes._

## [0.7.0] - 2027-01-02

### Added

- **spi:** Add modular absorb prompts, BoundedAutoPolicy, hybrid hooks, and absorb_pending

- **runtime:** Hybrid vector absorb, pure-SQLite settlement, and absorb_pending

- **cli:** Expose autonomous memory promotion surfaces

- **nshm:** Expose autonomous memory promotion surfaces

- **spi:** Add cross-layer consolidation contract and composed prompt

- **spi:** Implement consolidation workflow and SPI tests

- **runtime:** Implement Mind::consolidate and consolidation binding

- **cli:** Add capability-gated consolidate CLI and mind_consolidate MCP tool

- **mind-viewer:** Upgrade agents-hub to 0.7.0 and expose static brand API

- **mind-viewer:** Add harness brand icon and unavailable hints

- **sqlite:** Add internal keyset knowledge reader and entry vector cleanup

- **sqlite:** Add retention compaction primitives and expose retention policy constants

- **runtime:** Implement v0.7.0 kernel safety and read purity (CP-1)

- **runtime:** Implement v0.7.0 convergence, escalation queue and deliberate persistence (CP-2)

- **runtime:** Make projection reads pure and catch up on publication

- **nshm:** Add consolidate parity and compatibility extensions

- **runtime:** Retention stats/compaction and Connect absorb_pending/consolidate parity

- **cli,runtime:** V0.7.0 Track 3A CLI/MCP parity, retention and serving docs

### Documentation

- **mind-viewer:** Add Tier 1 design-md enforcement keys

- **skills:** Add design-system repo skill pinned to DESIGN.md

- **adr,specs:** Codify autonomous memory promotion boundary and modular prompts

- **adr,specs:** Clarify absorb.decision vs absorb.escalation marker ownership

- Sync autonomous memory promotion surfaces

- Tighten settlement-mode and prompt-extension wording

- **consolidation:** Add Stage 2 ADR, specs, and bilingual docs

- **consolidation:** Align write boundaries, write-mode guard, and retry semantics

- **consolidation:** Fix PR #328 review doc accuracy

- **consolidation:** Document committed-leg retry guard

- **mind-viewer:** Document harness brand icon and unavailable hints

- **design-system:** Sync DESIGN.md brand icon exception

- **mind-viewer:** Add rounded.xs token for harness monogram

- **design-system:** Sync DESIGN.md rounded.xs token

- **mind-viewer:** Correct HarnessIcon fallback ink token to gray-900

- **design-system:** Sync HarnessIcon fallback ink and DESIGN.md commit

- **mindcore-nshm:** Keep absorb export listed in README

- **spec:** Document pure-read projection freshness contract

- **runtime:** Align ensure doc comment with pure-read freshness contract

- Sync v070 self-loop docs, specs, ADRs and decisions

- **nshm:** Document REASONER_RUN_MISMATCH on consolidateAnswer

- **cli:** Sync REG-010 deliberate/absorb-pending/cursor docs

- **runtime:** Correct recall_context ranking doc comment

### Fixed

- **spi,runtime:** Satisfy fmt and clippy -D warnings (memo-001)

- **spi,runtime:** Short-circuit absorb_pending escalation replay and align deliberate Layer 1 precedence

- **nshm:** Box run outcomes and refresh embed API record

- **nshm:** Validate prompt extensions at open

- **spi:** Box large consolidation payloads for clippy

- **runtime:** Enforce knowledge_write ACL before consolidate provider calls

- **runtime:** Restore public consolidate write boundaries and retry replay

- **runtime:** Replay committed consolidate supersede on same-key retry

- **runtime:** Reject dropped committed legs on consolidate retry

- **runtime:** Keep evicted committed consolidate legs in retry guard

- **mind-viewer:** Reuse design tokens for harness icon and unavailable hints

- **mindcore-nshm:** Guard bridged answer methods by run kind

- **sqlite:** Satisfy clippy explicit-auto-deref in internal knowledge pager

- **runtime:** Restore base anchor classification and context absorb coverage

- **runtime:** Close projection read purity review and CI gaps

- **runtime:** Make keyed deliberate receipt atomic and harden escalation queue

- **runtime:** Gate keyed deliberate replay and refuse lint-violating batch items

- **runtime:** Require live knowledge_read for keyed deliberate replay

- **nshm:** Clone moved values in consolidate test

- **fixture:** Keep native shell consumer on default features

- **fixture:** Restore nsh.json to default features

- **nsh-api:** Refresh mindcore-embed declarations for consolidate parity

- **cli:** Require live space-wide review/admin grant for escalation dismiss

- **cli:** Update deliberation test initializer for keyed deliberate

- **nshm:** Validate deliberate idempotency key and correct retention compaction docs

- **runtime:** Close REG-001..REG-009 regression audit findings

- **sqlite:** Treat dismissed escalations as reclaimable in retention

- **runtime,sqlite,spec:** Close R2-001..R2-004 round-2 audit findings

## [0.6.2] - 2026-12-30

_No user-visible changes._

## [0.6.1] - 2026-12-30

### Added

- **sqlite:** Add migration 0028 identity-partitioned vector store

- **runtime:** Rank frame knowledge and fill vector caches

- **runtime:** Add shared Write Lint and controlled cognition append

- **runtime:** Re-export canonical vector identity hash

- **cli:** Add write lint precheck, cognition append, and LLM-friendly MCP schemas

- **cli:** Add opt-in embed feature, embed config, reindex and mind_reindex_vectors

- **nshm:** Expose search, vector reindex, write lint and cognition append

- **nshm:** Add pull-based reasoner step/answer bridge

- **viewer:** Order preview knowledge by frame and backfill vectors

- **release:** Automate nsh-api refresh, changelog filtering, and verify DAG ([#317](https://github.com/42ch-dev/mindcore/issues/317))

### Documentation

- **readme:** Restore optional embed installs and update source alignment

- **cli:** Sync skill, spec, and docs for Living Mind surface

- **nshm,viewer:** Update tracked specs and DESIGN for additive surface, reasoner bridge and preview backfill

- **mind-viewer:** Align borrowed client access-mode description

- Align README, guides, and crate docs with current source

- Correct search_with_vector fallback wording in README

- Clarify search fallback conditions in README

### Fixed

- **debt:** Resolve T1 Rust and docs debt issues

- **spi:** Use sort_by_key for fact knowledge ordering

- **runtime:** Remove redundant closure in vector reindex

- **runtime:** Preserve zero-candidate blank memory capture path

- **write-lint:** Scan knowledge fields and align lint_write parity

- **kernel:** Address PR #311 CI, inspector and mgr verification findings

- **kernel:** Close Dual QC, inspector and mgr findings for PR #311

- **kernel:** Close auto-fill transaction leak, retire index and spec accuracy

- **cli:** Close Track 2 verifier gaps G1-G5

- **cli:** Honor knowledge shorthand content and short-circuit mcp execute

- **nshm:** Harden reasoner bridge concurrency, call ids and cancellation

- **mind-viewer:** Skip read-only vector backfill and make failure copy mode-accurate

- **nshm:** Re-check handle liveness after reserving a bridge start slot

- **mind-viewer:** Check borrowed client access mode before preview backfill

- **release:** Disable persisted checkout credentials ([#319](https://github.com/42ch-dev/mindcore/issues/319))

## [0.6.0] - 2026-12-30

### Highlights since `v0.5.0`

- **Quickstart optional embed installs and embed README source alignment ([#303](https://github.com/42ch-dev/mindcore/pull/303)):**
  - Added the optional `cargo add mindcore-embed` / `nsh add mindcore-embed-nshm` installs to the bilingual Quickstart (`README.md`, `README.zh-CN.md`) and updated both embed crate READMEs to present-tense source alignment.

- **Track 4 debt and flake cleanup ([#304](https://github.com/42ch-dev/mindcore/pull/304)):**
  - Stabilized `apps/mind-viewer` `nsh test` writer ownership and mount waits, and aligned CLI/SPI/reference/sqlite/runtime contracts across 13 debt and flake issues (including MCP custom tool-name collisions, provenance validation, pin/cursor parity, and Windows lock identity).

- **Track 1 kernel vector indexing, ranked `MindFrame` knowledge and shared Write Lint ([#311](https://github.com/42ch-dev/mindcore/pull/311)):**
  - Added identity-partitioned document/memory/knowledge vector indexing through `Mind::reindex_vectors()` and post-write auto-fill, and ranked `MindFrame.fact_knowledge` with matching `VectorQuery` identity and honest `retrieval_readiness`.
  - Added the shared zero-LLM Write Lint engine with structured `WRITE_LINT_FAILED` violations (`rule`/`field`/`message`/`hint`) and read-only `Mind::lint_write`, plus idempotent `Mind::cognition_append` with mandatory provenance and evidence existence checks.
  - Added SQLite migration `0028_knowledge_vectors.sql` (identity-partitioned `vectors` and `knowledge_vectors`) and the F1 20-case bilingual retrieval test through real APIs and a loopback `HttpEmbedder`.

- **Track 3 additive Native Shell exports, Reasoner bridge and Mind Viewer preview backfill ([#312](https://github.com/42ch-dev/mindcore/pull/312)):**
  - Exported additive `search`, `reindexVectors`, `lintWrite` and `cognitionAppend` on `mindcore-nshm`, and a pull-based `Reasoner` step/answer bridge for `absorb` and `deliberate` with per-handle run ownership, unique call ids and cancellation.
  - Refreshed both `nsh-api` records, ordered Mind Viewer context-preview knowledge hits by query-ranked `frame.facts`, and added mode-accurate vector backfill before frame assembly so an enabled embedder reaches `retrievalReadiness.vector === "served"`.

- **Track 2 CLI and MCP Living Mind surface ([#313](https://github.com/42ch-dev/mindcore/pull/313)):**
  - Added admin-gated `mindcore cognition append` and `mind_cognition_append`, top-level `WRITE_LINT_FAILED` (exit 2) with read-only `lint-write`, `--dry-run` on external writes and the default `mind_lint_write` MCP tool, plus complete JSON Schemas and shorthand inputs for `mind_knowledge_put`, `mind_cognition_append` and `mind_review`.
  - Added the opt-in `embed` Cargo feature (default OFF) with non-credential `--embed-endpoint` / `--embed-model`, deferred probe, CLI `reindex` and `mind_reindex_vectors`; the default build stays network-free.

- **Documentation alignment with the v0.6 source surface ([#314](https://github.com/42ch-dev/mindcore/pull/314)):**
  - Aligned the bilingual `README.md` / `README.zh-CN.md`, English Diataxis guides (`docs/quickstart.md`, `docs/concepts.md`, `docs/cli-mcp.md`, `docs/for-agents.md`, and others), `llms.txt` and crate READMEs with semantic retrieval, Write Lint, CLI/MCP tool tiers, the opt-in embed feature and the Native Shell Reasoner bridge.

- **Mind Viewer `agents-hub-nshm` `0.6.0` ([#315](https://github.com/42ch-dev/mindcore/pull/315)):**
  - Upgraded `apps/mind-viewer` `agents-hub-nshm` to `0.6.0` and adapted the generated `usage` frame, optional `trustReason` mapping and preflight refusal table while preserving existing behavior.

### Upgrade & compatibility notes

- **New SQLite migration:** `0028_knowledge_vectors.sql` rebuilds the derived `vectors` cache with the `identity_hash` partition and adds the `knowledge_vectors` cache (`0001`-`0027` unchanged; `tooling/migrations/migrations.lock.json` updated). Existing derived rows are dropped and repopulated by `Mind::reindex_vectors()` or post-write auto-fill.
- **`mindcore-nshm` API record:** `crates/mindcore-nshm/nsh-api/since.txt` stamps the additive `0.6.0` declarations (`search`, `reindexVectors`, `lintWrite`, `cognitionAppend`, Reasoner bridge types and supporting views); all published `0.2.0` and `0.4.0-rc.1` rows are preserved verbatim.
- **`mindcore-embed-nshm` API record:** `crates/mindcore-embed-nshm/nsh-api/since.txt` stamps the additive `0.6.0` declarations; all published `0.5.0` rows are preserved verbatim.
- **`mindcore-cli` `embed` feature remains opt-in (default OFF):** the default build stays network-free; `reindex` and `mind_reindex_vectors` are advertised only when compiled with `--features embed` and configured.
- **Workspace and Native Shell pins:** workspace and internal `mindcore-*` pins align to `0.6.0`, `apps/mind-viewer` pins `agents-hub-nshm` at `0.6.0` in `nsh.{json,lock}`, and `fixtures/native-shell-consumer/nsh.{json,lock}` aligns to `0.6.0`.

## [0.5.0] - 2026-12-29

### Highlights since `v0.4.0`

- **Shared embedding adapter crates `mindcore-embed` and `mindcore-embed-nshm`, Mind Viewer migration off private `viewer-embedder`, and Layer 3 `KILL` ADR ([#299](https://github.com/42ch-dev/mindcore/pull/299)):**
  - Added `crates/mindcore-embed` with the canonical shared `EmbeddingIdentity`, a blocking OpenAI-compatible HTTP client, loopback-only `discover_local()`, and the dependency-free `local-embedded` extension seam (`LocalEmbedder`), and added `crates/mindcore-embed-nshm` exporting the shared `"mindcore-embed"` Native Shell module.
  - Migrated `apps/mind-viewer` onto `mindcore-embed-nshm` and deleted the private `viewer-embedder` crate, and wired both new crates into semver, release, CI, and docs.
  - Archived the Layer 3 local-embedded falsification ADR (`.agents/adr/implemented/architecture/2026-12-29-local-embedded-falsification.md`) with a `KILL` conclusion: the default workspace build stays free of ML runtimes, model weights, and native inference binaries, and the six core crates remain network-free.

- **Public documentation polish for the new embed crates ([#300](https://github.com/42ch-dev/mindcore/pull/300)):**
  - Aligned the bilingual `README.md` / `README.zh-CN.md`, completed both new crate READMEs (`crates/mindcore-embed/README.md`, `crates/mindcore-embed-nshm/README.md`) with source-verified Rust/TSX examples, and polished `docs/` (`cli-mcp.md`, `for-agents.md`, `quickstart.md`, `releasing.md`, `semver.md`) and `llms.txt`.

- **`gate.rs` test-race fix and `agents-hub-nshm` `0.5.4` ([#301](https://github.com/42ch-dev/mindcore/pull/301)):**
  - Fixed the `crates/mindcore-runtime/src/spoke/entry/gate.rs` ready-but-unpolled test race (`a_ready_but_unpolled_mint_result_revokes_on_drop`); production code unchanged.
  - Upgraded `agents-hub-nshm` to `0.5.4` in `apps/mind-viewer/nsh.{json,lock}` (fixes the `omp-structured-shot` cancel close hang; zero `nsh-api` changes) and kept the published `mindcore-nshm` `v0.4.0` API record intact.

### Upgrade & compatibility notes

- **No new SQLite migrations:** Schema migrations are unchanged since `v0.4.0` (`tooling/migrations/migrations.lock.json` unchanged).
- **`mindcore-nshm` API record:** `crates/mindcore-nshm/nsh-api/` is unchanged since `v0.4.0` (`since.txt` and `types/mindcore.d.ts` untouched); `0.5.0` stays additive-only and passes the default `nsh compat check` against published `v0.4.0`.
- **`mindcore-embed-nshm` first crates.io release:** `0.5.0` is the first crates.io release of `mindcore-embed-nshm`; its `nsh-api/since.txt` stamps all declarations as `0.5.0`.
- **Native Shell and workspace pins:** `apps/mind-viewer/nsh.{json,lock}` pins `agents-hub-nshm` at `0.5.4`, the workspace pins `nsh-core` at `0.11.1`, and all internal `mindcore-*` / `mind-viewer-folder-source` pins align to `0.5.0` (`^0.5.0`); the new public crates `mindcore-embed` and `mindcore-embed-nshm` join the 8-crate release surface.

## [0.4.0] - 2026-12-28

_No user-visible changes._

## [0.4.0-rc.1] - 2026-12-28

> **Prerelease (`0.4.0-rc.1`):** Git-only tag and GitHub Pre-release. No crates.io upload runs for a SemVer prerelease; the stable `v0.4.0` release remains Owner-manual via `.github/workflows/new-release.yml`.

### Highlights since `v0.3.0`

- **Core L1 carrier-free recall packing, unified 3-layer `MindFrame`, and bug fixes ([#288](https://github.com/42ch-dev/mindcore/pull/288)):**
  - Excluded the registered cognition carrier from `recall_context` knowledge packing while preserving pin-release digest parity and page cursors (`knowledge_release_excludes_registered_carrier_under_a_tight_budget`), and synced the serving parity fixture and `mindcore-nshm` expectations.
  - Unified `MindFrame` to surface hard rules, cognition, admitted fact knowledge, and retrieval readiness (`CompletenessFlags.retrieval_readiness`), aligned write gates, recall budget, and deliberation tool advertisement, and fixed `I-000174`, `I-000488`, and `I-000490`.

- **Core L2 retired/history reads, typed provenance, Option 2a record mutation, and embedder-aware search ([#289](https://github.com/42ch-dev/mindcore/pull/289)):**
  - Added kernel-native `knowledge_list_retired` and `knowledge_history_chain` reads (`AC-1.4`), typed provenance kinds on capture, and Option 2a pure-SQLite `update_record` / `delete_record` settlement without a publisher (`AC-1.5`; journal-less `SharedSqlite` succeeds, `ReadOnly` + publisher refuses `READ_ONLY_SECONDARY`).
  - Added the embedder-aware hybrid `Mind::search` seam and explicit `search_with_vector` (`AC-1.7`) with no-embedder lexical fallback, identity/dimension checks, and grant-revocation refusal, plus `spoke` re-exports of L1/L2 frame and retrieval types.

- **Deterministic 30-case empirical truth probe ([#290](https://github.com/42ch-dev/mindcore/pull/290)):**
  - Added `crates/mindcore-consumer-tests/tests/empirical_truth_probe.rs` (`AC-1.6`): `Mind::search` lexical `13/20` vs injected-`Embedder` hybrid `20/20`, unified assembly `5/5`, and zero recurrence after supersede/revoke/tombstone delete `5/5`, using an isolated `TempDir` per case and the `sqlite3` CLI.

- **Library-first `mindcore-cli` and `mindcore-nshm` embedder/read/write surfaces ([#291](https://github.com/42ch-dev/mindcore/pull/291)):**
  - Turned `mindcore-cli` into a composable library-first CLI/MCP binary with `init`, source writes, provider composition, MCP parity, truthful capability advertisement, and Track 1 L2 admin ops, typed provenance, and embedder-aware search; packaged `examples/custom_provider_cli.rs`.
  - Added `mindcore-nshm` `set_embedder` and exposed retired reads (`listRetiredKnowledge`, `knowledgeHistory`), record mutations (`updateRecord`, `deleteRecord`), and frame completeness (`retrievalReadiness`, `cognition`, `facts`); `nsh-api` changes are additive-only (`143` added, `0` removed in `types/mindcore.d.ts`).

- **`Mind Viewer` v0.4 living workbench, private `viewer-embedder`, and `agents-hub-nshm` `0.5.1` ([#292](https://github.com/42ch-dev/mindcore/pull/292)):**
  - Upgraded `agents-hub-nshm` to `0.5.1` in `apps/mind-viewer/nsh.{json,lock}` with exact capabilities `{ "picker": true, "clipboard": true }`.
  - Added the private `viewer-embedder` module (`publish = false`) implementing `mindcore_spi::Embedder` with non-blocking `attach`, strict `http://`/`https://` scheme checks, timeouts, a 4 MiB response cap, zero ambient credentials, and fail-closed `EmbeddingsUnavailable`; all six public crates remain network-free.
  - Extended the workbench with the three-layer `模拟 Agent 上下文` preview and honest retrieval-mode rows, the shared `分析工具与模型` dialog with default-OFF `语义检索（可选）`, kernel-backed history/withdrawn views, memory edit/withdraw/manual add and knowledge add with `manual_note` provenance, and the least-privilege `连接 AI 助手` modal; closed `ModelPicker` issues `I-000470`–`I-000472` and `I-000476`.

- **Documentation, ADR, crate README, and bilingual README sync ([#293](https://github.com/42ch-dev/mindcore/pull/293), [#295](https://github.com/42ch-dev/mindcore/pull/295)):**
  - Aligned bilingual `README.md` / `README.zh-CN.md`, Diataxis `docs/`, all six crate READMEs, and the ADR corpus (promoted `CompletenessFlags.retrieval_readiness` and added the unified MindFrame record).
  - Rebuilt both READMEs with light/dark Hero SVGs and `docs/assets/mind-concept.png`, added root `llms.txt`, sank removed facts into `docs/`, retired `docs/migrating-from-tools-adopt.md`, and extended the fail-closed docs-only allowlist.

- **`nsh v0.11.1` / `nsh-core 0.11.1` dependency upgrade ([#294](https://github.com/42ch-dev/mindcore/pull/294)):**
  - Updated `.github/workflows/ci.yml` `NSH_VERSION` to `v0.11.1`, bumped workspace `nsh-core` to `0.11.1` across `mindcore-nshm`, `mind-viewer-folder-source`, and `mind-viewer-embedder`, and kept `agents-hub-nshm` at `0.5.1` with unchanged capabilities.

- **`main` CI shard-1 stability fix ([#296](https://github.com/42ch-dev/mindcore/pull/296)):**
  - Closed SQLite fixture handles (`connection.close().await`, `authorities.close_all().await`, `reader.close().await`) before `TempDir` drops in `served_knowledge` tests, and replaced the pre-loop wall-clock `release_deadline` in `Sweeper::pass_tenant` with a per-scan acquisition-wait budget that deducts only `Poll::Pending` time.

### Upgrade & compatibility notes

- **No new SQLite migrations:** Schema migrations `0001`–`0027` are unchanged since `v0.2.0` (`tooling/migrations/migrations.lock.json` unchanged).
- **`mindcore-nshm` API record:** `crates/mindcore-nshm/nsh-api/since.txt` stamps the 61 declarations added since `v0.3.0` as `0.4.0-rc.1` (additive-only; no removals).
- **Native Shell pins:** `apps/mind-viewer/nsh.{json,lock}` pins `agents-hub-nshm` at `0.5.1` and the workspace pins `nsh-core` at `0.11.1`, while all internal `mindcore-*` / `mind-viewer-folder-source` / `mind-viewer-embedder` pins align to `0.4.0-rc.1` (`^0.4.0-rc.1`).
- **Additive public API fields:** New optional fields on `MindFrame` / `CompletenessFlags` and knowledge recall query structs are source-breaking for out-of-tree exhaustive struct literals (`I-000507`); CLI/MCP consumers gain new commands/tools and typed provenance flags.
- **Truth probe environment:** `mindcore-consumer-tests` `empirical_truth_probe` requires the `sqlite3` CLI (present on Ubuntu CI; the Windows job does not run consumer tests).

## [0.3.0] - 2026-12-27

### Highlights since `v0.2.0`

- **Shared CJK+ASCII tokenizer, query-ranked `recall_context`, and `MindFrame` fixes ([#276](https://github.com/42ch-dev/mindcore/pull/276)):**
  - Added zero-dependency `mindcore_base::tokenize` (`is_cjk_ideograph`, `is_single_cjk_term`, `tokenize`, `query_terms`, `MAX_QUERY_TERMS = 128`), wired across `mindcore-runtime` (`spoke/policy.rs`, `spoke/entry/catchup.rs`, `spoke/served_knowledge.rs`), `mindcore-sqlite` (`retrieval.rs`), and `mindcore-spi` (`workflows.rs`), and bumped projection `compiler::VERSION` to `"canonical-knowledge/3"`.
  - Passed `request.query` into `release_knowledge` / `knowledge_release` via `KnowledgeReleaseQuery.query`, ranking matching entries by `(score DESC, entry_id ASC)` while keeping strict `entry_id ASC` digest folding, `query.budget`-bounded candidate retention, and the 50/50 bidirectional water-filling budget.
  - Closed `I-000241` (included revoked-only and conflict-chain revoked Facts in `suppressed_facts` / `FrameContent.suppressed` / `CompletenessFlags.suppressed`, keeping `Vec<String>` compatibility, and added typed `SuppressionReason::{Superseded, Revoked, SupersededAndRevoked}` in additive `suppressed_reasons` / `suppressed_fact_reasons` `BTreeMap` fields omitted when empty).
  - Closed `I-000254` (serde-defaulted `source_id`, `quote_span`, and `version` provenance fields on `FrameItem::Knowledge` and `RetrievalCandidate`, with truthful `anchor_status` in `mindcore-reference`), `I-000243` (`tools.rs` `read_container_view_output()` schema descriptions and layered-read spec aligned to `node_kind` `"collection"` / `"document"`), and `I-000256` (fail-closed `FrameSnapshot::revalidate_host_selections` with strict `HostTarget::{Memory, Knowledge { collection }}` routing, live same-transaction checks, and triple `record_id` `section_id` validation).

- **Option 2a pure-SQLite review, `knowledge_supersede` / `knowledge_revoke`, and safety fixes ([#277](https://github.com/42ch-dev/mindcore/pull/277)):**
  - Added `Mind::ensure_review_writable()` and `PublishPlan::PureSqliteFresh` so fresh `review`, `review_with_receipt`, and `dismiss_candidate` run atomically under `AccessMode::SharedSqlite` when no `journal_dir` publisher is attached (strictly gated by live `review` grant; `ReadOnly` still refuses `READ_ONLY_SECONDARY`, unsettled receipts from a prior publisher-bound handle still refuse `OUTCOME_UNCERTAIN`, and attached publishers remain `ReadWrite`-only). Pending candidates remain invisible to `recall` / `recall_context` until reviewed.
  - Exposed `Mind::knowledge_supersede`, `Mind::knowledge_revoke`, and `KnowledgeRetireOutcome` (re-exported under `#[cfg(feature = "spoke")]`) backed by `mindcore_sqlite::{supersede_entry_in, revoke_entry_in}` in one `BEGIN IMMEDIATE` transaction with live `knowledge_write` grant checks, JCS SHA-256 idempotency receipts, `StoredRevisionStale` CAS guards, registered-carrier / self-supersede / reserved document-entry refusals, and hiding across all five read surfaces (`knowledge_get`, `knowledge_list`, `knowledge_list_page`, `recall_context`, `assemble_mind_frame`).
  - Closed `I-000155` (host-supplied `CreateAdmission` policy defaulting to `DenyAll` via `MemoryAdapter::with_create_admission(...)`, enforced before `self.repository.space(...)` so unauthorized peers receive identical undetailed `NOT_AUTHORIZED` for served `memory.spaces.create`), `I-000489` (`assert_wal_journal_mode` in `initialize_shared_sqlite` before `PRAGMA query_only = OFF`), and `I-000491` (`extensions_wire` and `batch_extensions_wire` reject non-object, non-null JSON values with `INVALID_INPUT`).

- **Zero-glue `mindcore-nshm` and `mindcore-cli` lifecycle closure ([#278](https://github.com/42ch-dev/mindcore/pull/278)):**
  - `mindcore-nshm`: added `listCandidates`, `assembleMindFrame`, `supersedeKnowledge`, `revokeKnowledge`, and Option 2a pure-SQLite `review` when `journalDir` is omitted; gated `MindcoreClient::access_mode()` and `try_promote_writer()` on `writer_ready` via `effective_access_mode_kind` (closes `I-000495`); recorded and packaged `nsh-api/` compatibility snapshots so downstream `nsh check` sees an API record.
  - `mindcore-cli`: added `mind create`/`list`/`get` (tenant-level `create`/`list` require no `--mind-id`), `subject ensure`, `grant issue`/`revoke`/`list`, `candidates list`, `frame` CLI subcommand and default `mind_frame` MCP tool, `knowledge supersede`/`revoke` CLI subcommands and `--allow-admin-writes`-gated `mind_knowledge_supersede` / `mind_knowledge_revoke` MCP tools, and opt-in `capture --auto-promote` / `mind_capture.auto_promote` (default `false`, pre-checks live `review` + `records_write` grants and supports Option 2a under `shared_sqlite` without `--journal-dir`).
  - Closed the MCP connection (`opened.close().await`) before sending the reply so consecutive writes release the writer lock promptly, and updated embedded `crates/mindcore-cli/SKILL.md` and `docs/cli-mcp.md`.

- **`Mind Viewer` living workbench and `agents-hub-nshm` `0.5.0` upgrade ([#279](https://github.com/42ch-dev/mindcore/pull/279), [#282](https://github.com/42ch-dev/mindcore/pull/282)):**
  - Added an EN/ZH multi-token AND search bar with cross-tab hit jumps (`SearchBar.tsx`), an in-flow `模拟 Agent 上下文` preview backed by `assembleMindFrame` and `recallContext` (`ContextPreview.tsx`), and an expandable Option 2a `待审候选` review queue (`CandidateQueue.tsx`) wired to `listCandidates` / `review` via journal-less `runCandidateReview` in `shared_sqlite` while keeping import, bare-Git, and knowledge-retire writes disabled outside `read_write`.
  - Added Knowledge `以新内容替代` and `撤回此条` actions (`Item.tsx`, `KnowledgeModals.tsx`) with `sourceAnchor` preservation, `extensions.mindcore.prior_versions` chaining, authority-and-Mind-scoped withdrawn history (`查看已撤回`), best-effort orphan rollback on failure, and calm inline conflict notices (`刷新最新内容`) that disable stale double-submit while keeping the edited draft intact.
  - Re-read live `normalizeAccessMode(client.accessMode())` inside `runWithTracking` (closes `I-000496`).
  - Upgraded `agents-hub-nshm` from `0.4.0-rc.1` through `0.4.0` to `0.5.0` in `apps/mind-viewer/nsh.{json,lock}` (`nsh-core` unchanged at `0.11.0`): defensively copied and allowlist-validated sanitized `DiscoveryView` failure reasons (`probeFailedReasons` and `untrustedReasons`) against `DiscoveryFailureReason`, added `TurnFailureCause` classification (`RATE_LIMITED`, `QUOTA_EXCEEDED`, `MODEL_NOT_FOUND`, `CONTEXT_OVERFLOW`, `PROTOCOL_ERROR`, `TIMEOUT`) with calm Chinese `RunBar` copy and honest `promptDispatched` tracking, and added regression coverage for `safeFrame`, fail-closed `permissionMode: "denyAll"`, and `UsageView` / `ReclaimProofView` compatibility.

- **Runtime readiness, documentation, ADR corpus, and specs alignment ([#275](https://github.com/42ch-dev/mindcore/pull/275), [#280](https://github.com/42ch-dev/mindcore/pull/280), [#284](https://github.com/42ch-dev/mindcore/pull/284), [#285](https://github.com/42ch-dev/mindcore/pull/285), [#286](https://github.com/42ch-dev/mindcore/pull/286)):**
  - Shared the `writer_ready` readiness predicate across `TenantRepos`, `FrameComposition`, and `DynamicDocumentStore` so half-promoted clients serve read-only without poisoning the read-only cache (closes `I-000503`), and refreshed doc-comments in `crates/mindcore-runtime/src/{serving,tools}.rs` (closes `I-000502`).
  - Aligned bilingual `README.md` / `README.zh-CN.md`, user guides (`docs/migrating-from-tools-adopt.md` closing `I-000499`, `docs/serving.md` closing `I-000313`, `docs/releasing.md`, `docs/quickstart.md`), Archify `docs/assets/architecture.svg`, and `mindcore-nshm` doc-comments with regenerated `crates/mindcore-nshm/nsh-api/types/mindcore.d.ts` (clarifying `auto` directory/authority-DB creation when uncontended vs. `read_only` zero-write containment).
  - Pruned `.agents/adr/proposed/` from 29 to 7 ADRs (`6` moved to `rejected/`, `16` partial-promotion twins removed), updated `Status:` headers and stale cross-refs across surviving `implemented/` ADRs (closes `I-000501`), added three `implemented/` ADRs, and corrected `.github/workflows/ci.yml` command citations to `cargo nextest run --locked` and `cargo test --locked --doc`.
  - Aligned `.agents/specs/`, `.agents/knowledge/`, `apps/mind-viewer/DESIGN.md`, and `crates/mindcore-runtime/docs/grammar.md` (`canonical-knowledge/3`), clearing repo-wide markdown lint violations (`225/225` files clean).

### Upgrade & compatibility notes

- **No new SQLite migrations:** Schema migrations `0001`–`0027` are unchanged since `v0.2.0` (`tooling/migrations/migrations.lock.json` unchanged).
- **Projection compiler version:** `compiler::VERSION` is bumped to `"canonical-knowledge/3"` ([#276](https://github.com/42ch-dev/mindcore/pull/276)) alongside the shared CJK+ASCII tokenizer.
- **Fail-closed serving and input validation:** Served `memory.spaces.create` defaults to `CreateAdmission::DenyAll` unless hosts configure `MemoryAdapter::with_create_admission(...)` (`I-000155`); `extensions_wire` and `batch_extensions_wire` reject non-object, non-null JSON values (`I-000491`); and `initialize_shared_sqlite` asserts WAL journal mode before clearing `query_only` (`I-000489`) ([#277](https://github.com/42ch-dev/mindcore/pull/277)).
- **`mindcore-nshm` API record:** `crates/mindcore-nshm` ships `nsh-api/` compatibility records for downstream `nsh check` ([#278](https://github.com/42ch-dev/mindcore/pull/278), [#284](https://github.com/42ch-dev/mindcore/pull/284)).
- **Native Shell pins:** `apps/mind-viewer/nsh.{json,lock}` pins `agents-hub-nshm` at `0.5.0`, while all internal `mindcore-*` / `mind-viewer-folder-source` pins align to `0.3.0` (`^0.3.0`).

## [0.3.0-rc.2] - 2026-12-27

> **Prerelease (`0.3.0-rc.2`):** Git-only tag and GitHub Pre-release. No crates.io upload runs for a SemVer prerelease; the stable `v0.3.0` release remains Owner-manual via `.github/workflows/new-release.yml`.

### Highlights since `v0.3.0-rc.1`

- **`Mind Viewer` `agents-hub-nshm` `0.5.0` upgrade and diagnostics/refusal adaptation ([#282](https://github.com/42ch-dev/mindcore/pull/282)):**
  - Upgraded `agents-hub-nshm` from `0.4.0` to `0.5.0` in `apps/mind-viewer/nsh.{json,lock}` (`nsh-core` unchanged at `0.11.0`).
  - Defensively copied and allowlist-validated sanitized `DiscoveryView` failure reasons (`probeFailedReasons` and `untrustedReasons`) against `DiscoveryFailureReason` across `src/reasoning/hub.ts`, `src/analysis/tiers.ts`, `src/state/consent.ts`, `src/state/harness.ts`, and `src/state/windowFlow.ts`, mapping each category (including `untrusted_executable` and `probe_timeout`) to fixed Chinese UI copy without exposing raw codes, paths, or credentials.
  - Added `TurnFailureCause` classification for actionable turn/provider interruption codes (`RATE_LIMITED`, `QUOTA_EXCEEDED`, `MODEL_NOT_FOUND`, `CONTEXT_OVERFLOW`, `PROTOCOL_ERROR`) alongside `TIMEOUT` with calm Chinese `RunBar` copy while keeping `promptDispatched` delivery tracking honest across `hub.ts`, `turn.ts`, `driver.ts`, `run.ts`, and `windowFlow.ts`.
  - Added contract and regression test coverage for `safeFrame` stripping of `tool_call_update` metadata and `plan` text, fail-closed `permissionMode: "denyAll"` session checks, and `UsageView` / `ReclaimProofView` compatibility, and updated `.agents/specs/applications/mind-viewer.md`.
  - Carries forward the full `v0.3.0-rc.1` baseline (`#275`–`#280`).

### Upgrade & compatibility notes

- **No new SQLite migrations:** Schema migrations `0001`–`0027` are unchanged since `v0.2.0` (`tooling/migrations/migrations.lock.json` unchanged).
- **Native Shell pins:** `apps/mind-viewer/nsh.{json,lock}` pins `agents-hub-nshm` at `0.5.0`, while all internal `mindcore-*` / `mind-viewer-folder-source` pins align to `0.3.0-rc.2` (`^0.3.0-rc.2`).

## [0.3.0-rc.1] - 2026-12-27

> **Prerelease (`0.3.0-rc.1`):** Git-only tag and GitHub Pre-release. No crates.io upload runs for a SemVer prerelease; the stable `v0.3.0` release remains Owner-manual via `.github/workflows/new-release.yml`.

### Highlights since `v0.2.0`

- **Shared CJK+ASCII tokenizer, query-ranked `recall_context`, and `MindFrame` fixes ([#276](https://github.com/42ch-dev/mindcore/pull/276)):**
  - Added zero-dependency `mindcore_base::tokenize` (`is_cjk_ideograph`, `is_single_cjk_term`, `tokenize`, `query_terms`, `MAX_QUERY_TERMS = 128`), wired across `mindcore-runtime` (`spoke/policy.rs`, `spoke/entry/catchup.rs`, `spoke/served_knowledge.rs`), `mindcore-sqlite` (`retrieval.rs`), and `mindcore-spi` (`workflows.rs`), and bumped projection `compiler::VERSION` to `"canonical-knowledge/3"`.
  - Passed `request.query` into `release_knowledge` / `knowledge_release` via `KnowledgeReleaseQuery.query`, ranking matching entries by `(score DESC, entry_id ASC)` while keeping strict `entry_id ASC` digest folding, `query.budget`-bounded candidate retention, and the 50/50 bidirectional water-filling budget.
  - Closed `I-000241` (included revoked-only and conflict-chain revoked Facts in `suppressed_facts` / `FrameContent.suppressed` / `CompletenessFlags.suppressed`, keeping `Vec<String>` compatibility, and added typed `SuppressionReason::{Superseded, Revoked, SupersededAndRevoked}` in additive `suppressed_reasons` / `suppressed_fact_reasons` `BTreeMap` fields omitted when empty).
  - Closed `I-000254` (serde-defaulted `source_id`, `quote_span`, and `version` provenance fields on `FrameItem::Knowledge` and `RetrievalCandidate`, with truthful `anchor_status` in `mindcore-reference`), `I-000243` (`tools.rs` `read_container_view_output()` schema descriptions and layered-read spec aligned to `node_kind` `"collection"` / `"document"`), and `I-000256` (fail-closed `FrameSnapshot::revalidate_host_selections` with strict `HostTarget::{Memory, Knowledge { collection }}` routing, live same-transaction checks, and triple `record_id` `section_id` validation).

- **Option 2a pure-SQLite review, `knowledge_supersede` / `knowledge_revoke`, and safety fixes ([#277](https://github.com/42ch-dev/mindcore/pull/277)):**
  - Added `Mind::ensure_review_writable()` and `PublishPlan::PureSqliteFresh` so fresh `review`, `review_with_receipt`, and `dismiss_candidate` run atomically under `AccessMode::SharedSqlite` when no `journal_dir` publisher is attached (strictly gated by live `review` grant; `ReadOnly` still refuses `READ_ONLY_SECONDARY`, unsettled receipts from a prior publisher-bound handle still refuse `OUTCOME_UNCERTAIN`, and attached publishers remain `ReadWrite`-only). Pending candidates remain invisible to `recall` / `recall_context` until reviewed.
  - Exposed `Mind::knowledge_supersede`, `Mind::knowledge_revoke`, and `KnowledgeRetireOutcome` (re-exported under `#[cfg(feature = "spoke")]`) backed by `mindcore_sqlite::{supersede_entry_in, revoke_entry_in}` in one `BEGIN IMMEDIATE` transaction with live `knowledge_write` grant checks, JCS SHA-256 idempotency receipts, `StoredRevisionStale` CAS guards, registered-carrier / self-supersede / reserved document-entry refusals, and hiding across all five read surfaces (`knowledge_get`, `knowledge_list`, `knowledge_list_page`, `recall_context`, `assemble_mind_frame`).
  - Closed `I-000155` (host-supplied `CreateAdmission` policy defaulting to `DenyAll` via `MemoryAdapter::with_create_admission(...)`, enforced before `self.repository.space(...)` so unauthorized peers receive identical undetailed `NOT_AUTHORIZED` for served `memory.spaces.create`), `I-000489` (`assert_wal_journal_mode` in `initialize_shared_sqlite` before `PRAGMA query_only = OFF`), and `I-000491` (`extensions_wire` and `batch_extensions_wire` reject non-object, non-null JSON values with `INVALID_INPUT`).

- **Zero-glue `mindcore-nshm` and `mindcore-cli` lifecycle closure ([#278](https://github.com/42ch-dev/mindcore/pull/278)):**
  - `mindcore-nshm`: added `listCandidates`, `assembleMindFrame`, `supersedeKnowledge`, `revokeKnowledge`, and Option 2a pure-SQLite `review` when `journalDir` is omitted; gated `MindcoreClient::access_mode()` and `try_promote_writer()` on `writer_ready` via `effective_access_mode_kind` (closes `I-000495`); recorded and packaged `nsh-api/` compatibility snapshots so downstream `nsh check` sees an API record.
  - `mindcore-cli`: added `mind create`/`list`/`get` (tenant-level `create`/`list` require no `--mind-id`), `subject ensure`, `grant issue`/`revoke`/`list`, `candidates list`, `frame` CLI subcommand and default `mind_frame` MCP tool, `knowledge supersede`/`revoke` CLI subcommands and `--allow-admin-writes`-gated `mind_knowledge_supersede` / `mind_knowledge_revoke` MCP tools, and opt-in `capture --auto-promote` / `mind_capture.auto_promote` (default `false`, pre-checks live `review` + `records_write` grants and supports Option 2a under `shared_sqlite` without `--journal-dir`).
  - Closed the MCP connection (`opened.close().await`) before sending the reply so consecutive writes release the writer lock promptly, and updated embedded `crates/mindcore-cli/SKILL.md` and `docs/cli-mcp.md`.

- **`Mind Viewer` living workbench, `agents-hub-nshm` stable bump, and `I-000496` ([#279](https://github.com/42ch-dev/mindcore/pull/279)):**
  - Added an EN/ZH multi-token AND search bar with cross-tab hit jumps (`SearchBar.tsx`), an in-flow `模拟 Agent 上下文` preview backed by `assembleMindFrame` and `recallContext` (`ContextPreview.tsx`), and an expandable Option 2a `待审候选` review queue (`CandidateQueue.tsx`) wired to `listCandidates` / `review` via journal-less `runCandidateReview` in `shared_sqlite` while keeping import, bare-Git, and knowledge-retire writes disabled outside `read_write`.
  - Added Knowledge `以新内容替代` and `撤回此条` actions (`Item.tsx`, `KnowledgeModals.tsx`) with `sourceAnchor` preservation, `extensions.mindcore.prior_versions` chaining, authority-and-Mind-scoped withdrawn history (`查看已撤回`), best-effort orphan rollback on failure, and calm inline conflict notices (`刷新最新内容`) that disable stale double-submit while keeping the edited draft intact.
  - Bumped `agents-hub-nshm` from `0.4.0-rc.1` to stable `0.4.0` in `apps/mind-viewer/nsh.{json,lock}`, synced `apps/mind-viewer/DESIGN.md` and `.agents/specs/applications/mind-viewer.md`, and re-read live `normalizeAccessMode(client.accessMode())` inside `runWithTracking` (closes `I-000496`).

- **Post-`v0.2.0` docs alignment, ADR cleanup, and `v0.3` residuals ([#275](https://github.com/42ch-dev/mindcore/pull/275), [#280](https://github.com/42ch-dev/mindcore/pull/280)):**
  - Aligned bilingual `README.md` and `README.zh-CN.md` (removed stale `Status: alpha` badge, updated Route B / Route A-lite storage status and crates.io OIDC Trusted Publishing guidance), fixed `docs/migrating-from-tools-adopt.md` schema classification (`schema_divergent` vs. `schema_unrecognized`, closes `I-000499`), refreshed `docs/serving.md` against runtime/daemon code (closes `I-000313`), and updated `docs/releasing.md` to reflect that all six public crates are claimed on crates.io with Trusted Publishing active.
  - Pruned `.agents/adr/proposed/` from 29 to 7 ADRs (6 moved to `rejected/`, 16 partial-promotion twins removed in favor of their surviving `implemented/` records) with a complete disposition table in `.agents/adr/implemented/process/2026-12-26-v03-scope-pruning-and-adr-cleanup.md`.
  - Shared the `writer_ready` readiness predicate across `TenantRepos`, `FrameComposition`, and `DynamicDocumentStore` so half-promoted clients serve read-only without poisoning the read-only cache (closes `I-000503`), updated `Status:` headers and removed stale `proposed/` twin pointers across all 16 surviving sole-authority `implemented/` ADRs plus `.agents/specs/testing/eval-contract.md` (closes `I-000501`), and refreshed doc-comments in `crates/mindcore-runtime/src/{serving,tools}.rs` (closes `I-000502`).

### Upgrade & compatibility notes

- **No new SQLite migrations:** Schema migrations `0001`–`0027` are unchanged since `v0.2.0`.
- **Projection compiler version:** `compiler::VERSION` is bumped to `"canonical-knowledge/3"` ([#276](https://github.com/42ch-dev/mindcore/pull/276)) alongside the shared CJK+ASCII tokenizer.
- **Fail-closed serving and input validation:** Served `memory.spaces.create` defaults to `CreateAdmission::DenyAll` unless hosts configure `MemoryAdapter::with_create_admission(...)` (`I-000155`); `extensions_wire` and `batch_extensions_wire` reject non-object, non-null JSON values (`I-000491`); and `initialize_shared_sqlite` asserts WAL journal mode before clearing `query_only` (`I-000489`) ([#277](https://github.com/42ch-dev/mindcore/pull/277)).
- **`mindcore-nshm` API record:** `crates/mindcore-nshm` now ships `nsh-api/` compatibility records for downstream `nsh check` ([#278](https://github.com/42ch-dev/mindcore/pull/278)).

## [0.2.0] - 2026-12-26

### Highlights since `v0.1.0`

- **Six-crate public cohort consolidation and host-owned execution model ([#259](https://github.com/42ch-dev/mindcore/issues/259), [#260](https://github.com/42ch-dev/mindcore/issues/260), [#261](https://github.com/42ch-dev/mindcore/issues/261), [#268](https://github.com/42ch-dev/mindcore/pull/268)):**
  - Merged `mindcore-knowledge` and `mindcore-spoke` into `mindcore-runtime` behind additive Cargo features (`default = ["spoke", "deliberation"]`; `spoke` implies `knowledge`; `serving` and `tokio-completion` are opt-in).
  - Replaced runtime-internal async/timer assumptions with host-provided `HostServices` (`Timer`/`DeadlineTimer` and `Blocking`, or `HostServices::single_threaded()`), passed via `with_host_services` / `open_with_services` and re-exported by `mindcore-runtime`.
  - Dropped `futures-timer` from `mindcore-spi` and `runtime-tokio` from root `sqlx` features (`sqlite`, `macros`, `migrate` only); `MindStore` owns one `SqliteConnection` per handle with bounded acquisition deadline and worker drain on close.
  - Public publish order (6 crates): `mindcore-base` → `mindcore-spi` → `mindcore-sqlite` → `mindcore-runtime` → `{ mindcore-nshm, mindcore-cli }`.

- **SPOKE `0.20` cohort and byte-faithful history replay:**
  - Moved the SPOKE cohort to the `0.20` line (`>=0.20.0, <0.21.0`, locked at `0.20.0`): `spoke-schemas` and `spoke-operations` in `[workspace.dependencies]`, and `spoke-connect` for SQLite tests (`ADR 2026-12-05 SPOKE 0.20 serving cohort`).
  - Implemented `HistoryPort::list_history_revisions` and `HistoryPort::diff_history_revisions` in `mindcore-sqlite` behind the existing `KNOWLEDGE_READ` grant, returning ascending cursor-paged revisions and RFC 6902 diffs (RFC 8785 key order) over the existing revision chain. Missing or hidden entries return `NOT_FOUND`, revisions below `history_floor_revision` return `HISTORY_TRUNCATED`, and backwards ranges return `INVALID_INPUT`.
  - Extended `SourceAnchor` in `mindcore-base` with optional `source_snapshot` (`revision` required, `system` optional) and `span_digest` (`algorithm: "sha256"`, 64 lowercase hex), and updated cognition projection and `validate_mind_state` to the `0.20` lineage and slot-inventory signatures.
  - Passed `mindcore_runtime::assemble_view_policy()` (`LastCommitted`) from `mindcore-daemon` to the `0.20` Connect responder; served `assemble` remains refused with no baseline face composed and no new capability advertised.
  - Preserved stored JSON bytes on history replay (`created_at`/`updated_at` spellings and `modules` presence are no longer normalised). Append-only migration `0020_cognition_append_prior_shape.sql` widens `cognition_records.append_prior_shape` to `(0,1,2,3)` so shape `3` distinguishes a present `modules` object without a cognition module from an absent `modules` object (shape `1`).

- **Immutable SQLite migrations `0021`–`0027`, durable ingest, and Mind production:**
  - Appended and locked migrations `0021_ingest_runs.sql` (immutable ingest run manifest and deterministic source chunks), `0022_ingest_production.sql` (producer journal with role checkpoints, chunk vocabulary, and settled proposals), `0023_ingest_reviewer_absent.sql` (reviewer-absence state on failed reviews), `0024_ingest_settlement_decision.sql` (settlement decision metadata for deterministic replay), `0025_mind_profiles.sql` (Mind definition bound to one primary Subject), and `0026_ingest_perspective.sql` (per-document access decisions and answered judgment batches) in `tooling/migrations/migrations.lock.json`.
  - Appended `0027_memory_extensions.sql` to persist and round-trip memory `extensions` across SQLite, runtime, CLI/MCP, and Native Shell surfaces ([#269](https://github.com/42ch-dev/mindcore/pull/269), [#270](https://github.com/42ch-dev/mindcore/pull/270)).
  - Exposed runtime and `mindcore-nshm` ingest, profile, and source APIs: `importDocuments`, `startIngest`, `ingestStep`, `ingestAnswer`, `ingestStatus`, `listIngestRuns`, `runContributions`, `saveProfile`, `profile`, `sourceIdentities`, `readSource`, and `sourcePassage`.

- **Multi-process access: Route B single-writer and Route A-lite `AccessMode::SharedSqlite` ([#263](https://github.com/42ch-dev/mindcore/issues/263), [#265](https://github.com/42ch-dev/mindcore/issues/265), [#266](https://github.com/42ch-dev/mindcore/issues/266), [#269](https://github.com/42ch-dev/mindcore/pull/269), [#270](https://github.com/42ch-dev/mindcore/pull/270)):**
  - Added a companion per-database writer lock with `OpenMode::{ReadWrite, ReadOnly, Auto}`, `AccessMode`, worker-owned teardown, `ReadOnlyStore`, fast-fail retryable `READ_ONLY_SECONDARY` refusals, and in-place `try_promote_writer()` / `tryPromoteWriter()` promotion (resolves `I-000405`–`I-000407`).
  - Added Route A-lite `AccessMode::SharedSqlite` so `OpenMode::Auto` falls back to concurrent SQLite capture/read writes when another process holds the exclusive writer lock, while preserving full read-only browsing and explicit writer promotion.
  - Exposed these modes across `mindcore-sqlite`, `mindcore-runtime`, `mindcore-cli`, `mindcore-nshm` (`OpenModeKind`, `AccessModeKind`, `tryPromoteWriter`), and `apps/mind-viewer` (`mode: "auto"` with `shared_sqlite` secondary-mode gating and copy).

- **`recallContext` 50/50 bidirectional water-filling budget ([#269](https://github.com/42ch-dev/mindcore/pull/269), [#270](https://github.com/42ch-dev/mindcore/pull/270)):**
  - Replaced the previous recall allocation with a 50/50 bidirectional water-filling budget across memory and knowledge items, with optional `knowledge_reserve` (Rust/CLI/MCP) and `knowledgeReserve` (Native Shell) tuning.

- **Single-binary `mindcore` CLI, stdio `mindcore mcp`, and embedded `--skill` ([#268](https://github.com/42ch-dev/mindcore/pull/268)):**
  - Added `crates/mindcore-cli` (`[[bin]] name = "mindcore"`) with zero-daemon CLI flags, `MINDCORE_*` environment bindings, and structured `--json` errors with stable exit codes.
  - Added `mindcore mcp`, a CRLF-safe stdio JSON-RPC 2.0 MCP server with least-privilege default tools; admin writes are opt-in via `--allow-admin-writes` and remain grant-checked.
  - Added `mindcore --skill` backed by an automated drift-guard test and a thin `.agents/skills/mindcore/SKILL.md` entry point.

- **Native Shell module (`mindcore-nshm`), `nsh-core` `0.11.0`, `agents-hub-nshm` `0.4.0-rc.1`, and Node addon retirement ([#250](https://github.com/42ch-dev/mindcore/issues/250), [#252](https://github.com/42ch-dev/mindcore/issues/252), [#254](https://github.com/42ch-dev/mindcore/issues/254), [#255](https://github.com/42ch-dev/mindcore/issues/255), [#256](https://github.com/42ch-dev/mindcore/issues/256), [#257](https://github.com/42ch-dev/mindcore/issues/257), [#258](https://github.com/42ch-dev/mindcore/issues/258), [#271](https://github.com/42ch-dev/mindcore/pull/271)):**
  - Added `crates/mindcore-nshm` exporting the `"mindcore"` module specifier (`MindcoreClient`, `MindHandle`, typed `MindcoreRefusal`) with opt-in `deliberation` (`default = []`), and retired `crates/mindcore-binding` and `bindings/node` with no `.node` loader or compatibility shim.
  - Upgraded `nsh-core` to `0.11.0` in `crates/mindcore-nshm` and `apps/mind-viewer/ext/folder-source` (migrating to `file_dialog().open_folder()`), and updated CI's `nshm` job to `v0.11.0` with SHA-256 verification.
  - Migrated `apps/mind-viewer` harness execution to `agents-hub-nshm` and upgraded to `0.4.0-rc.1`: redacted `plan` frame text at the harness boundary, honest `RefusalView.promptDispatched` propagation (including concurrent `cancel()` + `turn()` and preventing `DestinationChanged`/preflight refusals from downgrading dispatched turns to `"blocked"`), `ReclaimProofView` `cleanup: "not_needed"`, two-tier consent, searchable provider/model picker, reconciled launch recovery, and preview-intent-bound approvals.

- **Windows CI and cross-platform hygiene ([#268](https://github.com/42ch-dev/mindcore/pull/268), [#271](https://github.com/42ch-dev/mindcore/pull/271)):**
  - Added a `windows-latest` CI lane with `core.autocrlf=false` checkout, Windows `storage_identity`, `cfg(not(windows))` directory `sync_all`, and CRLF-safe MCP frame limiting.
  - Added root `.gitattributes` pinning `*.sql text eol=lf` to preserve SQLite migration checksums on Windows checkouts (closes `I-000498`).
  - Gated the POSIX unlink-while-open test `multiprocess_rw::test_e_promote_after_external_delete_returns_not_initialized_without_recreating` with `#[cfg(unix)]` and removed the matching `--skip` from CI's Windows job (closes `I-000497`).

- **Crate packaging, READMEs, and documentation ([#273](https://github.com/42ch-dev/mindcore/pull/273)):**
  - Added standalone English `README.md` files for all six public crates (`crates/mindcore-{base,spi,sqlite,runtime,nshm,cli}/README.md`) distinguishing the three entry-point crates (`mindcore-runtime`, `mindcore-nshm`, `mindcore-cli`) from the three internal foundation crates (`mindcore-base`, `mindcore-spi`, `mindcore-sqlite`), and added `crates/mindcore-cli/LICENSE` for packaging.
  - Updated root bilingual `README.md` and `README.zh-CN.md` with entry-point vs. internal foundation framing and a simplified `mindcore-runtime` quickstart, and tightened `docs/` guides (`cli-mcp.md`, `concepts.md`, `for-agents.md`, `migrating-from-tools-adopt.md`, `quickstart.md`, `releasing.md`, `semver.md`, `serving.md`, `storage-compatibility.md`).

- **CI and release tooling ([#262](https://github.com/42ch-dev/mindcore/issues/262), [#268](https://github.com/42ch-dev/mindcore/pull/268)):**
  - Removed the redundant `prerelease` checkbox from `.github/workflows/new-release.yml` so prerelease status is derived solely from the SemVer `-` suffix, with fail-closed `CHANGELOG.md` core-section checking.
  - Updated `tooling/release/bump-version.mjs` to sync internal workspace path dependencies in `fixtures/native-shell-consumer/nsh.{json,lock}` and `apps/mind-viewer/nsh.{json,lock}` while leaving external registry packages untouched.
  - Expanded the publishable cohort to six crates ending with `mindcore-cli` in `tooling/semver/check.mjs` and `.github/workflows/release.yml`, and sharded pull-request nextest runs alongside parallel `nsh check` / `nsh test` legs.

### Breaking changes & upgrade notes

- **Removed crates:** `mindcore-knowledge` and `mindcore-spoke` are removed; depend on `mindcore-runtime` with the required additive features (`knowledge`, `spoke`, `deliberation`, `serving`, `tokio-completion`).
- **Node addon removed:** `crates/mindcore-binding` and `bindings/node` are removed; migrate TypeScript/Native Shell consumers to `mindcore-nshm` (`"mindcore"` import, `MindcoreClient.open`, `openMindAs`, keyed writes with `idempotencyKey`, typed `MindcoreRefusal`).
- **SPOKE `0.20` and host-owned execution:** External `HistoryPort` implementors must add `list_history_revisions` and `diff_history_revisions`. Rust embedders must supply `HostServices` at the composition boundary and enable `serving` / `tokio-completion` explicitly if needed.
- **Forward-only storage migrations (`0020`–`0027`):** Back up existing stores before upgrading. Forward migration preserves rows, while `0.1.0` and older builds refuse databases that have applied a later migration (see `docs/storage-compatibility.md`).

*(Historical prerelease notes for `v0.2.0-rc.2`, `v0.2.0-rc.1`, and `v0.2.0-alpha.1` remain below.)*

## [0.2.0-rc.2] - 2026-12-26

> **Prerelease (`0.2.0-rc.2`):** Git-only tag and GitHub Pre-release. No crates.io upload runs for a SemVer prerelease; the stable `v0.2.0` release remains Owner-manual via `.github/workflows/new-release.yml`.

### Highlights since `v0.2.0-rc.1`

- **Concurrent SQLite Route A-lite (`AccessMode::SharedSqlite`), migration `0027`, and `recallContext` 50/50 budget ([#269](https://github.com/42ch-dev/mindcore/pull/269), [#270](https://github.com/42ch-dev/mindcore/pull/270)):**
  - Added `AccessMode::SharedSqlite` so `OpenMode::Auto` falls back to concurrent SQLite capture/read writes when another process holds the exclusive writer lock, while preserving full read-only browsing and explicit `try_promote_writer()` promotion.
  - Appended migration `0027` to persist and round-trip memory `extensions` across SQLite, runtime, CLI/MCP, and Native Shell surfaces.
  - Implemented a 50/50 bidirectional water-filling budget for `recallContext` with optional `knowledge_reserve` / `knowledgeReserve` tuning.
  - Exposed `SharedSqlite` and `knowledgeReserve` in `mindcore-nshm`, aligned `apps/mind-viewer` secondary-mode gating and copy for `shared_sqlite`, and updated specs and ADRs.

- **Single-binary `mindcore` CLI, stdio MCP server, embedded `--skill`, and 6-crate release surface ([#268](https://github.com/42ch-dev/mindcore/pull/268)):**
  - Added `crates/mindcore-cli` (`[[bin]] name = "mindcore"`) with zero-daemon CLI flags, `MINDCORE_*` env bindings, structured `--json` errors with stable exit codes, and `mindcore mcp` stdio JSON-RPC 2.0 (CRLF-safe, least-privilege default tools; admin writes opt-in via `--allow-admin-writes` and still grant-checked).
  - Added `mindcore --skill` with an automated drift-guard test and a thin `.agents/skills/mindcore/SKILL.md` entry point.
  - Wired `SharedSqlite`, `knowledge_reserve`, and `extensions` round-trip integration tests; expanded the publishable cohort to six crates ending with `mindcore-cli` in `tooling/semver/check.mjs` and `.github/workflows/release.yml` (prereleases still skip crates.io uploads); updated `docs/cli-mcp.md`, `docs/releasing.md`, `docs/quickstart.md`, `docs/semver.md`, and bilingual READMEs.
  - Added the lightweight `windows-latest` CI lane (with `core.autocrlf=false` checkout, Windows `storage_identity`, `cfg(not(windows))` directory `sync_all`, and CRLF-safe MCP framing).

- **Native Shell `0.11.0`, `agents-hub-nshm` `0.4.0-rc.1`, and Windows hygiene ([#271](https://github.com/42ch-dev/mindcore/pull/271)):**
  - Upgraded `nsh-core` in `crates/mindcore-nshm` and `apps/mind-viewer/ext/folder-source` (migrating to `file_dialog().open_folder()`) and updated CI's `nshm` job to `v0.11.0` with SHA-256 verification.
  - Upgraded `apps/mind-viewer` to `agents-hub-nshm` `0.4.0-rc.1`: redacted `plan` frame text at the harness boundary, propagated `RefusalView.promptDispatched` honestly (including concurrent `cancel()` + `turn()` and preventing `DestinationChanged`/preflight refusals from downgrading dispatched turns to `"blocked"`), handled `ReclaimProofView` `cleanup: "not_needed"`, updated narrowed union / new boolean test fakes, and aligned Tier 2 `structured_shot` framing notes in `.agents/specs/applications/mind-viewer.md`.
  - Added root `.gitattributes` pinning `*.sql text eol=lf` to preserve SQLite migration checksums on Windows checkouts (closes `I-000498`), and gated POSIX unlink-while-open test `multiprocess_rw::test_e_promote_after_external_delete_returns_not_initialized_without_recreating` with `#[cfg(unix)]` while removing the matching `--skip` from CI's Windows job (closes `I-000497`).

## [0.2.0-rc.1] - 2026-12-25

> **Prerelease (`0.2.0-rc.1`):** Git-only tag and GitHub Pre-release. No crates.io upload runs for a SemVer prerelease; the stable `v0.2.0` release remains Owner-manual via `.github/workflows/new-release.yml`.

### Highlights since `v0.2.0-alpha.1`

- **Multi-process single-writer & unlimited readers ([#263](https://github.com/42ch-dev/mindcore/issues/263), [#265](https://github.com/42ch-dev/mindcore/issues/265), [#266](https://github.com/42ch-dev/mindcore/issues/266)):**
  - Companion per-database writer lock with `OpenMode::{ReadWrite, ReadOnly, Auto}`, `AccessMode`, and ownership teardown in `mindcore-sqlite`, plus in-place `try_promote_writer()` promotion.
  - `mindcore-runtime` wires `ReadOnlyStore` and fast-fail retryable `READ_ONLY_SECONDARY` refusals; `mindcore-nshm` exposes `OpenModeKind` / `AccessModeKind` unions and `tryPromoteWriter`.
  - `apps/mind-viewer` adopts `mode: "auto"` read-only secondary UX with bilingual docs, specs, and ADR; resolves `I-000405`–`I-000407` with zero new SQLite migrations.

- **Five-crate public cohort consolidation ([#259](https://github.com/42ch-dev/mindcore/issues/259), [#260](https://github.com/42ch-dev/mindcore/issues/260), [#261](https://github.com/42ch-dev/mindcore/issues/261)):**
  - `mindcore-knowledge` and `mindcore-spoke` are merged into `mindcore-runtime` behind additive Cargo features (`knowledge`, `spoke`, `deliberation`, `serving`, `tokio-completion`).
  - Publish order is now five public crates: `mindcore-base` → `mindcore-spi` → `mindcore-sqlite` → `mindcore-runtime` → `mindcore-nshm`.
  - Added the `mindcore-runtime` feature-matrix CI gate, per-thread allocation counting in the `mindcore-spi` visibility test, and synced docs, specs, and consolidation ADR.

- **Host-owned execution model:**
  - Hosts compose one `HostServices` value (host `Timer`/`DeadlineTimer` and `Blocking` worker, or `HostServices::single_threaded()`) passed through `with_host_services` / `open_with_services`; `mindcore-runtime` re-exports the seam.
  - `mindcore-spi` drops `futures-timer`; root `Cargo.toml` configures `sqlx` without `runtime-tokio` (`sqlite`, `macros`, `migrate` only); `MindStore` owns one `SqliteConnection` per handle with bounded acquisition deadline and worker drain on close.
  - Default `mindcore-runtime` closure (`default = ["spoke", "deliberation"]`; `spoke` implies `knowledge`) is runtime-free; `serving` (pulling `spoke-connect` and `tokio-completion`) and `tokio-completion` (`dep:tokio`) are opt-in.

- **Durable ingest and Mind production (`0021`–`0026`):**
  - Append-only migrations `0021_ingest_runs.sql` through `0026_ingest_perspective.sql` are embedded and locked in `tooling/migrations/migrations.lock.json`.
  - Runtime and `mindcore-nshm` expose `importDocuments`, `startIngest`, `ingestStep`, `ingestAnswer`, `ingestStatus`, `listIngestRuns`, `runContributions`, `saveProfile`, `profile`, `sourceIdentities`, `readSource`, and `sourcePassage`.

- **Native Shell module (`mindcore-nshm`) and Node addon retirement ([#252](https://github.com/42ch-dev/mindcore/issues/252), [#254](https://github.com/42ch-dev/mindcore/issues/254), [#256](https://github.com/42ch-dev/mindcore/issues/256), [#257](https://github.com/42ch-dev/mindcore/issues/257)):**
  - `crates/mindcore-nshm` registers one module specifier (`"mindcore"`) exporting `MindcoreClient`, `MindHandle`, and typed `MindcoreRefusal`, with opt-in `deliberation` (`default = []`).
  - `crates/mindcore-binding` and `bindings/node` are removed with no `.node` loader or compatibility shim.

- **Mind Viewer and `agents-hub-nshm` `0.3.0` ([#250](https://github.com/42ch-dev/mindcore/issues/250), [#255](https://github.com/42ch-dev/mindcore/issues/255), [#258](https://github.com/42ch-dev/mindcore/issues/258)):**
  - Migrated harness execution to `agents-hub-nshm` and upgraded `apps/mind-viewer` to `agents-hub-nshm` `0.3.0`.
  - Added two-tier consent, searchable provider/model picker, reconciled launch recovery, preview-intent-bound approvals, and truthful failure labels.

- **CI and release tooling ([#262](https://github.com/42ch-dev/mindcore/issues/262)):**
  - Removed the redundant `prerelease` checkbox from `.github/workflows/new-release.yml`; prereleases are inferred solely from the SemVer `-` suffix, advancing same-core prereleases are supported, and the `CHANGELOG.md` core-section probe is fail-closed.
  - `tooling/release/bump-version.mjs` atomically syncs internal workspace path dependencies in `fixtures/native-shell-consumer/nsh.{json,lock}` and `apps/mind-viewer/nsh.{json,lock}` while leaving external registry packages (such as `agents-hub-nshm`) untouched.
  - CI runs `node tooling/semver/check.mjs --static` only (API diff stays at the release gate) plus sharded nextest and the `nshm` lane (`nsh check` / `nsh test`).

### Breaking changes & upgrade notes

- **Consolidated crates:** Depend on `mindcore-runtime` with the needed additive features (`knowledge`, `spoke`, `deliberation`, `serving`, `tokio-completion`) instead of removed `mindcore-knowledge` / `mindcore-spoke` crates.
- **Node addon removed:** Migrate TypeScript/Native Shell consumers to `mindcore-nshm` (`"mindcore"` import, `MindcoreClient.open`, `openMindAs`, keyed writes with `idempotencyKey`, typed `MindcoreRefusal`).
- **Rust embedders:** Supply `HostServices` at the composition boundary; enable `serving` / `tokio-completion` explicitly if needed.
- **Storage schema (`0021`–`0026`):** Keep a pre-upgrade backup before opening an existing store with this build; forward migration preserves rows, while older builds refuse a database that applied a later migration (`docs/storage-compatibility.md`).
  - `0021_ingest_runs.sql`: immutable ingest run manifest and deterministic source chunks.
  - `0022_ingest_production.sql`: producer journal (role checkpoints, chunk vocabulary, settled proposals).
  - `0023_ingest_reviewer_absent.sql`: reviewer-absence state on failed reviews.
  - `0024_ingest_settlement_decision.sql`: persisted settlement decision metadata for deterministic replay.
  - `0025_mind_profiles.sql`: Mind definition bound to one primary Subject.
  - `0026_ingest_perspective.sql`: per-document access decisions and answered judgment batches.
- **Before stable `v0.2.0` (Owner-manual):** Confirm crates.io name claim and Trusted Publishing for `mindcore-nshm` and ownership/policy for `mindcore-runtime` before dispatching stable `0.2.0`.
- **Deferred:** M13–M44 and `#53` / `I-000142`.

*(Note: Previous `v0.2.0-alpha.1` SPOKE `0.20` cohort notes remain in the `## [0.2.0-alpha.1]` section below.)*

### Added

- **spoke:** Adopt SPOKE 0.20 knowledge view and hydration

- **knowledge:** Add the v1 standard entry id codec

- **spoke:** Serve v1 standard ids through the knowledge view

- **m25-wp2:** Add shared scoped entry points and Mind facade

- **m25-wp2:** Expose the scoped knowledge face in the native binding

- **spi:** Bind frame anchor verifiers to the admitted snapshot

- **runtime:** Verify production Fact anchors against admitted sources

- **runtime:** Preserve full Memory anchors and verify them per admission

- **runtime:** Import source documents through the document gate

- **runtime:** Journal resumable ingest runs with deterministic chunks

- **runtime:** Add the versioned source-memory methodology and role contracts

- **runtime:** Execute ingest runs through durable extractor and reviewer checkpoints

- **runtime:** Prove material-to-Mind production from the consumer crate

- **runtime:** Expose the subject and candidate lifecycle through Mind

- **runtime:** Expose records, grants and freeze through Mind

- **runtime:** Adopt and write documents through Mind

- **knowledge:** Search admitted documents and page knowledge by keyset

- **consumer-mvp-s05:** Expose recall_context and absorb through Mind

- **sqlite:** Refuse unsupported schemas by name before migrating

- **sqlite:** Migrate callers and prove preserved rows

- **spi,runtime,spoke:** Add the erased completion channel

- **knowledge,spoke:** Expose attempt state and revoke cancelled attempts

- **spi,spoke,daemon:** Drain mutating tenant workers before lock release

- **sqlite:** Own one connection per store handle

- **sqlite:** Add the owned blocking seam and terminal transaction quarantine

- **runtime:** Gate Connect serving behind opt-in features

- **daemon:** Activate the serving surface in the daemon host

- **spoke:** Migrate publication and settlement producers to the owned lease

- **q02:** Add the shared cancellation-safe transaction seam

- **sqlite:** Own each store file once per process

- **nshm:** Scaffold the typed mindcore module and split deliberation out

- **nshm:** Open authenticated clients and independent Mind handles

- **nshm:** Export typed paged reads with opaque cursor integrity

- **nshm:** Stream recall_context through one pinned knowledge snapshot

- **nshm:** Deliver the typed Q05 client surface ([#191](https://github.com/42ch-dev/mindcore/issues/191))

- **nshm:** Uniform write receipts, provenance and adoption idempotency

- **runtime:** Gate knowledge puts behind required keys

- **nshm:** Open granted cell handles and wrap grant control

- **mind:** Save the Mind profile once and bind its primary subject

- **ingest:** Journal perspective access and judgment batch checkpoints

- **ingest:** Derive the source identity and carry the source path

- **ingest:** Decide and journal each document's access receipt

- **ingest:** Extract and settle the documents leg's facts

- **ingest:** List a requester's runs and read one document's access point

- **runtime:** Keep the admitted source path after reopening

- **nshm:** Save and read the Mind profile through the generated module

- **ingest:** Expose authorized source identities, current reads and the import verdict

- **nshm:** Bind source identity, import and versioned reads

- **ingest:** Reapply the judgments leg on the split perspective modules

- **ingest:** Start and recover a canonical perspective run

- **ingest:** Read admitted facts from the authorized settlement store

- **sqlite:** Page committed facts for the admitted read

- **ingest:** Drive the perspective production session through step and answer

- **ingest:** Publish the production session and prove it from outside the crate

- **ingest:** Land the production session driver prefix

- **runtime:** Expose ordered production pin admission

- **nshm:** Bind the production continuation and settlement evidence

- **runtime:** Start a production run from a generated import identity

- **runtime:** Answer a Mind's authorized document count before an analysis

- **nshm:** Start production runs and project judgment evidence

- **viewer:** Probe the Native Shell to omp process boundary

- **viewer:** Add the selection-bound folder source module

- **viewer:** Read a picked ZIP as bounded exact bytes

- **ingest:** Journal perspective access and judgment batch checkpoints

- **ingest:** List a requester's runs and read one document's access point

- **viewer:** Register the folder source and Mind modules

- **viewer:** Preview a folder and a ZIP through one UTF-8 intake

- **viewer:** Add the isolated omp host adapter and exact role frame

- **viewer-fixture:** Answer real role frames from the pinned corpus

- **viewer:** Bind consent and drive resumable analysis through MindCore

- **viewer:** Restore reviewed app re-anchor surface

- **mind-viewer:** Migrate harness execution to agents-hub-nshm with two-tier consent and onboarding visibility ([#250](https://github.com/42ch-dev/mindcore/issues/250))

- **nshm:** Add feature-gated deliberate export and provider injection

- **mind-viewer:** Add searchable provider/model picker and honest-state hardening ([#255](https://github.com/42ch-dev/mindcore/issues/255))

- **runtime:** Add additive Cargo features and module gating

- **sqlite:** Add companion writer lock, OpenMode/AccessMode, read-only preflight & promotion API

- **sqlite:** Unify MindStore/TenantDb ownership and harden worker-owned teardown

- **runtime:** Wire OpenMode, ReadOnlyStore, try_promote_writer, and READ_ONLY_SECONDARY

- **nshm:** Expose open mode, accessMode(), tryPromoteWriter(), and store error mappings

- **mind-viewer:** Open in auto mode with quiet read-only status and write gating

### Changed

- **spoke:** Freeze the 1a036ae old-client answers

- **spoke:** Compare the raw old-client payload bytes

- **spoke:** Pin the recorded old-client scope independently

- **spoke:** Freeze the retained-row 1a036ae answers

- **spoke:** Align the retained-row evidence with the locked cohort

- **spoke:** Record the V34 fence through the signed responder

- **spoke:** Prove the V34 stale fence wrote no third version

- **spoke:** Clear rust 1.100 clippy lints in the m25 s1 tests

- **daemon:** Expect the knowledge view capability

- **daemon:** Expect the knowledge view capability

- **m25:** Prove the signed standard view, hydration and gate evidence

- **m25:** Coordinate the standard/legacy overlap on one session

- **m25:** Prove the gate at the provider boundary

- **m25:** Number the invoke reads the overlap test coordinates on

- **m25:** Send V3 l1-only and assert V22's declared layers

- **m25-s2:** Deterministic gate probes and clippy cleanups

- **m25-s2:** Observe the gate recv parking on the permit

- **m25-s2:** Prove the gate with a bypassed control, fix docs

- **m25-s2:** Name the routing-bit race the bypassed control proves

- **m25-wp2:** Land the shared P1-P20 parity fixtures and Rust harness

- **m25-wp2:** Pin the real replay, delete, reflection and old-cohort baselines

- **m25-wp2:** Isolate vector state and prove the frame setting invariant

- **knowledge:** Align parity fixture docs and seed assertions

- **m25-wp2:** Run P1-P20 on the Node binding over the shared fixture

- **m25-wp2:** Emit the Rust parity reference and a production seeder

- **m25-wp2:** Pin the seed snapshot identity and the fresh-root claim

- **m25-wp2:** Drive the binding form from the Rust seeder and reference

- **m25-wp2:** Release failed Node fixtures and drop incidental fixture prose

- **knowledge:** Harden parity oracle and prelude guards

- **knowledge:** Prove repeated prelude leaves storage unchanged

- **knowledge:** Propagate prelude errors with question mark

- **knowledge:** Propagate prelude errors with question mark

- **spi:** Drop the redundant session accessor doctests

- **runtime:** Cover Memory cache miss and mid-resolution storage fault

- **runtime:** Prove both frame entry paths release verified anchors

- **runtime:** Move the source document in the release-checkpoint case

- **runtime:** Observe zero providers on the remaining Memory fault paths

- **spoke:** Pin the advancing clock to the grant expiry

- **r2:** Assert parsed-JSON exclusion and no-verifier Memory exclusion

- **spi:** Exclude a valid document-backed Memory anchor without a verifier

- **runtime:** Prove the source journey from an external consumer crate

- **sqlite:** Assert the embedded migration set on base upgrade

- **consumer:** Prove the whole Memory lifecycle across a store reopen

- **consumer:** Drop vacuous step 8 id assertions and align README subject wording

- **knowledge:** Prove the consumer knowledge journey and document it

- **consumer-mvp-s04:** Name the capacity reason on the bounded list

- **consumer-mvp-s05:** Exercise the whole MVP through Mind after reopen

- **consumer-mvp-s05:** Verify digests, ground revision, disclose recall bound

- **sqlite:** Prove seeded rows survive a failed migration

- **sqlite:** Keep cancellation proof deterministic

- **daemon:** Keep the fixture's store root alive for the surface

- **sqlite:** Wait for the worker without racing or starving it

- **spi:** Inject host timer and blocking services

- **spi,spoke,runtime,daemon:** Hand blocking work to the host seam

- **spoke:** Prove real publication cancellation completes both cleanup segments

- **consumer:** Drive a pending provider on a runtime-only bare executor

- **spoke:** Scope receipt gates by repository root

- **spoke:** Replay a busy decided batch and cancel before its I2

- **knowledge:** Race the lost create CAS from a second handle

- **spoke:** Race the lost install from a second handle

- **spi,sqlite,spoke,runtime:** Keep one publication Fence

- **runtime:** Keep neutral frame verifiers default-runnable

- **consumer:** Resolve dependency trees offline and frozen

- **spoke:** Prove the split's acquisition refusal past activation

- **sqlite:** Migrate the owned-connection fixture round one

- **sqlite:** Finish the owned-connection fixture migration

- **q02:** Bind the workflow adapter and served faces to the owned connection

- **sqlite:** Close the parity connection before its reopen

- **sqlite:** Drop the tautological reopen assertion

- **q02:** Run ingest, adoption and history dedup on the owned connection

- **runtime:** Serve the tools over the store connection

- **spoke:** Migrate the spoke fixtures to the owned connection

- **spoke:** Release each fixture lease before the next acquisition

- **spoke:** Drive the workflows fixtures on the owned connection

- **q02:** Run the runtime fixtures on the owned connection

- **q02:** Pin the acquisition budget against the fence window it leaves

- **q02:** One rule for what a fence may still use of its window

- **q02:** Migrate consumer fixtures to the owned connection

- **q02:** Remove the obsolete pooled publication fence

- **q02:** Prove publication cancellation, failed-BEGIN cleanup and close ordering

- **q02:** Keep the BEGIN phase unclaimed and await the original close future

- **q02:** Key the guard exemption to its type and pin the cancelled begin

- **q02:** Prove the executor releases on the handed-out waker

- **q02:** Hold the guard begin from a test gate and key the scan to the innermost impl

- **q02:** Lex the write-declaration scan and reject fields before any allowlist

- **q02:** Attribute the executor re-poll to a wake call

- **q02:** Keep raw identifiers out of the scan's raw-string path

- **q02:** Assert observed wake ordering, not poll counts

- **q02:** Tokenize raw identifiers by name and lifetimes whole

- **q02:** Read the return-type and trait scans through the tokenizer

- **q02:** Cancel a publication while its fence BEGIN is in flight

- **q02:** Read the worker registration in the poll that completes close

- **q02:** Close is independent of an external handle on the same database

- **q02:** Bound the close proof's wait, keeping its single-poll pending proof

- **q02:** Drop ordering claims the close proofs do not make

- **q02:** State the close proofs without a durable-before-close implication

- **q02:** Drop the tenant's last external handle under a pending close

- **q02:** The held writer's cleanup refusal is the publication's answer

- **q02:** Require the sweep fixture's tenant to close

- **q02:** Prove the held writer's fence BEGIN with the handle's begin gate

- **q02:** Force the admitted-poll cancellation window and latest-waker wake

- **q02:** Observe the raised cancellation mark in the admission barrier

- **q02:** Poll the cancellation mark without blocking the barrier deadline

- **daemon:** Scope the guard regression to quarantine and observed reuse

- **daemon:** State only what the guard regression covers

- **q02:** Enable tokio sync for the sqlite dev tree

- **runtime:** Bound gated ingest waits and drop wiring-only guard check

- **runtime:** Fail gated provider tests when the release gate expires

- **runtime:** Treat an expired gate wait as a timeout even when released

- **runtime:** Prove expired deadlines keep started writes and truthful receipts

- **sqlite:** Make the case-variant alias a case-only name

- **runtime:** Serve the anchor fixtures from their one store

- **s11:** Race settlement over one store and a raw second connection

- **runtime:** Close the dedup store before reopening its file

- **runtime:** Close loopback owners before reopening their files

- **spoke,runtime:** Keep one store owner across reopen fixtures

- **runtime:** Answer the loopback connection closes

- **loopback:** Handle the close results explicitly

- **ci:** Reach the failing diff in the partial-output fake git case

- **served_review:** Retry the crashed re-anchor on a restarted fixture

- **served_review:** Crash the re-anchor once it has reached its park

- **spoke:** Observe cancellation windows on a second connection

- **spoke:** Give the competing writer a connection of its own

- **sqlite:** Cancel a rollback in its own pending window

- **sqlite:** Cancel a rollback after its finish began

- **sqlite:** Cancel a rollback after its real terminal suspended

- **node:** Race two client processes over one store

- **spoke:** Key the single-document I2 fault apart from step 7

- **ci:** Validate affected selection and close coverage gaps ([#176](https://github.com/42ch-dev/mindcore/issues/176))

- **ci:** Cover an unselected dependency losing a feature ([#182](https://github.com/42ch-dev/mindcore/issues/182))

- **nshm:** Prove the typed Native Shell consumer surface

- **nshm:** Format the Q05 client surface

- **nshm:** Bind the deliberation port on every double

- **nshm:** Guard fixture policy, not a second TypeScript grammar

- **nshm:** Gate the release cursor with is_some_and

- **nshm:** Close paged-read sessions and inventory the recall boundaries

- Migrate every knowledge put caller to the gated path

- **fixture:** Drive the complete principal journey headlessly

- **spoke:** Allow the read-only adoption admission probe

- **runtime:** Pin the viewer baseline corpus and check its annotation

- **runtime:** Sharpen the baseline case outcomes and private passages

- **runtime:** Prove annotated profiles through the runtime and trim fixture-only checks

- **ingest:** Journal perspective fixtures through the exclusive start

- **runtime:** Label the fixture contract and pin its malformed inputs

- **runtime:** Bound the fixture contract and fold its input pins

- **runtime:** Keep the N4/N5 pin families apart and scope retirement

- **runtime:** Name the helper-dependent drift cases in retirement

- **ingest:** Align the nested display path caller with the import result

- **ingest:** Isolate the source-note bound from the exclusive-run refusal

- **ingest:** Call the internal production start on the integrated driver

- **ingest:** Prove the annotated corpus through the production session

- **ingest:** Settle every annotated row on the production window partition

- **ingest:** Assert the station's first judgment and the window reality

- **ingest:** Refuse the duplicate target on its own guard

- **nshm:** Prove consumer authority, ownership and replay boundaries

- **viewer:** Correct corpus bookkeeping on the explicit-judgment path

- **ingest:** Verify writer contributions, retries and revision origins

- **nshm:** Exercise viewer ingestion through the native consumer

- **nshm:** Enforce consumer refusals, evidence and caller isolation

- **native:** Match admitted citations and document payload IDs

- **nshm:** Read retained import paths without reloading source blobs

- **runtime:** Wrap production access imports with rustfmt

- **native:** Verify requester isolation and import receipt replay

- **nshm:** Check production fields in their own interfaces

- **runtime:** Drop the scripted predecessor panic test

- **spoke:** Register the disclosed document count read

- **native:** Verify settlement anchors and pinned fixture digests

- **ci:** Shard the pull-request nextest run into two parallel slices

- **ci:** Assert the sharded PR test matrix and single-leg doctests

- **ci:** Run nsh check and nsh test as parallel cached legs

- **ci:** Drop a vacuous nshm key assertion and fix a stale comment

- **ci:** Assert the nshm cache key and restore prefix from their own steps

- **ci:** Drop high-confidence redundant tests and incidental assertions

- **ci:** Drop duplicate tooling tests and derived assertions

- **ci:** Restore three independent mindcore-reference boundary guards

- **ci:** Wrap the mock_adapter mindcore_spi import as CI rustfmt does

- **ci:** Restore merge-gate coverage and correct the leg comment

- **nshm:** Scope source, run and receipt fields to their interfaces

- **nshm:** Complete the formatted interface assertions

- **nshm:** Consolidate production declarations into one field table

- **nshm:** Share Mind setup across paged read fixtures

- **nshm:** Use the repo entry convention and pin the outcome refusal

- **viewer:** Stage the annotated baseline as picker folders and ZIPs

- **viewer:** Leave the fixture guide outside the ZIP evidence change

- **viewer:** Drive the annotated October batch across the isolated host

- **viewer:** Exercise the registered October batch in the confined host proof

- **viewer:** Verify mixed folder budgets and deflated ZIP previews

- **viewer:** Assert preview states against public source identities

- **viewer:** Isolate cold preview builds from the desktop entry

- **viewer:** Name failed host operations and show preview results

- **nshm:** Scope source, run and receipt fields to their interfaces

- **nshm:** Complete the formatted interface assertions

- **nshm:** Consolidate production declarations into one field table

- **nshm:** Share Mind setup across paged read fixtures

- **viewer:** Match the preview pass summary contract

- **nshm:** Serialize write-contract fixtures behind one async gate

- **nshm:** Isolate temporary store ownership claims

- **nshm:** Clarify fixture gate lifetime

- **nshm:** Describe fixture gate limits accurately

- **nshm:** Restore source path regressions and consumer oracle

- **ci:** Restore the retained consumer oracle guard

- **nshm:** Await the client close before a fixture's root drops

- **nshm:** Fail fixture shutdown on close errors

- **viewer:** Ignore docs in interface field matching

- **nshm:** Cover deadline, cancellation, missing providers and policy rejection

- **nshm:** Gate deliberation target and tighten Q09 QC assertions

- **nshm:** Cover no_change deliberation branch

- **mindcore-nshm:** Format parity test after post-T2 main sync

- **nshm:** Prove Q12 consumer scenarios and schema boundaries

- **nshm:** Format consumer boundary tests

- **runtime:** Merge mindcore-knowledge and mindcore-spoke crates

- **workspace:** Update consumers to merged mindcore-runtime modules

- **spi:** Count visibility lookup allocations per thread

- **tooling:** Restore publish:false baseline fixture and drop old crate names

### Documentation

- **agents:** Defer upstream changes to the owner

- **knowledge:** Capture request-scoped serving pattern

- **m25-wp2:** Record reflection frame contract decision

- **m25-wp2:** Align reflection seed and P9 contract

- **knowledge:** Separate seed and vector-time construction

- **knowledge:** Keep reflection state outside construction

- Capture three-form parity oracle pattern

- **iteration:** Close M25 standardisation cohort

- **iteration:** Align promoted specs with shipped declarations

- **iteration:** Document the locked Node CI install

- **iteration:** Narrow binding conformance and client claims

- **knowledge:** Documented the five store diagnostics as supported API

- **knowledge:** Corrected the diagnostic unit and zero-count semantics

- **knowledge:** Qualified the commit-read unit to instrumented loads

- **knowledge:** Scoped the private-module rule around the diagnostic surface

- **knowledge:** Separated the private modules from the public store facade

- **knowledge:** Described the store facade without a negative overclaim

- **knowledge:** Replaced the facade inventory with a non-exhaustive statement

- **release:** Correct version, prerelease and migration baseline claims

- **release:** Resolve R3 QC findings

- **release:** Scope immutability and bump-version claims

- **semver:** Name the prerelease gate scripts

- **knowledge:** Defined the read tally by its instrumented call sites

- **knowledge:** Removed the duplicate reads tally documentation

- **knowledge:** Corrected the counter scope across routes

- **release:** Correct dispatch prerequisite and write-lock timing

- **release:** Narrow merge-time lock gate condition

- **knowledge:** Capture admission-bound anchor verification

- **knowledge:** Describe verifiers as per-admission answer caches

- **knowledge:** Scope legacy Fact anchor verification to resolvable proofs

- **knowledge:** Qualify legacy anchor misses to shape-valid anchors

- **knowledge:** Scope the anchor shape gate to Facts and state Memory's carrier checks

- **spi:** State cache-miss outcome per anchor path

- Record methodology-driven Mind production

- Bound production MVP to the wider batch programme

- Separate Memory consumption from cognition projection

- **specs:** State the real transaction shape of the ingest facade operations

- **specs:** Qualify the status and resume transaction boundaries

- **consumer-mvp:** Route source import through the authenticated host and fix the start_ingest NotFound cause

- **quickstart:** Unfence before the record steps and prove the sequence

- **quickstart:** Scope step 8 and refuse a prior-bearing target symlink

- **quickstart:** Scope tombstone reads to the explicit forms

- **consumer-mvp-s04:** State the baseline page gap and the cursor's grant binding

- **consumer-mvp-s05:** Align serving docs with served tools and provider defaults

- **consumer-mvp-s05:** Correct facade provider scope and knowledge flags

- **consumer-mvp-s05:** Order the journey as the module doc claims

- **adr:** Propose the nshm delivery form and a host-owned base ([#147](https://github.com/42ch-dev/mindcore/issues/147))

- **sqlite:** One recovery rule and the real failure paths

- **sqlite:** Name the empty-table trigger of UnrecognizedSchema

- **spi,spoke,daemon,knowledge:** Align the completion contract and repair two misplaced notes

- **knowledge:** State the store's real execution model for its Git jobs

- **knowledge:** Name the worker seam, not a thread guarantee, as the offload point

- **spi:** State the fixed host refusal code

- **q02:** State the executor wake gate as observed ordering

- **q02:** Explain why the terminal, not the decision, gates post-commit work

- **specs:** Align current-state specs with delivered host runtime

- **specs:** Correct publication lease and shutdown order

- **readme:** Align host runtime, ownership and serving guidance

- **readme:** Correct migration set and open-lock scope

- **host-runtime:** Fix constructor, clone and fence references

- **specs:** State the current opt-in serve faces

- **serving:** Compose the tenant repos with the store services

- **specs:** Drop the stale face-returns qualifier

- **host-runtime:** Fix grant lease and composition contract

- **ci:** Require root-cause fixes for workspace hangs

- **contributing:** Name the gate's base input and its fail-closed cases

- **contributing:** Retain corpus lint for documentation PRs

- Describe reference rendering purity ([#178](https://github.com/42ch-dev/mindcore/issues/178))

- Describe reference rendering determinism ([#179](https://github.com/42ch-dev/mindcore/issues/179))

- Clarify reference rendering has no hidden state ([#180](https://github.com/42ch-dev/mindcore/issues/180))

- Clean up README and align current-state contracts ([#183](https://github.com/42ch-dev/mindcore/issues/183))

- Keep version authority in machine configuration ([#185](https://github.com/42ch-dev/mindcore/issues/185))

- Fix version-authority review findings ([#186](https://github.com/42ch-dev/mindcore/issues/186))

- **adr:** Separate implemented decisions from remaining proposals ([#187](https://github.com/42ch-dev/mindcore/issues/187))

- **adr:** Define partial promotion and repair residual references ([#188](https://github.com/42ch-dev/mindcore/issues/188))

- **adr:** Align residual scope and gate positions ([#189](https://github.com/42ch-dev/mindcore/issues/189))

- **adr:** Propose the mind-viewer native consumer ([#190](https://github.com/42ch-dev/mindcore/issues/190))

- **ci:** Count five aggregate jobs and nshm among the skip-aware lanes

- **nshm:** Name the schema refusal wire signal

- **nshm:** Document the paged read and pinned recall contract

- **nshm:** Separate the Memory and Knowledge page bounds

- **nshm:** Place the plan-bound refusal before ranking

- **quickstart:** Keep one Native Shell section

- Document the Q07 write keys, receipts and principal handles

- **knowledge:** Return receipts from authorized write transactions

- **spec:** Align keyed ordering and replay attribution

- **iteration:** Close nshm-core-surface corpus

- **iteration:** Close nshm-core-surface corpus

- **spec:** Correct Native Shell handle and view contracts

- **iteration:** Correct authority ownership and ADR acceptance scope

- **adr:** Scope viewer acceptance beyond delivered fixture proofs

- **adr:** Align viewer proof duties and retained acceptance

- **close:** Name the delivered dependency and required nshm lane

- **checks:** Match the nshm lane offline environment

- **ingest:** Carry the predecessor's access authority wording

- **ingest:** Resolve the partial-run contract ambiguity

- **ingest:** Scope partial-run terminality to the exclusive contract

- **spoke:** Describe how a decided row settles without its caller

- **ingest:** Resolve the partial-run contract ambiguity

- **ingest:** Scope partial-run terminality to the exclusive contract

- **ci:** Correct the rust-cache comment rationale for RUSTFLAGS, shared-key and the tests writer

- **iteration:** Close mind-viewer corpus promotion

- **agents:** Refresh harness path symbols and version-pin rule ([#240](https://github.com/42ch-dev/mindcore/issues/240))

- **nshm:** Document feature-gated deliberate export and provider seam

- Cut over README, user docs and specs to seven public crates and nshm-only TypeScript form

- **specs:** Point daemon-kernel out-of-scope link at native-shell-module

- Correct Native Shell deliberate timeout pass-through

- **contributing:** Document public crates and Native Shell delivery form

- Avoid crate membership list in CONTRIBUTING

- **adr:** Promote the 2026-12-08 nshm and host-executor ADRs

- **adr:** Replace literal version pins with machine-source references

- **adr:** Add Superseded-by back-links and refresh release-pipeline Node note

- **adr:** Fix round-1 inspector factual drifts in implemented ADRs

- **adr:** Refer to publishable cohort in release pipeline

- **release:** Drop deleted knowledge and spoke crates from release surface

- **release:** Document five-crate additive features and doc fixes

- **specs:** Sync to five-crate layout and record consolidation ADR

- **specs:** Fix L3 QC residuals S-002 to S-004

- **specs:** Drop stale line-range citations and plan-state wording

- **specs:** Restore five-crate paths in soft-procedure pre-registration spec

- Document Route B multiprocess single-writer and unlimited readers

- Align spec and ADR with PropEnum OpenModeKind/AccessModeKind

### Fixed

- **spoke:** Gate view retirement on the negotiated capability

- **spoke:** Retain qualified layered reads and the session negotiation

- **spoke:** Decide document get from admitted cards

- **spoke:** Classify the carrier once and refuse an overlong v1 id early

- **spoke:** Retire present-but-empty carrier members by presence

- **runtime:** Scope catalog preparation and compact issuance

- **runtime:** Consume request catalogs and finish request state

- **runtime:** Keep deferred catalogs active until consumed

- **daemon:** Serialize knowledge invokes per session

- **daemon:** End the session when an invoke cannot be answered

- **daemon:** Refuse buffered invokes after the session closes

- **m25-wp2:** Enforce frame Mind scope and typed facade contract

- **m25-wp2:** Check container path before layers

- **m25-wp2:** Open authenticated binding clients and enforce conformance in CI

- **m25-wp2:** Activate the tenant on the authenticated binding open

- **knowledge:** Satisfy scoped boundary and Node review

- **release:** Keep npm lockfile versions in lockstep

- **m25-wp2:** Close runtime QC wave 1

- **m25-wp2:** Type frame bodies as produced and prove native refusals carry no value

- **m25-wp2:** Narrow the packed procedure type and reuse the wire container adapter

- **runtime:** Propagate store failures when verifying Fact anchors

- **runtime:** Admit anchor sources on the trusted frame clock

- **spoke:** Sample the trusted clock per authorization

- **runtime:** Gate Fact shape, whole-document range and overflow ordering

- **spi:** Surface every Memory anchor fault and re-verify at release

- **spi:** Keep legacy Fact anchors shape-valid and provable

- **spi:** Refuse a release whose selected Memory proof is lost

- **spi:** Prove the emitted Memory tuples at release

- **spi:** Document the packed Memory release proof

- **spi:** Re-ask the Fact verifier before releasing a frame

- **runtime:** Store source documents in a canonical byte-exact envelope

- **runtime:** Refuse noncanonical envelope length fields

- **runtime:** Cut ingest chunks at each newline and refuse duplicate sources

- **runtime:** Write the facade example's carrier through knowledge_put_carrier

- **runtime:** Close the s01 plan-QC warnings on source import and the run journal

- **runtime:** Stream the canonical document digest and qualify the recovery replay

- **runtime:** Anchor extractor claims in document-absolute bytes and refuse null replacements

- **runtime:** Recover ingest from recorded checkpoints and receipts

- **runtime:** Record reviewer absence faithfully and settle staged reviews on resume

- **runtime:** Correct the source-import quickstart, resume docs and proof

- **runtime:** Close the s02 plan-QC warning window

- **consumer-mvp:** Create the quickstart Mind in the authority store and fold fallback digests

- **consumer-mvp:** Assert journal statement ranges and narrow the test-only digest helper

- **consumer-mvp:** Validate ingest run ids and make the digest reference independent

- **runtime:** Keep the staged settlement decision through an uncertain resume

- **runtime:** Classify replay failures and honour failed retries

- **runtime:** Scope the ingest guard by requester and cap concurrency

- **runtime:** Answer a fenced ensure and keep retained receipts uncertain

- **runtime:** Narrow the facade freeze claim and prove own-grants-only listing

- **runtime:** Gate deletes on unsettled intents and CAS the journal publisher

- **runtime:** Decide adoption revisions only after the live grant

- **knowledge:** Make written documents searchable and page the list's rows

- **knowledge:** Escape container headings in the source envelope

- **knowledge:** Escape list-container headings in the source envelope

- **consumer-mvp-s04:** Prove the documented knowledge step end to end

- **consumer-mvp-s04:** Make quickstart step 10 follow step 8

- **consumer-mvp-s04:** Disclose only the admitted set and bind live grants

- **consumer-mvp-s04:** Document facade refusal collapse and withheld omission

- **consumer-mvp-s04:** Admit write_document and knowledge_entry_page at the boundary

- **consumer-mvp-s04:** Verify envelope tails, document the page scan, state adopt equality

- **consumer-mvp-s04:** Escape thematic breaks and encode the batch once

- **consumer-mvp-s04:** Bind the caller viewpoint on the knowledge list and page

- **consumer-mvp-s05:** Export the lens surface and map malformed workflow input

- **consumer-mvp-s05:** Key absorb receipts by the rendered capture body

- **consumer-mvp-s05:** Close PR 146 boundary allowlist and provider findings

- **runtime:** Pin one version per source and report recorded provenance

- **runtime:** Finalize a terminal run from its journal without providers

- **runtime:** Classify candidate-read refusals by their typed answer

- **consumer-mvp-s05:** Isolate the open-failure seam and derive batch declarations

- **sqlite:** Classify before enabling WAL so a refusal touches no bytes

- **sqlite:** Classify tenant authorities before WAL and harden migration proof

- **sqlite:** Serialize open and keep a refused store's bytes

- **sqlite:** Run each open on a startup worker

- **sqlite:** Settle a cancelled open and split checksum from gap recovery

- **sqlite:** Ack ownership before the open releases the lock

- **sqlite:** Harden the open path and the surface fixture

- **sqlite:** Refuse user tables under an empty migration table

- **spi,runtime:** One execution composition per call

- **knowledge,spoke,runtime:** Keep fences alive and offload every Git job

- **spi,sqlite,spoke,runtime:** Let the worker own and complete its fence

- **spi,sqlite,spoke,runtime:** Serialize tenant opens and complete fences on the host

- **spoke:** Publish tenant stores and completions atomically

- **spi,sqlite,spoke,runtime,daemon:** Hand rejected fences to the host and serve one composition

- **spoke:** Keep a tenant open's terminal answer and provisional claim

- **spoke:** Run publication unwind on the host executor

- **spoke:** Make replay refusals exact and open refusals sticky

- **knowledge,spoke:** Own attempts until install and split release cleanup

- **spoke:** Run the SQL boundary's Git reads on a separate cleanup seam

- **spoke,knowledge:** Run publication cleanup on one exclusion-holding worker

- **frame,spoke:** Offload frame heads and compile work, key the cache seam by root

- **spi,spoke,runtime,knowledge:** Own cleanup by drop and share one writer exclusion

- **spi,spoke,runtime,knowledge:** Own attempt and settlement guards, bound background acquisition

- **spoke:** Keep stage and replay writes under their surviving owner

- **spoke:** Keep the stage witness and decided I2 in their surviving owner

- **spoke:** Register the publication discard and prove the mint-ready window

- **spoke:** Gate the post-commit I2 on the fence commit and bound the release scan once

- **spoke,runtime:** Settle the publication a release window proves

- **runtime,spi,daemon:** Make one execution ownership explicit

- **spoke,knowledge:** Route release SQL by capability and exclude every mint path

- **spoke:** Run the dependency check on the worker that owns the exclusion

- **spoke:** Run the inline composition's publication cleanup on the caller runtime

- **spoke,spi,sqlite:** Release a refused publication's claims and own fence completion

- **runtime,spoke,sqlite,spi:** Complete the publication fence on the host's executor

- **spoke,sqlite,spi:** Queue a refused fence's rollback and keep the publication on the worker

- **daemon,sqlite,spi,runtime:** Install the daemon's completion executor and observe fence rollbacks

- **spoke:** Settle an inline host's refused publication on its own runtime

- **spoke,spi:** Settle a refused publication on an inline host's own runtime

- **spoke,spi:** Settle a refused publication on an inline host's own runtime

- **spoke:** Classify cleanup join failures

- **sqlite:** Keep connection acquisition and close off the polling thread

- **mindcore-sqlite:** Keep the close request and bound waker registration

- **mindcore-sqlite:** Expose quarantine and prove observed rollback

- **spoke:** Classify cleanup join failures

- **spoke:** Classify unwind join failures

- **spoke:** Classify cleanup join failures and clarify ownership

- **parity:** Require serving for the binding seeder

- **spoke:** Assert the host blocking refusal contract

- **spoke:** Bound the publication fence by its deadline and own the receipt

- **q02:** Observe the owned helper transactions and keep the lease's busy policy

- **q02:** Unwind a refused dependency observation and start the window after it

- **spoke:** Release the re-anchor lease and classify connection refusals

- **q02:** Record the transaction before BEGIN can be cancelled

- **q02:** Close the connection on an unobserved BEGIN instead of waiting on the worker

- **q02:** Quarantine a lease that cannot prove its BEGIN

- **q02:** Count BEGIN suspensions, not an assumed worker handoff

- **q02:** Release the staging lease before the settlement leg acquires it

- **spoke:** Close the remaining fixture lease and guard gaps

- **q02:** Take the stage and metadata leases in the frame, not inside the job

- **q02:** Start a fence's window when its job runs, not when the lease is taken

- **q02:** Charge the lease's acquisition to the fence window it precedes

- **q02:** Prove the post-acquire deadline refusal and restore exact wording

- **q02:** Release the hidden-read lease before the payload is rewritten

- **q02:** Scope the retired-term guard and pin the absolute deadline

- **q02:** Refuse unprovable begins across entries and keep SQLx sends off the dropping thread

- **q02:** Own the staged publication lease and guard every mind transaction

- **daemon:** Consume the owned connection seam

- **q02:** Run the retained addon on the owned connection

- **q02:** Keep the addon's pool-timeout refusal text on acquisition

- **runtime:** End owned-lease transactions through TransactionGuard

- **daemon:** Drop the global close-state guard at the join boundary

- **daemon-tests:** Open the outside writer on one connection, not a pool

- **q02:** Drive spoke transactions through the owned-connection guard

- **q02:** Drive remaining served transactions through the owned-connection guard

- **q02:** Drive sqlite knowledge and mind transactions through the owned guard

- **q02:** Remove production Tokio from the runtime and spoke crates

- **q02:** Restore parallel role calls and wake-capable default deadlines

- **q02:** Route role calls through host completion and harden deadline wakes

- **q02:** Carry the phase cancellation into host-submitted role calls

- **q02:** Serialize role-call cancellation with provider poll admission

- **q02:** Release an admitted poll when the provider panics

- **q02:** Key post-commit work on the fence's observed terminal

- **spi:** Stop a dropped default deadline from leaving its sleeper parked

- **q02:** Keep a timed-out admission alive and drop cancelled gate waiters

- **q02:** Drive inline-host admissions off the caller's thread

- **q02:** Run every serving admission on a runtime-neutral worker

- **runtime:** Scope ingest execution guards per Mind

- **sqlite:** Settle ownership after the native close

- **sqlite:** Keep the ownership seams on their own thread

- **sqlite:** Identify one store file by inode, not by name

- **runtime:** Answer admission worker failures and clamp the deliberation budget

- **spoke:** Load rules on short leases, not one across the store

- **spoke:** Snapshot rules in one transaction and revalidate what is answered

- **spoke:** Compare the whole admitted section group, not a rule whitelist

- **spoke:** Park the stale-replay metadata test off its own runtime thread

- **sqlite:** Drop needless borrows in the gated terminal seam

- **ci:** Keep decoded audit records single-line ([#174](https://github.com/42ch-dev/mindcore/issues/174))

- **nshm:** Keep serving and mixed feature graphs compiling

- **nshm:** Own the authority before the tenant and close it completely

- **nshm:** Restore defaulted deliberation ports and tokenize imports

- **nshm:** Judge the authority leaf by the storage's own rules

- **nshm:** Scan template interpolations and real from declarations

- **ci:** Verify the pinned Native Shell archive instead of curling an installer

- **nshm:** Release the authority claim a disposed client held

- **nshm:** Keep client state when close fails

- **ci, runtime:** Classify an invalid tenant as input and run nshm offline

- **nshm:** Fold the recall pin without packing or hydrating a page

- **nshm:** Bound Memory pages at 100 and seek every knowledge page

- **nshm:** Make release retention budget-aware before hydration

- **nshm:** Resolve document receipts through the retained port

- **runtime:** Admit live grants before every receipt lookup

- **runtime:** Admit receipt lookups under the capability their write used

- **nshm:** Project receipt-bound answers and bind the host adoption route

- **runtime:** Admit subject-scoped memory receipts under their stored subject

- **runtime:** Return memory write receipts from the write transaction

- **runtime:** Remove needless adoption digest match

- **nshm:** Validate every keyed write and report the gate replay flag

- **nshm:** Attribute the gate replay flag and admit before the adopt key

- **nshm:** Admit adopt before its key and keep Node keys structured

- **node:** Return a coded refusal for a missing review key

- **node:** Match the binding key refusal payload

- **node:** Restore the canonical key refusal payload

- **mind:** Gate the profile write on freeze and its bound subject

- **ingest:** Keep the whole access window and tighten its reply bounds

- **ingest:** Carry the receipt date and close the settlement seam

- **ingest:** Bound the receipt date and restore settlement coverage

- **ingest:** Refuse oversized quotes and prove rejection with a fresh identity

- **ingest:** Keep an unfinished run listed and reject a half corrupt checkpoint

- **ingest:** Prioritize the named methodology's unfinished run in the listing

- **spoke:** Fill the lost source path from the declared anchor

- **spoke:** Write the declared path with the receipt

- **sqlite:** Refuse an import whose I2 metadata row is not durable

- **spoke:** Settle a batch's declared paths with its receipt

- **ingest:** Settle abandoned perspective runs offline and bound listing aggregates

- **spoke:** Register the approved Mind profile write declarations

- **lint:** Drop explicit auto-deref in the source recovery delta

- **ingest:** Split the perspective module and align prompts with validators

- **spoke:** Restore a released claim from its publication proof

- **ingest:** Project the repaired source import through its nested result

- **sqlite:** Name the whole row in the settled-fact cursor

- **ingest:** Close the judgment reviewer role and its staged boundary

- **ingest:** Describe the reviewer's revise content object in the prompt

- **source:** Settle the declared path in release and count overlapping quotes

- **ingest:** Answer the documents reviewer with its decision schema

- **ingest:** Gate the settled analysis bit on document visibility

- **ingest:** Refuse unenforceable policies and verify the chunk journal

- **ingest:** Fail closed on a sourceless journal row and lock policy drift

- **ingest:** Authorize the source identity batch before its empty answer

- **ingest:** Cite visible evidence and render each fact's own document date

- **ingest:** State the judgment evidence contract for repeats and empty batches

- **ingest:** Search occurrences with the optimized finder and tighten the date contract

- **source:** Bound the declared display path and its typed declaration

- **ingest:** Align the merged policy callers and refuse corrupt status rows

- **ingest:** Fail closed on a malformed marked perspective judgment

- **ingest:** Resolve the driver merge on the marked judgment projection

- **ingest:** Keep adjacent lines in one fresh production window

- **ingest:** Filter the driver's evidence collection to perspective judgments

- **ingest:** Replay admitted runs under their recorded partition

- **ingest:** Keep contribution identity exact and drop the dead review reason

- **nshm:** Read the cell's own summary and the profile subject

- **sqlite:** Refuse half-journaled ingest checkpoints

- **runtime:** Refuse settlement policies the perspective driver cannot enforce

- **viewer:** Validate declared display paths before side effects

- **runtime:** Separate settlement refusals and resume interrupted chunks

- **ingest:** Scope judgment batches to their caller and bound

- **viewer-production:** Recover settlement evidence and receipt dates from durable store facts

- **ingest:** Keep unservable replay rows' own refusal

- **ingest:** Keep a tombstoned contribution's committed id

- **ingest:** Read the store tombstone marker for a non-admin writer

- **ingest:** Retain receipt dates for reselected evidence

- **runtime:** Mark invalid access replies uncertain until retried

- **sqlite:** Preserve cognition prefixes across JSON number round trips

- **sqlite:** Apply source disclosure to committed document counts

- **sqlite:** Replay exact chunk checkpoints without writing

- **runtime:** Distinguish committed imports from path read failures

- **viewer:** Harden the process boundary probe

- **viewer:** Stop folder races from stalling or lying

- **viewer:** Separate the headless probe from the intake entry

- **ingest:** Keep an unfinished run listed and reject a half corrupt checkpoint

- **ingest:** Prioritize the named methodology's unfinished run in the listing

- **ingest:** Settle abandoned perspective runs offline and bound listing aggregates

- **ci:** Give lint and tests distinct Rust cache namespaces and cache the nshm build

- **ci:** Cache the nshm fixture target instead of unused nsh home directories

- **ci:** Key the caches on the merged tree, sqlx migrations and the rustc identity

- **ci:** Bound the nshm fallback to the sqlx inputs and drop incremental artefacts

- **ci:** Keep an empty second nextest slice green

- **nshm:** Project evidence only from live settlement anchors

- **nshm:** Resolve a cognition citation set in one read per family

- **viewer:** Register the folder source module and state the ZIP ceilings

- **nshm:** Use the serializer function directly

- **viewer:** Check ZIP duplicates before selection

- **viewer:** Align folder source and fixture contracts

- **viewer:** Correlate role attempts and harden host controls

- **viewer:** Make the no-overlay model control read-only

- **viewer:** Raise the cold build budget in the loopback fixture

- **viewer:** Reject empty annotation spans before matching quotes

- **viewer:** Flag previews truncated by the document limit

- **viewer:** Keep the intake entry separate from the native probe

- **viewer:** Preserve the initial handshake and isolate each request

- **viewer-fixture:** Name the duplicated current judgment by its runtime ids

- **viewer:** Reject a repeated current judgment and read the drive colon by byte

- **viewer:** Bound and cache the loopback fixture runs

- **viewer:** Fail the missing stage when the agent dir is not the stage

- **viewer:** Isolate and supervise the registered loopback proof

- **viewer:** Check NULL_PROMPT at the Native Shell inheritance boundary

- **viewer:** Make the ZIP acceptance fixture declare UTF-8 names and deflate

- **viewer:** Charge a folder's bytes when they are read

- **viewer:** Keep RPC frame waits compatible with ES2023

- **viewer:** Bind approval to reviewed inputs and protect run recovery

- **viewer:** Bound ZIP preview work and verify member headers

- **viewer:** Disclose prior facts, judgments and evidence at consent

- **viewer:** Reject foreign turns and require fresh consent on verified drift

- **viewer:** Request new consent on verified destination changes

- **viewer:** Apply reply schema minimum only to numeric values

- **nshm:** Project evidence only from live settlement anchors

- **viewer:** Preserve the initial handshake and isolate each request

- **viewer:** Verify approved source bytes and refuse oversized notes

- **viewer:** Preserve rustup under synthetic HOME

- **viewer:** Honor explicit RUSTUP_HOME

- **viewer:** Clear inherited lint and ZIP comment defects

- **viewer:** Preserve analysis boundaries and settlement evidence

- **viewer:** Bound pending frame bytes and split CI caches

- **viewer:** Check ZIP duplicates before selection

- **viewer:** Close remaining intake fixture defects

- **viewer:** Use own properties and require passing preview tests

- **ci:** Harden Viewer fixture and tooling paths

- **viewer:** Account for corrupt ZIP member attempts

- **viewer:** Complete ZIP selection contract

- **nshm:** Use the serializer function directly

- **nshm:** Repair native review contracts and oracle CI

- **viewer:** Stop fixture self-spawn and reserve ZIP dedupe keys only for admitted names

- **viewer:** Reserve folded ZIP identity only after select and require cargo passed counts

- **viewer:** Reserve ZIP folded identity after selection

- **viewer:** Enforce additionalProperties without properties

- **viewer:** Balance nested TSX type parameters in import boundary

- **viewer:** Parse TSX boundary with Bun.Transpiler

- **viewer:** Close remaining #218 defects from reviewed s16 fixes

- **viewer:** Resolve final correctness findings

- **viewer:** Satisfy clippy contains lint

- **viewer:** Stack run bar on narrow windows

- **viewer:** Wrap narrow run status text

- Adapt to NSH v0.10.0 ([#239](https://github.com/42ch-dev/mindcore/issues/239))

- **spi:** Remove unnecessary as_slice in frame.rs clippy ([#251](https://github.com/42ch-dev/mindcore/issues/251))

- **ci:** Gate deliberation tests off shard-2

- **ci:** Close PR #252 inspector round-2 findings

- **release:** Wire mindcore-nshm into release workflow

- **release:** Add mindcore-nshm LICENSE and refresh parity comments

- **nshm:** Align parity journal root and three-way docs

- **runtime:** Suppress default features on self test dev-dependency

- **nshm:** Select spoke runtime feature explicitly

- **spi,ci:** Enable runtime knowledge feature for spi tests and fail closed on cargo tree errors

- **runtime:** Gate spoke-dependent tests and example behind required-features

- **runtime:** Declare knowledge required-features on knowledge-only test targets

- **runtime:** Gate deliberation-only tests and lock cargo tree in CI

- **release:** Infer prereleases, allow advancing same-core, and sync nsh pins

- **release:** Fail-close core probe, reject padded SemVer, and stage folder-source manifest

- **sqlite:** Address QC consolidated findings for multiprocess rw

- **sqlite:** Satisfy clippy::err_expect in promote_in_place test

- **sqlite,daemon,nshm,runtime:** Eliminate double-opens and close tenant connections on teardown

- **sqlite,runtime,nshm:** Resolve L2 dual QC findings (QC2-01..07, QC1-01/03/04)

- **runtime:** Delegate ReadOnlyDocumentAdapter::lineage to ReadOnlyStore

- **sqlite,runtime,nshm:** Address round-2 review findings and typed open/access mode enums

- **runtime,nshm:** Offload ReadOnlyDocumentAdapter reads and gate writes on writer_ready

### Internal

- **m25:** Trigger final main-base stack verification

- Synchronize s05 for final CodeQL wave

- Synchronize s06 for final CodeQL wave

- Run only the static SemVer rules on the CI path ([#148](https://github.com/42ch-dev/mindcore/issues/148))

- **deps:** Bump syn from 2.0.119 to 3.0.10 ([#153](https://github.com/42ch-dev/mindcore/issues/153))

- **deps:** Bump blake3 from 1.8.8 to 1.8.9 ([#152](https://github.com/42ch-dev/mindcore/issues/152))

- **deps:** Bump serde_jcs from 0.3.0 to 0.4.0 ([#151](https://github.com/42ch-dev/mindcore/issues/151))

- **deps:** Bump taiki-e/install-action from 2.90.11 to 2.90.14 ([#150](https://github.com/42ch-dev/mindcore/issues/150))

- **deps:** Bump actions/setup-node from 7.1.0 to 7.2.0 ([#149](https://github.com/42ch-dev/mindcore/issues/149))

- **deps:** Bump sha2 from 0.10.9 to 0.11.1 ([#154](https://github.com/42ch-dev/mindcore/issues/154))

- Gate heavy CI and CodeQL on a proven pure-doc classifier

- Supervise workspace tests and upload hang diagnostics

- Add bounded test supervisor with hang diagnostics

- Sanitize all supervisor output and harden termination

- Drain and capture supervisor output at stream end

- Mask quoted tokens and attempt every cargo/test backtrace

- Drop trailing whitespace in supervisor test

- End the supervisor drain on the reader's own end-of-stream marker

- Judge pull requests with the base commit's docs-only classifier

- Classify in the workflow while the base has no gate

- Mask quoted multiword credential values whole

- Keep escaped quotes inside a quoted credential value masked

- Treat Markdown as documentation only in documentation trees

- State that corpus lints Markdown and its skip is deliberate

- Mask URL userinfo up to the last @ and quoted values with any content

- Match a root README without reaching nested paths

- Run the corpus lint on documentation-only pull requests

- Match prefixed and suffixed credential labels

- Drop trailing whitespace in the label assertion

- Run once per head on PR, main push and merge queue ([#172](https://github.com/42ch-dev/mindcore/issues/172))

- Isolate PR tests with nextest and affected-package selection ([#173](https://github.com/42ch-dev/mindcore/issues/173))

- **viewer:** Provision Bun for responder tests

- **viewer:** Remove superseded import matcher

- Run main tests with nextest shards

- Close main nextest workflow gaps

- Pin every workspace fallback

- Scope fallback assertions to their steps

- Lean the test build profile

- Describe the lean test cache accurately

- Omit object debug data from test builds

- **viewer:** Provision Rust and Bun in tooling lane

- **deps:** Bump taiki-e/install-action from 2.90.14 to 2.91.1

- **deps:** Bump actions/upload-artifact from 6.0.0 to 7.0.2

- **deps:** Bump chrono from 0.4.45 to 0.4.46

- **deps:** Bump napi from 3.16.3 to 3.17.0

- **deps:** Bump serde_json from 1.0.154 to 1.0.157

- **deps:** Bump serde from 1.0.229 to 1.0.230

- **deps:** Bump napi-derive from 3.7.2 to 3.8.0

- **knowledge:** Drop untracked QA review labels from comments ([#241](https://github.com/42ch-dev/mindcore/issues/241))

- **deps:** Bump serde_jcs from 0.4.0 to 1.0.0 ([#243](https://github.com/42ch-dev/mindcore/issues/243))

- **deps:** Bump github/codeql-action/analyze from 4.39.6 to 4.39.7 ([#244](https://github.com/42ch-dev/mindcore/issues/244))

- **deps:** Bump github/codeql-action/init from 4.39.6 to 4.39.7 ([#245](https://github.com/42ch-dev/mindcore/issues/245))

- **deps:** Bump tokio from 1.54.1 to 1.54.2 ([#246](https://github.com/42ch-dev/mindcore/issues/246))

- **deps:** Bump tracing from 0.1.44 to 0.1.45 ([#249](https://github.com/42ch-dev/mindcore/issues/249))

- **deps:** Bump taiki-e/install-action from 2.91.1 to 2.91.5 ([#248](https://github.com/42ch-dev/mindcore/issues/248))

- **deps:** Bump sha2 from 0.11.1 to 0.11.3 ([#247](https://github.com/42ch-dev/mindcore/issues/247))

- **nshm:** Migrate parity and release tooling to seven public crates

- **nshm:** Retire the Node addon and its workspace references

- **nshm:** Drop binding references from release workflows

- Lint and test mindcore-nshm with deliberation feature

- **mind-viewer:** Clear post-PR-250 cleanup residuals ([#253](https://github.com/42ch-dev/mindcore/issues/253))

- **mind-viewer:** Upgrade agents-hub-nshm to 0.3.0 ([#258](https://github.com/42ch-dev/mindcore/issues/258))

- **ci:** Adapt fmt and semver tooling for merged runtime

- Add mindcore-runtime feature-matrix gate

- Guard knowledge-only test target compilation in feature matrix check

## [0.2.0-alpha.1] - 2026-12-05

- **Breaking — dependencies:** the SPOKE cohort moves from 0.19.1 to the `0.20` line (`>=0.20.0,
  <0.21.0`, locked at 0.20.0): `spoke-schemas` and `spoke-operations` in `[workspace.dependencies]`
  and `spoke-connect` for the SQLite tests. Under the pre-1.0 rule the SPOKE minor bump makes this a
  Mindcore minor. Decision: `ADR 2026-12-05 SPOKE 0.20 serving cohort`.

- **`mindcore-spoke` / `mindcore-sqlite`:** `HistoryPort` implements the 0.20-required
  `list_history_revisions` and `diff_history_revisions` behind the existing `KNOWLEDGE_READ` grant.
  The list pages an entry's retained revisions ascending from `history_floor_revision` to the live
  revision with a cursor bound to the scope, entity and limit; the diff is a JSON patch (RFC 6902
  `add`/`remove`/`replace` with RFC 8785 key order) between two retained revisions, and equal
  endpoints answer an empty patch. A revision below the floor answers `HISTORY_TRUNCATED`, a
  missing or hidden entry answers the same `NOT_FOUND` as replay, and a backwards range answers
  `INVALID_INPUT`. No new table: both read the existing revision chain. A `HistoryPort`
  implementor outside this workspace must add the two methods.

- **`mindcore-sqlite`: history replay preserves stored bytes.** A replayed snapshot is the stored
  JSON with the requested revision substituted: `created_at` / `updated_at` spellings and the
  presence of `modules` are no longer normalised. A dedicated cognition append advances the payload
  as raw JSON, so replaying a revision earlier than the append reproduces what was stored. The new
  append-only migration `0020_cognition_append_prior_shape.sql` widens
  `cognition_records.append_prior_shape` to `(0,1,2,3)`; shape `3` records that `modules` was
  present without a cognition module before the append (it may be empty or contain other
  namespace members), where shape `1` records that it was absent. A database that
  applied `0020` is refused by 0.1.0, so keep a pre-upgrade copy to roll back.

- **`mindcore-base`:** `SourceAnchor` admits the optional 0.20 members `source_snapshot`
  (`revision` required, `system` optional) and `span_digest` (`algorithm: "sha256"`, 64 lowercase
  hex). Malformed shapes and unknown keys are still refused, and anchors stored without the
  members read and re-encode unchanged. Cognition projection and `validate_mind_state` take the
  0.20 lineage record and slot-inventory signatures; stored cognition records without lineage
  members are unchanged on the wire.

- **`mindcore-runtime` / `mindcore-daemon`:** the 0.20 Connect responder requires an
  `assemble_view_policy`. The daemon passes the product policy (`LastCommitted`, the one
  `read_cognition` already uses) through the new `mindcore_runtime::assemble_view_policy()`. The
  host still composes no baseline face, so served `assemble` is refused before the policy is
  consulted; no new capability is advertised.

### Added

- Add the Mind registry with create, list and get ([#54](https://github.com/42ch-dev/mindcore/issues/54))

- **serving:** Admit a Mind before every existence check, and list only Minds

- **serving:** Route memory requests through the Mind's registry row

- **serving:** Serve a Mind's judgment over read_cognition

- **spoke:** Serve memory.spaces.create over the library's create

- **spoke:** Answer the admitted Mind's collection beside its carrier

- **sqlite:** Resolve the served knowledge route per call

- **runtime:** Serve knowledge from the composed per-Mind face

- **runtime:** Restore the durable prune dedup store per Mind

- **spoke:** Guard the served history port on the knowledge grant

- **runtime:** Compose the per-Mind history face

- **runtime:** Restore the single-transaction adoption copy per Mind

- **runtime:** Compose the per-Mind adoption face

- **daemon:** Add the sidecar daemon crate, config and store lock

- **daemon:** Add the Unix-socket transport with length-prefixed framing

- **daemon:** Assemble the surface, accept sessions and drain

- **binding:** A napi-rs addon over the facade's client operations

- **binding:** The MindView knowledge, memory and cognition exports

- **binding:** The Node package, the loader and its test

- **binding:** Classify path faults by their real owner, and give the client a teardown

- **spi:** Declare the Knowledge seam contract

- **spi:** Add the in-memory and read-only Knowledge providers

- **knowledge:** Split Section digest into span_digest and fingerprint

- **knowledge:** Materialise grammar spec and fixture corpus

- **knowledge:** Add the deterministic canonical compiler

- **knowledge:** Add the write-gate lineage validator and classifier

- **knowledge:** Carry id and path spans on the compiled DTOs

- **knowledge:** Tombstone validation, inbound classification, linear indexing

- **knowledge:** Bare-git store skeleton, ref layout and single-ref CAS

- **knowledge:** Attempt lifecycle, staging and single-document publication

- **knowledge:** Batch decision point, per-target outcomes and the decided-attempt guard

- **knowledge:** Settlement, replay and the retained settled record

- **knowledge:** Head enumeration, and close I-000192 against the real store

- **sqlite:** Write entry schema, tenant authorities and statement layer

- **spoke:** Own the write intent lifecycle

- **knowledge:** Carry write attribution on candidate commits

- **spoke:** Decide write receipts from durable evidence

- **knowledge:** Declare, check and record write dependencies

- **knowledge:** Sweep expired intents and settle decided batches

- **spoke:** Activation seeds legacy claims and gates document writes

- **sqlite:** Select a tenant's authority before any knowledge statement

- **runtime:** Derive the tenant from the principal and mint a session per connection

- **daemon:** Configure a peer's tenant and serve per-connection sessions

- **daemon:** Adopt store_path as the authority root directory

- **knowledge:** Open a genuinely read-only store view for export

- **spoke:** The export writes document.md and manifest.json

- **daemon:** The export subcommand

- **spoke:** Drive the knowledge write gate through seven steps

- **spoke:** Route a by-id read from the claim row

- **spoke:** Serve a routed document and repair its claim

- **spoke:** The wire write split routes every put to gate, legacy, or a named refusal

- **sqlite:** The legacy path refuses an unlabelled create under the reserved prefix

- **sqlite:** The legacy guard judges occupancy by the row's own claim, after disclosure

- **daemon:** The start activates every tenant before it binds and sweeps inside the pools

- **eval:** Add the corpus builder and shared manifest module

- **eval:** Add the question validator and wire the eval tests into CI

- **sqlite:** Add projection schema and statement layer

- **knowledge:** Classify projection cursors against the head

- **spoke:** Catch up the projection over the first-parent chain

- **spoke:** Rebuild a document at its cursor when its compiler stamp differs

- **spoke:** Adopt a collection's unprojected heads on the next enumeration

- **spoke:** Project what a served read names and what a search ranks

- **spoke:** Rebuild the projection by name and replay every head

- **knowledge-projection:** Derived views tables, join key and statement layer

- **knowledge-projection:** Compute finding evidence from anchors and lineage

- **knowledge-projection:** Derive the container view from path and visible children

- **knowledge-projection:** Key the container cache on the visible set, the privileges and the compiler

- **knowledge-projection:** Index inbound lineage and refresh successors on a target advance

- **knowledge:** Revocation, supersession and the Fact anchor refusal

- **kernel:** Add retrieval channel, per-document cap and narrow rule reader

- **binding:** Route the Mind carrier through a dedicated update seam

- **spi:** Add frame assembly seam and pure scoring

- Admit frame requests before fail-closed assembly

- Compose tenant frame storage and retrieval

- **frame:** Add published rule head fence

- **frame:** Define memory evidence contract

- **frame:** Bind authenticated tenant composition

- **frame:** Generate tenant-scoped content admission

- **frame:** Bind assembly to authenticated sessions

- **frame:** Bind admission and pack reserved rules

- **frame:** Add replay and optimistic release checks

- **reference:** Add frame renderer and host probe

- **knowledge:** Define admitted layered read contract

- **batch:** Add the batch identity, receipt and the Facts journal

- **batch:** Add the document and Memory batch entries

- **memory:** Stage n candidates in one capture

- **batch:** Append Cognition records in declared order

- **frame:** M20 soft procedure slot beside the hard part

- **spi:** Add the routing envelope, short-ID codec and decision validator

- **batch:** Deliver the explicit sequential fallback, degrade contract and coverage metric

- **knowledge:** Serve the admitted layered read with release revalidation

- **frame:** Refuse a frame whose knowledge grant moved before release

- **knowledge:** Bound the layer answers and the ranking input to the admitted set

- **spi:** Serve route_recall over the frame substrate behind an optional router

- **spi:** Deliver the routed pack's host-group selections

- **reference:** Render routed packs and choose the host read path

- **knowledge:** Serve the cold history path for documents

- **knowledge:** Review drift findings and re-anchor through the boundary

- **knowledge:** The official transaction-capable scoped put

- **knowledge:** Admit the document's metadata row under a published claim

- **knowledge:** Give the document metadata row one production writer

- **knowledge:** Ensure the metadata row from the publish that earns it

- **knowledge:** Backfill the metadata row from the sweeper pass

- **daemon:** Log the sweep's metadata counts

- **knowledge:** Serve the mindcore extension carriers over SPOKE

- **knowledge:** Carry the receipt, delete, history and frame tools over SPOKE

- **history:** Serve SPOKE 0.20 revision list and diff

- **release:** Add the prerelease bump an agent cut needs

- **release:** Cut same-core prereleases from the New release action

### Changed

- **facade:** Observed-state B5 evidence, exclusive temp creation, complete host durability

- **facade:** The cancel regression proves the invariant directly and has teeth

- Apply cargo fmt; specs: facade change obligations

- **serving:** Remove the three un-routed faces

- **serving:** Pin the admin grant view and move its cursor marker

- **serving:** Format the tests this branch added

- Format pre-existing drift outside this branch's files

- **spoke:** Prove memory.spaces.create on the adapter and the signed loopback

- **spoke:** Scope the receipt attribution and snapshot the repeat's Mind

- **spoke:** Refuse a put split across two grants

- **spoke:** Carry the walk's path in segments and snapshot the grant row

- **spoke:** Hold the absence walk to a per-answer receipt expectation

- **spoke:** Stop formatting guarded values into assertion messages

- **runtime:** Prove the forged caller on each wire path and the gate order raw

- **runtime:** Prove the per-Mind signed history loopback

- **runtime:** Pin the missing-registry branch and the grant-before-registry order

- **runtime:** Prove the signed adoption loopback over the composed face

- **runtime:** Compare whole rows and the knowledge face's own refusals

- **runtime:** Await the history surface helper in the layer 3 prune-fault test

- **daemon:** Nest the config keys the contract table names

- **daemon:** Finish the lock-name and cross-directory assertions

- **daemon:** Clean up a failed start explicitly and merge its error

- **daemon:** Drive a real socket, SIGTERM and the second-instance refusal

- **daemon:** Name the tokio time feature the connect poll uses

- **daemon:** Bound every child-exit wait so a stuck drain fails the test

- **daemon:** State the refused socket's identity instead of relying on inode reuse

- **binding:** Drop the client teardown; follow a symlinked store path; refuse an empty journalDir

- **binding:** Provision the capture's subject before the racing batch

- **base:** One grant-expiry predicate for every caller

- **spoke:** One requirement constructor per coverage semantic

- **runtime:** One base scope for the served faces

- **spi:** Prove the duplicate-credential check precedes the lineage write

- **mindcore-spi:** Added the knowledge seam contract suite

- **mindcore-spi:** Make the four open assertions fire on a violating provider

- **spi:** Cover the strict duplicate-target identity set

- **spi:** Probe two live credentials of one target under strict atomicity

- **spi:** Run cargo fmt over the contract suite

- **knowledge:** Pin independent regression evidence for move validation

- **knowledge:** Correct the run-collapse counter-value and record the digest table

- **knowledge:** Use assert! for the capture-proof addition check

- **knowledge:** Extend indexed-once membership discipline everywhere

- **knowledge:** Index the remaining validation lookups, pin the tombstone split

- **knowledge:** Satisfy clippy needless-lifetimes and manual-map lints

- **knowledge:** Make the tombstone refusal fixture discriminating

- **knowledge:** Add a differential oracle for the definition scan

- **knowledge:** Pin attribute token spans across a shared setext line

- **knowledge:** Pin the setext pair on bare text, not ATX markers

- **knowledge:** Make the setext pair share one physical LF line

- **knowledge:** Force the revocation and create-CAS races; refuse cleanly

- **knowledge:** Race both mutations through two store handles

- **knowledge:** Restore the create-CAS and witness-fault regressions

- **knowledge:** Prove exclusion by arrival and reach the batch tail for the disputed outcomes

- **knowledge:** Make the lineage ordering sound and witness the head by commit

- **knowledge:** Cover the pre-probe window, replay sweep order and real moves

- **knowledge:** Restore the live-attempt guard, let settlement advance the head

- **knowledge:** Run both cost measurements in one test function

- **knowledge:** Put the title-continuation shapes inside the oracle region

- **sqlite:** Gate the pending-registration case to unix

- **sqlite:** Align the statement layer's declaration test with the one-per-document rule

- **sqlite:** Prove a forged tenant is refused and an unbound scope selects nothing

- **runtime:** Prove the tenant clauses at the peer boundary

- **runtime:** Prove a tenant-only Mind prunes on the tenant's authority

- **daemon:** Race the first start at the AlreadyExists window, and drop two weak assertions

- **daemon:** Assert the losing start's own LockHeld, not a second acquire

- **spoke:** A provable head settles the expiry row instead of passing through I3

- **spoke,runtime:** Every §3.3 row has a fixture and the peer path reaches the split

- **spoke,runtime:** The responder replay, adoption destination and cross-Mind reuse are pinned

- **spoke,runtime:** The wire exact retry answers the settled receipt; a re-fenced retry conflicts

- **runtime:** Pin the three responder shapes of the wire put and its recovery paths

- **runtime:** Pin the mismatch branch of the responder's stale-base refusal over a served row

- **runtime:** The served retry answers the responder's occupied refusal; the stale fence conflicts at the typed port

- **daemon:** The ordering test runs on one thread and the park refuses an unarmed root

- **daemon:** The stopped pass leaves the seeded intent to the next one

- **gate:** Drive the real losing I1' install instead of injecting it

- **eval:** Add the 40-question pilot set

- **spoke:** Pin the adoption seam's empty, failing and refusing branches

- **spoke:** Prove the mismatched port projects into neither database

- **knowledge-projection:** Make the finding kind an exhaustive enum

- **knowledge-projection:** Prove decision survival at the row level

- **knowledge-projection:** Prove the container rebuild after a move and the two boundaries

- **knowledge-projection:** Spell bare refs in the test that needs them

- **sqlite:** Pin the published migration bytes in the upgrade test

- **spoke:** Settle a same-document Supersedes and refresh the real index

- **kernel:** Lock the borrowed VisibleSet lookup with a zero-allocation regression

- **daemon:** Anchor the served entry fixture

- **runtime:** Anchor the loopback deliberation fixture

- **sqlite:** Snapshot revoked_at around the retired put refusal

- Compare verbatim recall result bytes

- Compare masked full recall wire frame

- **frame:** Strengthen head race and boundary coverage

- **boundary:** Cover qualified public functions

- **frame:** Keep replay watermark for revocation

- **knowledge:** Allow admission boundary; complete spec skeleton

- **sqlite:** Expect migration 0009

- **spi:** Split the routing contract into a module tree

- **batch:** Handshake on the sequence's declaration row instead of a sleep

- **batch:** Park the sequence at its post-declaration write behind the authority lock

- **batch:** Hold the write lock before spawning so the guard park is deterministic

- **batch:** Handshake on the execution guard via a read-only test probe

- **batch:** Check the tenant path the authority actually creates

- **knowledge:** Prove the ranked-read regressions interleaved before judging the refusal

- **knowledge:** Re-check the index and rank after the cold reads

- **boundary:** Allow the cold-path admission helper

- **knowledge:** Key the sweep gate by store root and prove the fence boundary

- **knowledge:** Prove the settlement enters only with the fence in hand

- **knowledge:** Poll the settlement on one thread to prove the fence

- **knowledge:** Poll the production sweep pass against the fence

- **knowledge:** Watch the pass reach its fence before polling it

- **knowledge:** Restore the gate-to-sweeper head-at-commit regression

- **knowledge:** Assert the re-anchor receipt's anchor carries a generation

- **knowledge:** One guarded scoped-put boundary, the ordinary put delegates

- **knowledge:** Publish through the production gate in the fence fixture

- **knowledge:** Pin the two refusals that block the same-document proof

- **knowledge:** Re-anchor against the document's own published head

- **knowledge:** Write the fixture's metadata row through its production entry

- **knowledge:** Let the gate's publish seed the review document

- **knowledge:** The fence, the record and the re-citation, with their regressions

- **runtime:** The wire put seats the document's metadata row

- **knowledge:** Ship the re-anchor record as its final schema

- **knowledge:** Keep each review test beside the module it covers

- **sqlite:** Expect the final 0016 migration set

- **spoke:** Rustfmt the 0.20 upgrade surface

- **spoke:** Decode history list checkpoints only when scanned

- **spoke:** Name the history list coverage queue entry

- **spoke:** Expect migration 0020 on both upgrade paths

### Documentation

- Refresh README and release docs for the published crates ([#48](https://github.com/42ch-dev/mindcore/issues/48))

- **adr:** Propose the Mind-centric product form decisions ([#49](https://github.com/42ch-dev/mindcore/issues/49))

- **adr:** Record the owner's second-round decisions on the product form ([#50](https://github.com/42ch-dev/mindcore/issues/50))

- **adr:** State the freeze rule as the code applies it and place a peer's creation in the stages ([#52](https://github.com/42ch-dev/mindcore/issues/52))

- **facade:** Symlink semantics are replacement, and the quickstart snippet runs

- **knowledge:** Capture that a durability chain must not infer durability from existence

- **serving:** Carry the removed faces' guarantees into the Stage 2 handoff

- **serving:** State the Mind as the route input and promote the record

- **serving:** State the per-Mind knowledge contract for a restored face

- **serving:** Resolve adoption's destination through the admitted Mind

- **knowledge:** Record that query_as! ends the row stream on one bad column

- **spoke:** Record create's occupancy signal and the two scope refusals

- **specs:** Scope the routing page's admission invariant to existing Minds

- **knowledge:** Crystallize the caller-in-scope authorization pattern

- State what the served knowledge guard and the create route actually do

- **knowledge:** Link serving-seam.md from this page's own directory

- **specs:** Record the composed per-Mind knowledge face

- **specs:** Correct the routed history port, the no-scope control and the gate order

- **specs:** Name the gates the scope-op order depends on

- **knowledge:** Distinguish admission faults from authorization refusals

- Make every ke-ownership statement match the composed face

- **surface:** Name the same refusal path the spec and code do

- **specs:** Record the composed per-Mind history face

- **specs:** Correct the prune claim order, the dedup key boundary and the admission split

- **history:** Scope the grant check to execution and correct the admission refusal

- **knowledge:** Never answer success before the outcome is durable

- **history:** State release_claim's real callers and when it is skipped

- **specs:** Record the composed per-Mind adoption face

- **specs:** Separate adoption's refusals and name the destination selector

- **specs:** Scope adoption's transaction checks to actual copy execution

- **knowledge:** Recheck shared resources against the whole registry at call time

- **adoption:** State the guard's real condition and the replay's normalization

- **daemon:** Correct main's comment on what the lock covers

- **daemon:** Say the lock sits beside the store

- **daemon:** Correct the hard-link and socket-replacement comments

- **knowledge:** A lock shares the database's lock space; gate a responder that starts on construction

- **knowledge:** Point the lock note at the tests that pin it

- **knowledge:** A native addon needs one failure channel and declarations written against the wire

- **readme:** Lead with the Mind, and the three ways to reach one

- **quickstart,serving:** Walk one Mind in process, and serve it as the daemon does

- **migration:** Describe the shipped adoption destination

- **migration:** State the migration refusals the embedded set produces

- **knowledge:** State the gate's three states

- **readme,quickstart:** One dependency source, a provisioned subject, a runnable command

- **readme,quickstart:** The published 0.1.0, and the step the example omits

- **specs:** Drop the offline flag the example no longer needs

- **serving,readme,quickstart:** A compiling snippet, the migration prefix rule, --locked

- **specs:** Index the daemon and binding pages

- **adr:** Give the promoted record the sections the corpus lint requires

- **specs,adr:** State what shipped for the handle, the budgets, the artifact table and the seed gate

- **specs,adr:** Separate the two seed faults and keep the issue locator

- **specs,adr:** One seed-fault shape in the prose too, and no clone-local id

- **adr:** Propose knowledge refactor architecture

- **adr:** Address independent review

- **adr:** Close final review findings

- **adr:** Add OpenViking-derived layer safeguards

- **adr:** Adopt tenant-scoped directory knowledge model

- **adr:** Close tenant and shared knowledge review

- **adr:** Record five decisions formerly held only in comments

- **specs:** Move surviving comment rationale into specs

- **specs:** Name the fairness source, not a scheduler fact

- **spi:** State the seam's batch retention and discard refusal

- **adr:** Promote the knowledge seam record to implemented

- **adr:** State the refusal order and the S1 read boundary

- **spi:** State the read scope and atomicity limits where the type lives

- **spi:** Stop promising what the seam does not do

- **spi:** Finish removing the statements the code contradicts

- **spi:** Make the refusal order and retry semantics true

- **spi:** Make the per-candidate refusal pass explicit

- **spi:** Scope the lineage precondition to the Some case

- **spi:** Say that a foreign staging credential is StagingExpired

- **spi:** Align the last contradictory sentences with the code

- **knowledge:** Correct fixture diagnostic-set guidance

- **knowledge:** Keep the purity note out of the entropy scan's terms

- **knowledge:** Align fence closing and purity wording with the pinned parser

- **readme:** Add the public crate table and drop the publish prose

- **knowledge:** State the compile/validate purity boundary in the crate doc

- **knowledge:** Say what the purity boundary actually consumes

- **knowledge:** Normalise against the full-document fence map

- **knowledge:** Record where the sibling specs live

- **knowledge:** Require the H1 at top level

- **knowledge:** Absorb the plan-QC contract amendments into the docs

- **knowledge:** Pin the exact blank-line equivalence and registry gating

- **knowledge:** State the exact blank-line truth on every contract surface

- **knowledge:** Close the seams drift contradiction and fence qualification

- **knowledge:** Qualify the acceptance blank-line rule by fence membership

- **knowledge:** Make fingerprint reclassification conditional on normalised bytes

- **knowledge:** State both settle Ok(None) causes and tighten the replay evidence

- **knowledge:** State the replay order as the amended spec fixes it

- **knowledge:** Correct the two stale replay-order and busy-contract comments

- **knowledge:** Recovery replays settled operations in phase 1, not phase 2

- **knowledge:** Supersede the S3 TTL assignment per compass D19/G4

- **adr:** Rewrite G1-G4 obligations per iteration 018 D27 (seam-inexpressible, named replacements)

- **adr:** Rewrite G2 lineage-binding obligation per D27

- **adr:** Promote canonical-format, stable-section-identity, bare-git-store, per-document-versioning to implemented (iteration 018 close)

- **knowledge:** Correct the recovery claim for a leftover staging credential

- **adr:** Rewrite the four promoted records in implemented shape

- **deps:** State the deferred gate wiring and the one-declaration rule

- **sweep:** State the deferred daemon wiring, the real budget and the failure detail

- **sweep:** Skipped names both a decided batch and a busy ref

- **sweep:** The busy-skip invariant is I3 did not run, not nothing moved

- **entry:** Name the final read order the decider runs

- **activation:** State the deferred gate and startup wiring

- **entry:** State the fallback's limit and the rebuild's real premise

- **entry:** Correct the read order, the row-5 fallback and the dangling block

- **split:** The read decision has one owner, and activation is a startup step

- **adr:** Promote the two S4 ADRs to implemented

- **specs:** Promote the write entry's two packages to the corpus

- **knowledge:** Build the measurement instrument before the retriever

- **knowledge:** Move measurement instrument doc to testing-patterns

- **specs:** Link the evaluation contract from the specs index

- **specs:** Scope the symlink refusal to selected documents

- **specs:** Promote the S5 projection and derived-view packages

- **adr:** Apply the reviewed product-plan alignment ADR set

- **adr:** Apply the expanded production and consumption ADR set

- **adr:** Apply the QC fix delta across the ADR set

- **adr:** Re-validate and apply the final QC fix round

- **adr:** Apply the residual QC fix delta

- **adr:** Add router support decision corpus

- **adr:** Address router review findings

- **adr:** Correct matrix row citations

- **adr:** Apply router deferred decisions

- **adr:** Align trajectory and SMR wording

- **specs:** State 0008's projection-read non-effect and fix the list

- **sqlite:** Drop stale derived-table counts

- **frame:** Align ADR/spec claims with baseline; drop text assertion

- **frame:** State truncated markers exactly

- **frame:** Separate truncated markers; scope revision-tail

- **knowledge:** Add Where it lives section

- **knowledge:** State ahead-version NotFound on ensure_view

- **router:** Freeze the router benchmark pre-registration and contract digest

- **router:** Count realized gold only when delivered and cited

- **router:** Scope the zero-call row, fix latency status and the pack cap

- **router:** Count byte-budget drops apart from router false blocks

- **router:** Classify gold items by one decision-stage precedence

- **router:** Classify by decision presence before the degrade code

- **router:** Separate validity gates, add amendment and fast-path classes

- **router:** Gate the hardware class and scope dual speed to its rate row

- **router:** Record the round-8 amendment and name the arm scopes

- **specs:** Add layered read obligations and index

- **m20:** Complete registration skeleton; drop banned comment token

- **frame:** Describe oversized procedure fallback accurately

- **frame:** Avoid banned capability token in Mod comment

- **m20:** Register descriptor carrier and budget refusal

- **m20:** Reconcile procedure halt exception wording

- **router:** State the v2 reason as a re-seal and move the document digest

- **spi:** Correct validator v2 comment

- **router:** Split the round-9 amendment into the v2 round and this re-seal

- **router:** Point amendment at the sealed value above

- **router:** Seal the corrected document digest

- **router:** Record the digest correction amendment

- **router:** Fold digest correction into the latest amendment

- **router:** Seal the folded amendment digest

- **router:** State the round-9 digest chain in the amendment

- **knowledge:** Name the missing disclosure record in the read contract

- **m19:** Mark release revalidation implemented and optimistic

- **m19:** No layer page is truncated without a continuation

- **knowledge:** Correct card claims and auth race note

- **frame:** Scope the no-grant projection test comment

- **spi:** Scope the routed release claim to the frame and name the host-record gap

- **routing:** Scope RecallRecord anchor to caller admission

- **reference:** Complete the renderer spec skeleton

- **reference:** State the part 1 invariant without the render comparison

- **m23:** Align owning ADR; drop vacuous vector assertion

- **m23:** Reconcile ADR body and cold-path comment

- **m23:** Remove the stale S6 gate sentence

- **m23:** Scope the gate sentence to post-S7 work

- **m23:** Place the gate after S7 work, not after itself

- **eval:** Point the contract at the gated lifecycle ADR

- **knowledge:** Distinguish foreground wait from background skip

- **knowledge:** Separate foreground wait from sweeper skip in §2.6

- **knowledge:** The review row's read contract and the review writes' evidence rule

- **knowledge:** The fenced metadata step, the admission head and the recomputed evidence

- **knowledge:** One admission for every path, and the guard's own recompute

- **knowledge:** The final re-anchor schema, the backfill, and the review modules

- **knowledge:** The final guarded put, the module folder, no compensation

- **knowledge:** The guarded entry carries the guard; HEAD_MOVED is a rollback

- **review:** Distinguish rollback from the concurrent head move

- **seam:** Require wrappers to forward the ordinary put

- **seam:** Align the change obligation with wrapper forwarding

- **spoke:** Name the served container composer

- **spoke:** Record the 0.20 cohort and bump to 0.2.0

- **spoke:** Clarify append shape 3 contract

- **spoke:** Narrow shape 3 ambiguity claim

- **release:** Replace the stale local alpha claim recipe

- **release:** Document the already-prepared 0.2.0 release path

- **release:** Require a real commit on the prepared-version PR

- **release:** Recover a bound version that never published

- **adr:** Promote the public crate release boundary to implemented

- **adr:** Match the implemented skeleton and record the release policy

### Fixed

- **facade:** Close the plan-QC blocking wave B1-B5, A1-A4, D1-D3

- **facade:** Close the second QC round — B2 removal, B3 symlink confinement, B4 root-entry durability, B5 cancellation ownership, F-007 fresh-review withhold

- **facade:** The OUTCOME_UNCERTAIN repeat continues the fold to settlement

- **facade:** Host-owned journal root, target-symlink refusal, honest B5 regressions

- **facade:** Atomic write-rename against symlink swap, host-root docs, handshake B5 evidence

- **serving:** Admit through admit_mind on the reflection and control reads

- **serving:** Resolve the deliberate carrier from the Mind registry row

- **serving:** Gate deliberate admission before any existence read

- **serving:** One transaction for mind admission, one liveness rule

- **serving:** Pre-authorization reads only the caller's own grant rows

- **serving:** A carrier that cannot be derived is a terminal refusal

- **serving:** Admit before coverage in read_cognition, per the plan

- **review:** Journal sync chain, recall wire budget, capture validation order

- **serving:** Admit from the caller's own rows and keep deliberate's refusal split

- **serving:** Serve the admin grant view and keep the deliberate refusal order

- **serving:** Decode grant and registry rows one at a time

- **serving:** Hide an owner-private carrier from the viewpoint-free cognition read

- **serving:** Reserve every runtime tool id, not just the retired adopt tool

- **minds:** Give the served id read the space-row join the registry runs

- **facade:** Hide an owner-private carrier from the facade cognition read

- **facade:** Drop the disclosure predicate from the in-process cognition read

- **spoke:** Guard the served knowledge put on the caller's live grant

- **spoke:** Answer create's coverage refusal with the fixed admission refusal

- **spoke:** Admit only the exact caller binding in an admission scope

- **runtime:** Close the task 4 review's five findings

- **runtime:** Add the envelope recorder the create assertions read

- **runtime:** Discriminate each forged read on its own grant and label the storage adapter

- **runtime:** Separate a storage fault from the knowledge admission refusal

- **runtime:** Stop advertising a knowledge capability the face cannot honour

- **history:** Never answer a failed settlement as success; test the one-grant rule

- **history:** Do not settle a storage fault as the key's prune outcome

- **history:** Release the claim on a fault so the key recovers

- **history:** Release the claim when the post-claim read faults

- **adoption:** Refuse a source that a later-created Mind now holds

- **adoption:** Refuse an unserveable copy before the transaction settles

- **adoption:** Keep repeats, replays and faults honest on the composed face

- **adoption:** Bound the anchored revision, not the requested one

- **adoption:** Guard the served range only where a stored revision is anchored

- **daemon:** Lock the real store and keep the seed out of errors

- **daemon:** Hold the store's inode lock so hard links contend

- **daemon:** Lock the store file's inode instead of deriving a lock name

- **daemon:** Lock a store-identity file outside the store's tree

- **daemon:** Lock a store-identity file beside the store

- **daemon:** Make framing faults and close tear the socket down without the write lock

- **daemon:** Serialize teardown so close cannot return before the socket is shut

- **daemon:** Never unlink an owned file, own every accepted task, report unlink faults

- **daemon:** Unlink nothing but a dead socket

- **daemon:** Remove only the socket this process bound

- **daemon:** Hold the bound socket name in a guard until the accept loop owns it

- **daemon:** Unlink the name when the identity read after bind fails

- **daemon:** Report the leftover name when the bind fallback cannot remove it

- **daemon:** One canonical store name, explicit sockets, honest start failures

- **daemon:** Gate the first frame, resolve the store once, check the journal chain

- **daemon:** Re-sync the whole journal chain on every start

- **daemon:** Sync the current directory for a one-segment relative journal root

- **daemon:** Owner-only store and seed, report panicked tasks, end a rejected session

- **daemon:** Refuse writable seed modes and create journal levels owner-only

- **daemon:** Keep blocking syscalls off the runtime, join both drain faults

- **binding:** The journal root walk re-syncs every level and tolerates a race

- **binding:** Sync the canonical journal chain in full on every start

- **binding:** Make the configured journal path durable beside the canonical chain

- **binding:** One journal-root walk that flushes each level's resolved parent

- **binding:** Answer a serialization failure as BINDING_DEFECT, not a refusal

- **binding:** Field-level declarations for the wire objects, and the package's test script

- **binding:** Pin the resolved journal root and make its whole chain durable

- **binding:** Declare MindcoreError's details as the object the class holds

- **daemon:** Follow the journal path's links, close the pool on early failures, owner-only lock

- **daemon:** Take OsString arguments, bound the probe, close the pool on signal failure

- **daemon:** Terminate on an orderly peer EOF so closed() fires

- **config:** Refuse every group and other bit on the seed, execute included

- **binding:** Default createMind's argument and name the addon per platform

- **binding:** Run the journal walk on the blocking pool, and speak up when debug shadows release

- **binding:** Recall budgets cannot wrap, journalDir faults are the caller's, and one dir syncs once

- **binding:** Begin the subject write immediately, and say what the doc and platform list really claim

- **binding:** Resolve storePath once, and answer a committed create honestly

- **daemon:** Flush the symlinked journal target's own directory entry

- **daemon:** Bound the journal walk and treat ancestor faults as non-fatal

- **daemon:** Keep every journal chain level's holder flush fatal across restarts

- **daemon:** Flush a created level's holder even when the directory was already flushed

- **comments:** Correct a stale test doc and bound two markers

- Restore spec skeleton and cargo fmt after comment removal

- **spi:** Give StageRequest the DTO derive set

- **spi:** Honour the plan's provider semantics for atomicity, fences and settlement

- **spi:** Settle before cleanup and bind settlements to the request

- **spi:** Close the fence and settlement-identity hunks the previous commit split

- **spi:** Delete the batch settlement state machine from S1

- **knowledge:** Key chains by identity and make refusal side-effect-free

- **spi:** Refuse a direct lineage write for a decided operation id

- **spi:** Refuse a newest-first log range instead of answering empty

- **spi:** Gate the test hook, unpin the empty reads, back the ADR claims

- **spi:** Confine the lineage fault flag and its arm to cfg(test)

- **knowledge:** Derive the witness body boundary from the absolute line end

- **knowledge:** Correct fixture expectations per task-2 review

- **knowledge:** Correct compiler spans, digests and diagnostic ordering

- **knowledge:** Gate the canonical block on the exact opener and derive fences from the parser

- **knowledge:** Correct lineage validation against the amended spec

- **knowledge:** Fingerprint an empty body as zero bytes

- **knowledge:** Enforce the document shape and tighten the compile surface

- **knowledge:** Make the invisible-definition scan fence-aware and parser-exact

- **knowledge:** Transcribe parse_refdef_total in full

- **knowledge:** Case-safe ref encoding, byte codec, and typed store refusals

- **knowledge:** Discriminate absence from storage faults in reads and CAS

- **knowledge:** Bind a staged credential to its address and fence the attempt

- **knowledge:** Force the publish race, refuse a stored version zero, key the test gate

- **knowledge:** Fence the decision by operation, compare parents by identity

- **knowledge:** Digest the fence name, drop it at the decision, resolve every refusal

- **knowledge:** Validate the operation id before its fence, and reach the batch tail in tests

- **knowledge:** Open runs recovery, open_raw is the diagnostic escape

- **knowledge:** Fence settlement, scope owned credentials, order replay

- **knowledge:** Re-read under the settle fence, share credentials, never strand revocation

- **knowledge:** Settle a batch deleted before the probe, build the shared state for real

- **knowledge:** A batch ref with a missing object is corruption, not absence

- **knowledge:** Diff in either direction, tombstone through the shared helper, counted cost

- **knowledge:** Report definitions after the metadata closer; keep markup in heading text

- **knowledge:** Transcribe the attribute-block and title-continuation rules

- **knowledge:** Slice the continuation line before testing it

- **knowledge:** Prove candidates, bound recovery and reads, fence cleanup, bound locks

- **knowledge:** Narrow the provider surface, dedupe durable readers and fixtures

- **knowledge:** Bind candidates to their parent, idempotent stage across clocks, owned gates

- **knowledge:** Fail closed on malformed ownership ids, narrow the outcome projection

- **knowledge:** Strict parents, path-bound repeats, one-pass ownership

- **knowledge:** Decide ownership under the fence, match tombstone repeats, scope test gates

- **knowledge:** Type the gate identities, one listing per settlement, one cache per pass

- **knowledge:** One listing in complete_settled, NUL-joined gate keys

- **knowledge:** Key the test gates in enc space, where NUL cannot shift a boundary

- **knowledge:** Review round 1 — publish cleanup replay, repeat-scan faults, init recovery

- **sqlite:** One transaction per rule, tenant aliases, and refusal shapes

- **sqlite:** Gate release deletes, re-reserve on retry, admit published updates

- **sqlite:** Refuse shared storage identities and bind I1-prime to the persisted targets

- **sqlite:** Hold the identity claim only while an open reaches its handle

- **sqlite:** Share a pending identity claim and judge leaf types

- **spoke:** Release and retry act on the observed sequence

- **knowledge:** Make attribution trailers strict and pending reads consistent

- **knowledge:** Drop the writable read-only handle, name the pending order

- **spoke:** Bind receipt evidence to its principal and its own history

- **knowledge:** Name operations by a fixed-width request digest

- **knowledge:** Validate operation ids by segment and decode bare ids on recovery

- **knowledge:** Carry an operation's shape from its ref, not decoded text

- **knowledge:** Keep lineage ids bare and let the attempt answer first

- **knowledge:** Read every seam operation string as bare

- **knowledge:** Validate the operation id after the batch refusals

- **entry:** Tolerate a released reservation in the repair, and type the recovery ids

- **history:** Test attribution before the timestamp cutoff

- **history:** Keep the intent cutoff ahead of attribution

- **knowledge:** Reject positional dependencies and write findings on I2's connection

- **deps:** One declaration per document, and malformed members reach their checks

- **knowledge:** Collect interrupted staging sweeps and classify decided batches from refs

- **knowledge:** Repair published claims, isolate tenant failures and busy skips

- **knowledge:** Scope R3 to this request's reservations and bound the gate wait

- **sweep:** One unexplainable head is one intent's failure, not a stalled tenant pass

- **tenants:** Skip a directory that is not a tenant instead of failing the listing

- **sweep,objects:** Check the proof before the revoke, and refuse an empty trailer set

- **sweep:** Collect the staging set even when the proof refuses the release

- **sweep:** Leave an unexplainable head untouched and report it as needing a decision

- **spoke:** Activation gate reads marker presence, not its value

- **entry:** Witness receipts, mid-read decision check, findings key, I2 boundary

- **entry:** Fenced ownership listing, witness-only receipts, gated I2 findings

- **entry:** Precedence-ordered receipt answers, one findings writer

- **entry:** (base, candidate) witnesses and the settled record as the last read

- **entry:** Append-only witness and the marker-ordered read

- **entry:** Close the generation window before answering unknown

- **recovery:** Decode a peer record only for a non-last owner; state the busy mapping

- **sqlite:** Append the witness and findings key as migration 0004

- **knowledge:** Keep the reachability tally on the store, and name the failing finding row

- **entry:** Prove a witness-less publication by its attribution, not by silence

- **sqlite:** Rename the pre-principal findings table aside instead of dropping it

- **activation:** A marker carries activation only when it holds the active value

- **activation:** Repair a foreign marker instead of locking the tenant out

- **runtime:** Serve knowledge only through a session-bearing handle

- **runtime:** Select the prune dedup's authority from the principal's tenant

- **runtime,daemon:** One tenant per principal, lazily opened, with an unforgeable bucket

- **daemon:** Keep the lock's two guarantees under the directory root

- **spoke:** The export's failure path leaves neither target; links are refused

- **spoke:** Unique export temporaries, hard-link publish, full cleanup, tenant kind

- **spoke:** The export's temporaries are created exclusively

- **spoke:** The gate projects its own decision and owns its attempt

- **spoke:** Every in-flight replay is scoped, and I2 failure is proven

- **spoke:** A failed I2 refuses instead of answering a repaired success

- **spoke:** The sweeper never releases a row with durable publication

- **spoke:** Prove the publisher before repairing a claim, and keep a headless read storage-free

- **spoke:** Read a routed head through the read-only view, by its commit

- **spoke:** Contain the routed head to its tenant, from one commit read

- **spoke:** Refuse a dangling repository leaf, and scope the read tally to the view

- **spoke:** Refuse a gitfile at a routed leaf, whatever it names

- **knowledge:** Open the read-only view as-is, without gitfile discovery

- **knowledge:** Require the read-only view's common directory to be its leaf

- **knowledge:** Refuse a routed leaf that links an alternate object store

- **knowledge:** Re-examine alternates at every object read

- **knowledge:** Carry the alternates check on the commit load and judge links by presence

- **spoke:** The split routes document reads, binds the digest to the resolved target, and refuses before the repo opens

- **sqlite:** The reserved-prefix create rule moves into the shared row writer

- **spoke:** Reads pass through to the §4 owner and the replay identity binds the caller's fence

- **daemon:** The startup phase warms both halves of a tenant and a stop admits no sweep

- **daemon:** The join's pool assertion is in every build and the pass park is keyed per root

- **spoke:** The served read keeps the scope and the shared repository cache

- **receipt:** The no-witness walk stays no-witness and a caller's row answers once

- **sweep:** The release asks its boundary again after the revocation fence

- **sweep:** The pass observes the stop between rows, not only between passes

- **receipt:** Borrow the caller's row, not a re-reference of it

- **daemon:** The sweeper's own stop check is live

- **entry:** The gate refuses a label it does not own, and never answers an unknown put

- **split:** A mismatched document_ref is refused before this face opens a tenant

- **split:** One tenant selector for both halves of a document write

- **store:** A repository leaf is never a link, at every boundary

- **eval:** Resolve defaults against the checkout, not the caller's cwd

- **eval:** Keep a colliding ref identical in every bucket

- **eval:** Check source provenance and test the builder

- **eval:** Make q-0009 name the mind.rs facade replay fixture

- **eval:** Close T4 L2 Important findings in the question validator

- **eval:** Correct the two audited pilot questions

- **eval:** Close the code-side plan QC findings B4-B8, N4, N5 and N7

- **eval:** Enforce the bucket profile and manifest link guard at the certification boundary

- **eval:** Compute the derivation pool once per build

- **eval:** De-duplicate answer refs in the pilot manifest builder

- **eval:** Close the two CodeQL alerts in the manifest reader and CRLF test

- **eval:** Close the seven inspector may-fix threads on PR #88

- **eval:** Keep separators and symlink refusal host-independent

- **eval:** Open the manifest before inspecting its path

- **eval:** Read pinned commits and key refs by the pinned source set

- **eval:** Scope symlink refusal to selected documents and drop the --check --commit hint

- **entry,store:** A failed operation id unwinds, and the tally counts what it measures

- **entry:** A skipped release stops the replay, and the wiring docs match

- **sqlite:** Close four projection review findings

- **sqlite:** Make projection readiness coverage-based and guard the read snapshot

- **spoke:** Refuse a read whose projection cannot be ensured

- **daemon:** Refuse a rebuild of a tenant the authority root does not hold

- **daemon:** Check the tenant's existence before the lock or the root exists

- **knowledge-projection:** Make the derived drop list production and prove 0006's independence

- **knowledge-projection:** Classify evidence by declared lineage kind

- **knowledge-projection:** Prove the binding shape at the write, honour only settled declarations

- **knowledge-projection:** Key lineage uniqueness per section and target, and carry the operation ref

- **knowledge-projection:** Fingerprint every grant field the coverage check reads and prove each identity member

- **knowledge-projection:** Refresh successors from the stored findings, not a source compile

- **knowledge-projection:** Recompute a refreshed source from its projection, not its rows

- **knowledge-projection:** Never read a source's bytes, and key cited shapes per version

- **knowledge-projection:** Admit an anchor only on the shape piece it needs

- **knowledge-projection:** Apply the anchor admission on the full rebuild path too

- **integration:** Order the refresh by dependency and report unclassifiable anchors

- **integration:** Keep an ensure's advances, separate corruption, report refresh failures

- **integration:** Make the refresh obligation durable and split the two anchor gaps

- **integration:** Keep the pending table out of 0006 and make every path drain it

- **integration:** Discharge a target's debt by the sources bound to it

- **knowledge:** Make the Fact put anchor rule stored-row aware

- **knowledge:** Review fixes — served revoke visibility, capture anchors, tests

- **kernel:** Apply admitted visibility, rule suppression and pinned embedding identity

- **kernel:** Decide rule suppression before inspecting projection state

- **daemon:** Derive rebuild drop count from DERIVED_SET

- Address inspector review threads on carrier, anchors and docs

- **spoke:** Make the non-array anchors refusal operation-neutral

- **knowledge:** Gate successor existence, adoption anchors and carrier shape

- **spi:** Anchor every judgment citation and persist the capture quote_span

- **spi,spoke:** Fence rule freshness on the published head

- **sqlite:** Validate query vectors and skip pre-admission cost

- **spi:** Keep the citation anchor gate on the promote path

- **spi:** Anchor every judgment citation including none verdicts

- **knowledge:** Validate a retained lineage declaration before deciding

- **m14:** Close PR #112 inspector findings

- **sqlite:** Reserve the adoption anchor on the public carrier write

- **sqlite:** Refuse a retired row before the anchor gates in the scoped put

- **spi:** Fail closed pending frame admission

- **frame:** Bind admission to tenant and fact snapshots

- **frame:** Refuse missing admitted rule facts

- **frame:** Restrict session access and report conflicts

- **frame:** Prevent unsafe rule packing and budget overruns

- **frame:** Validate fact and memory provenance

- **frame:** Verify facts before packing and halt before memory

- **frame:** Refuse unverified hard rule facts

- **frame:** Pin document heads and strengthen boundary gates

- Harden deterministic frame admission and replay

- **frame:** Recheck expiry and isolate structural conflicts

- **frame:** Preserve replay across live clock advances

- Remove authorization time from frame identity

- **frame:** Seed capability markers separately

- **reference:** Mark absent memory anchors; correct crate comment

- **reference:** Require non-empty source and object quote span

- **knowledge:** Bind admitted reads to document versions

- **knowledge:** Ahead version NotFound; re-export admission types; doc corrections

- **write:** Clean up single publication attempts

- **memory:** Validate the batch capture body and close the wp1 matrix rows

- **batch:** Bind journal identity to the scope and tighten item identity

- **memory:** Validate each batch item with the single-item rules

- **batch:** Make every memory item failure local and bind facts to the port authority

- **batch:** Preserve request provenance, refuse empty batches and reconcile BPD

- **batch:** Refuse request-level provenance faults and empty batches up front

- **memory:** Validate every supplied anchor with the wire anchor rule

- **memory:** Name provenance and shape refusals and verify refusals from committed state

- **frame:** Name a procedure whose head cannot be obtained

- **m20:** Wire compat, reserved-kind predicate and doc corrections

- **frame:** Emit oversized procedure descriptor in truncated

- **spi:** Keep items presence, the schema item limit and ECMA-262 line terminators

- **spi:** Count directive length in UTF-16 units and drop the tautological lens test

- **spi:** Move the routing contract to validator v2 and drop the literal-checking lens test

- **batch:** Bind the fallback's declaration and refuse strict requirements

- **batch:** Make the batch declaration one identity record for both mechanisms

- **batch:** Coordinate the first declaration with the gate's own intent

- **batch:** Let a released gate intent transfer to the identical sequence

- **batch:** Serialize the declaration transfer with gate admission

- **batch:** Surface the execution guard refusal and mark the released intent

- **batch:** Replace the fabricated settlement with a truthful admission fence

- **batch:** Principal-qualify the declaration uniqueness and bound the interleaving test

- **batch:** Feature-gate the guard probe and combine the lock pause with it

- **batch:** Close the plan-QC findings on both seats

- **batch:** Refuse an unpaired split before the tenant is opened

- **batch:** Make terminal item refusals non-retryable and the guard probe pure

- **knowledge:** Apply document disclosure and bind ranking to one projection state

- **knowledge:** Require a disclosure record and hash every ranked input

- **knowledge:** Stamp projection rebuilds so an ABA move cannot hide from ranking

- **projection:** Draw the rebuild stamp from a high-water the rebuild's drop never takes

- **knowledge:** Rank and release only over the set authority still admits

- **knowledge:** Derive the container card, budget whole pages and reindex upgraded projections

- **knowledge:** Refuse unfit empty pages and serve cards only from ready projections

- **knowledge:** Refuse a container page that cannot carry its first child

- **knowledge:** Renumber M19 migrations after 0010 collision

- **knowledge:** Serve pinned outlines and release on a moved read set

- **knowledge:** Pin the outline statement, clock the read set, close the admission window

- **knowledge:** Authorize before the catch-up, snapshot the outline in one transaction

- **spi:** Revalidate the routed release, refuse undeliverable selections, count the schema

- **spi:** Bound the route deadline, keep ids out of the envelope, order the delivery, start from a ranked set

- **spi:** Scope the route timeout doc, dedupe sub-items, refresh the SPI record

- **reference:** Keep route text on one line and gate time and store terms

- **reference:** Label the intent line and widen the purity gate

- **reference:** Decide the read path from the handed features and correct part 1

- **knowledge:** Fence every head move and settle outside it

- **knowledge:** Skip a held fence instead of failing the pass

- **knowledge:** Skip the whole pass on a held fence

- **knowledge:** Admit the review document, fence the re-anchor and record its write

- **knowledge:** Finish an interrupted re-anchor without rewriting it

- **knowledge:** Prove the re-anchor's own write and fence its claim

- **knowledge:** Fence the re-anchor's write and compensation with its claim

- **knowledge:** Hold the re-anchor's claim in one transaction

- **knowledge:** Write the re-anchor through the served boundary in its guard

- **knowledge:** Write the re-anchor through the configured port instance

- **knowledge:** Route ordinary document puts back through the gate

- **knowledge:** Close the QC findings around the review flow and the write boundary

- **knowledge:** Repair the metadata row on the replay that answers the receipt

- **knowledge:** Keep the metadata row out of the row list and sanitize the routed put

- **knowledge:** Remove the metadata row with its document

- **knowledge:** Bind review writes to their document and to current evidence

- **knowledge:** Serialize the metadata step with the publish and recompute owner evidence

- **knowledge:** Revalidate at the guard and admit the head on every path

- **knowledge:** Key every park by its fixture, bound the pass and report it

- **knowledge:** Advance the metadata scan past every claim and bound its page

- **knowledge:** Name a deferred scan instead of leaving an empty metadata line

- **knowledge:** Scope-filter list carriers and pin span handles to the read document

- **knowledge:** Give batch its peer carrier and harden receipt/delete replay

- **knowledge:** Make a foreign receipt unknown and derive the batch wire fields

- **knowledge:** Scope a foreign request id off the live delete path

- **knowledge:** Key write intents by the target Mind

- **knowledge:** Keep pre-upgrade batch identity and scope declarations

- **knowledge:** Own the legacy batch alias and settle it on replay

- **knowledge:** Wire the outline cursor, shared container and bounded page

- **knowledge:** Pin outlines, bound candidates and hold one page snapshot

- **knowledge:** Keep a pinned outline coherent and scan past hidden pages

- **knowledge:** Serve pinned metadata, index container pages and return I2 failures

- **knowledge:** Assert pinned metadata on the first continuation

- **m24:** Drop the unused container derive and align the seam doc

- **history:** Clamp served list continuation to the retention floor

- **history:** Replay stored snapshots byte-identically

- **ir:** Admit SPOKE 0.20 anchor snapshot and digest fields

- **connect:** Wire the product current-view policy for served assemble

- **history:** Preserve the pre-append snapshot across dedicated appends

- **spoke:** Replay history diff and list from the stored wire

- **release:** Close the plan QC findings on the public surface

- **release:** Bind a version to one source and pin the migration baseline

- **release:** Reconcile abandoned intents and scope the API baseline

- **release:** Gate before uploads and stop inferring a dead cohort

- **release:** Require the gate before finalize

- **release:** Bind the current version only after the gate

- **release:** Validate the canonical version before writing

- **release:** Refuse a prerelease of an already released core

- **release:** Fail closed when the release-tag query fails

- **release:** Refuse the prerelease cut in a shallow clone

- **release:** Keep curated changelog notes through prerelease and re-renders

- **release:** Merge new changelog entries into their existing group

- **release:** Compare changelog entries exactly when merging

- **release:** Close review findings in the prerelease release path

### Internal

- Skip the Rust job on documentation-only pull requests ([#51](https://github.com/42ch-dev/mindcore/issues/51))

- The written contract, the documented example and the quickstart path

- The facade snippets carry the real SpokeResult signatures

- Use Option::unwrap_or; drop no-effect unit binding

- **binding:** Build the addon and run its node test in the rust job

- **iteration:** Close 016-mind-delivery-forms — specs/ADR promotion

- **comments:** Point base wire leniency at its ADR

- **comments:** Drop restating and documented comments in binding and spi

- **comments:** Drop restating test comments in binding and spi tests

- **comments:** Drop restating and documented internal comments in mindcore-sqlite

- **comments:** Drop substitute and stale internal comments in mindcore-daemon

- **comments:** Drop restated internal comments in mindcore-spoke

- **comments:** Drop restated and documented internals in mindcore-runtime

- **comments:** Drop substitute and stale internal comments in runtime tests

- **comments:** Drop remaining assertion restatements in mind tests

- **comments:** Remove internal comments now held by specs

- **iteration:** Close 020-eval-corpus — promote the evaluation contract

- **corpus:** Pin the lint CLI to 5.0.1

- Refresh inspector review for fab6017

- Run the batch execution-guard regression under the test-util feature

- **spoke:** Move the SPOKE cohort to 0.20.0

- **spoke:** Adapt compile sites to SPOKE 0.20 signatures

## [0.1.0] - 2026-11-24

- Dependencies: the SPOKE cohort is pinned to `=0.18.1` — `spoke-schemas` and `spoke-operations` in
  `[workspace.dependencies]`, and `spoke-connect` there too, so the SQLite test dependency inherits
  the same pin with `remote-adapter` enabled. The published 0.18.1 wire changes ride along: shared
  strict RFC 3339 parsing (`spoke_schemas::timestamp`), the inclusive `2^53` revision ceiling on the
  generated DTOs (`spoke_schemas::integers`), and RFC 8785 canonicalization that re-spells a
  revision-typed `±2^53` endpoint so Connect signatures agree with the TypeScript stack.
  `mindcore-base`'s IR decode accepts the pre-0.18.1 space spelling on stored reads — new input is
  refused by the DTO gate — and the transfer digests re-spell the `±2^53` endpoint, so a chunk a
  peer signed at the inclusive revision bound can still be sealed. Decision: `ADR 2026-11-24
  stored wire compatibility`.

- **`mindcore-runtime` / `mindcore-sqlite`:** `history.revisions.prune` is deduplicated durably. The
  history face composes `SqliteHistoryDedupStore` over the knowledge store's own pool, keyed by
  Connect's retry identity, so a same-key retry after a restart or a reassembled surface replays the
  recorded `{deleted, floor_revision}` instead of executing the prune again and deleting checkpoints
  the original call never saw. `lookup` claims the key before the port runs; a key claimed whose
  outcome was never recorded — a crash after the claim and before `record` — answers
  `RECEIPT_EXPIRED` and never reaches the port. Same-key different-payload still answers
  `IDEMPOTENCY_CONFLICT`, but only when a recorded outcome exists to compare against: a retained
  claim with no outcome answers `RECEIPT_EXPIRED` instead, whatever the new payload is. The record is
  the new `history_dedup` table in `0001_init.sql`, keyed by `(namespace, key)` — the routed store's
  collection and the retry key, in separate columns, because a collection name is arbitrary and no
  separator framing keeps them unambiguous — so two history surfaces on one database that share
  a wire scope, a principal and an idempotency key never replay or refuse each other's prunes; a
  same-collection retry replays exactly as before. Each `(namespace, principal)` pair holds at most
  4096 rows, claims included, and nothing is ever deleted: the table carries no timestamp column and
  `lookup` reads no clock, so a recorded outcome replays for the database's lifetime and a forward
  host-clock jump cannot age a live record into a re-executed prune. The quota is per caller — the
  `principal` column is the third member of the retry identity — so one high-churn principal can
  exhaust only its own and never disable prune for another on the same collection. A principal at
  its quota answers an unseen key with `RECEIPT_EXPIRED` without executing the prune, and `record`
  writes no row past the quota. A host that needs more headroom raises the cap or recreates the
  database. One serving process per database is a host obligation. The adoption face keeps the
  in-memory default.

- **Breaking — `mindcore-runtime`:** the private product tool `tools.mindcore.adopt` is removed, not
  deprecated. Adoption is served only as the published protocol operation `knowledge.adopt` under the
  `spoke-knowledge-adoption` capability, which requires `spoke-knowledge`; the runtime filters the
  reserved id out of every host registration, so no manifest advertises it and no handler answers it.
  A caller migrates the call as `entry_id` → `source_entry_id`, `expected_source_revision` →
  `source_revision`, and expects `outcome` `adopted` instead of `created` (`already_present` and
  `entry` keep their meanings). The request gains required `source_scope_id` — it must equal
  `AdoptionRoute.scope_id`, and any other value is the same generic `NOT_FOUND` as a missing source —
  required `destination_scope_id` — it must equal the peer's admitted scope id, or `NOT_AUTHORIZED`
  before the source is read — required `idempotency_key`, and optional `destination_entry_id`, which
  names the copy and defaults to the resolved terminal's entry id; assembly now also refuses a
  source scope equal to `ServeFaces.scope_id`. The destination is no longer per-principal: the copy
  is written into the collection the knowledge face serves (`ServeFaces.knowledge`), not the
  adopting principal's `workflow_routes` entry, so it is readable through the `knowledge.get`/`list`
  that share the adoption's admission. `workflow_routes` now selects and authorizes only the
  routed workflow calls and plays no part in adoption. This is a breaking assembly change: a host
  whose adoption source collection equals that knowledge collection assembled before — the copy
  went to the principal's distinct route collection — and is now refused with `InvalidInput` ("the
  adoption source collection is the collection the knowledge face serves"). Migrate by naming a
  distinct adoption source collection, different from `ServeFaces.knowledge.collection` and from
  every `workflow_routes` destination, and by dropping any expectation that a route names an
  adoption destination. Two further refusals: the admitted scope's
  `entry_ids`/`entry_types` selection now applies to the destination, so an excluded entry is
  neither served nor written and answers the ordinary occupancy `REVISION_CONFLICT` with no
  details — byte-identical to a visible occupant's, so the answer reports slot occupancy only and
  never the occupying entry's content, revision or visibility — `NOT_AUTHORIZED` staying the answer
  for a `destination_scope_id` that is not the admitted scope; and a resolved terminal revision above
  `2^53-1` refuses before the write instead of committing a copy whose response the wire cannot
  carry. Two behaviour changes: adoption admits through the knowledge face's `(principals,
  knowledge_admission)` pair, so a routed principal that face does not admit
  answers `NOT_AUTHORIZED` where the product tool served it; and the source resolves through
  `resolve_retirement_chain` before the copy, so the anchor names the live terminal (the copy's own
  entry id is the supplied `destination_entry_id` or, when absent, that terminal's id), a
  live source that moved off `source_revision` is `REVISION_CONFLICT` with no details, and a chain
  that cannot resolve is `SOURCE_RETIRED` with `details.retirement_chain`. The local refusal
  vocabulary is the protocol's — `NOT_FOUND`, `NOT_AUTHORIZED`, `REVISION_CONFLICT` with
  `details.adopted_revision` only for a copy adopted at another revision, `SOURCE_RETIRED`,
  `ADOPTION_ANCHOR_IMMUTABLE` and `INVALID_INPUT` — and the `owner`/`disclosure` reset is not
  applied, so a copy inherits the source's governance. Connect's `AdoptionPortService` supplies the
  idempotency envelope, including `IDEMPOTENCY_CONFLICT` and `RECEIPT_EXPIRED`.
- **`mindcore-sqlite` — served history prune answers the one absence.** `history.revisions.prune`
  no longer distinguishes a retired or peer-hidden row from a missing one: all three row-level
  answers are `NOT_FOUND` with no `details`, where a retired or hidden row used to answer
  `NOT_AUTHORIZED`. **Only the row-level denial changed.** A caller that matched `NOT_AUTHORIZED` for
  a prune *row* must match `NOT_FOUND` instead, and must keep its `NOT_AUTHORIZED` handling for
  everything decided before any row is read: scope admission, Connect's own comparison of the
  request's `scope` against the admitted scope, and the port's `admit` guard. An unserved
  `entity_kind` keeps `HISTORY_ENTITY_UNSUPPORTED`. The refusal reuses the absent row's constructor,
  so code, message shape and `details` are equal by construction and a peer admitted to the
  collection can no longer probe membership or retirement through prune.
- `mindcore-spoke` / `mindcore-runtime`: `ServeFaces.memory` takes an `Arc<dyn ServedMemory>` — a
  `RemoteMemoryService` that reports the `memory.*` operations it dispatches — and the runtime
  advertises `spoke-memory-transfer` exactly when the attached service reports all five §7.29–§7.33
  operations. A bare `RemoteMemoryService` gains an empty `impl ServedMemory for … {}` and keeps
  advertising `spoke-memory` only. `mindcore_spoke::TransferService` binds the five transfer
  operations to the host's pool and peer-to-principal admission, owning one transaction per invoke.
- `mindcore-runtime`: `ServeFaces.workflow_caller` is replaced by `workflow_routes`, a map from each
  admitted principal id to the one knowledge collection its workflow calls reach. Each destination
  collection belongs to exactly one principal route; a collection named by two routes is refused at
  assembly. An unrouted principal is refused on `deliberate` and still recalls memory with an empty
  knowledge slot. A consumer that sets `workflow_caller` does not compile and must build the map.
- Initial workspace for `mindcore-base` and `mindcore-sqlite`.
- `mindcore-sqlite`: cognition records now have their own table — one row per record in
  `cognition_records`, keyed by `(collection, entry_id, append_seq)` with a scoped unique
  `record_id` — and `knowledge_entries.cognition_head_seq` points at the holder's newest row.
  A database created before this change is recreated, not upgraded: the modified migration is
  refused by its checksum.
- `mindcore-sqlite`: the cognition append and current lookup no longer read or rewrite the
  carrier's history. A workflow settlement validates the record, inserts one row and advances
  the head and carrier revision in the borrowed transaction, returning the assigned revision;
  the carrier payload keeps only the cognition module envelope, and full DTO reads project
  `records` from the rows in append order. A full put must carry the committed prefix
  unchanged and appends only its validated suffix.
- Dependencies: the SPOKE cohort is pinned to `=0.18.0` — `spoke-schemas` and `spoke-operations` in
  `[workspace.dependencies]`, and `spoke-connect` there too, so the SQLite test dependency inherits
  the same pin with `remote-adapter` enabled. 0.18.0 is this release's pin.
- `mindcore-sqlite`: pre-release migrations are mutable and the embedded set is now one initial
  file: `0002` is deleted and its table lives in `0001_init.sql`. There is no upgrade path until the
  first release: a database whose applied migrations still match the embedded file reopens normally,
  while `MindStore::open` refuses one that applied the removed `0002` with SQLx's `VersionMissing(2)`
  and one whose applied SQL has since changed with a checksum mismatch. Recreate the file only for one
  of those two migration mismatches, or move it aside first if you want to keep it; a busy, locked or
  unreadable database is retried, not recreated.
- `mindcore-base` / `mindcore-sqlite`: the legacy memory port is removed, not deprecated. The public
  `MemoryStore` trait, its `MindStore` implementation and the DTOs it carried — `MemoryCandidate`,
  `MemoryRecord` and `MemoryError` — are gone; the borrowed-transaction `MemoryRepository` boundary
  and the workflow settlements above replace them. `RecallQuery` stays. A consumer that implements or
  calls `MemoryStore` does not compile against this release and must move to `MemoryRepository`.
- `mindcore-sqlite`: optional retained-vector storage. `memory_embedding_vectors` holds one
  little-endian `f32` vector per `(record_id, identity_hash)` with its record revision and dimension,
  indexed by identity so a retired identity's whole partition is one delete. The table is part of the
  single initial migration and starts empty.
- `mindcore-sqlite`: a knowledge list hydrates its page's cognition records in one statement keyed
  by the page's entries, not one statement per entry.
- `mindcore-spoke`: the recall knowledge slot applies the served list's disclosure predicate. The
  workflow binding carries no admitted viewpoint, so an `owner`-private entry never enters the
  pack, whatever budget the recall asks for.
- `mindcore-spi` / `mindcore-spoke`: a tombstone holds no vector. `records.delete` prunes the
  record's stored vector rows inside the tombstone's own transaction, and the recall page's miss
  set covers live records only, so a tombstoned body is never re-embedded or filled.
- `mindcore-spi` / `mindcore-spoke`: a confirmed absorb settlement warms the retained vector of each
  fresh or updated record when the host supplies an embedder with a stable serving identity. The
  settlement reports the revision it committed for every record it names, and the warm embeds only a
  record whose live read still serves that revision — one a later writer moved before the read is
  obsolete work and makes no provider call and no row. The provider call runs outside the settlement
  transaction, and the fill rechecks the live revision and withholding, so work that outlived its
  record writes nothing. A failed warm is a cache miss, never a failed, rolled-back or replayed Memory
  mutation; no embedder, no serving identity and an idempotent replay write nothing.
- `mindcore-spi` / `mindcore-spoke`: recall now reuses the retained vectors. The page is authorized
  first, the query vector is resolved from one validated process-local slot keyed by principal, space,
  subject, exact query and serving identity, and the stored record vectors come from one snapshot that
  rebuilds admission and withholding and refuses a page that moved before any row is probed — a moved
  record is `REVISION_CONFLICT`, never a decode of its newer row, and one page-shaped statement reads
  the whole page. Only missing or stale revisions are embedded; the release reauthorizes the page and
  the knowledge set and writes those fresh vectors in the same transaction, taking SQLite's write
  reservation at begin when it has a fill, so a concurrent writer cannot invalidate the
  reauthorization snapshot between the check and the write: a refusal aborts the
  release and no awaited cache write can observe one afterwards, while a cache-only storage failure is
  a miss. The query slot is installed only once that boundary succeeds, and a late
  `EmbeddingsUnavailable` keeps a warm slot instead of replacing it. An identical warm recall makes no
  provider call. No embedder, no serving identity or a cold `EmbeddingsUnavailable` leaves the vector
  table untouched and keeps the adapter's lexical order. Retiring an identity clears its query slot as
  well as its stored partition. Ranking is unchanged, and the persisted path scores bit-identically to
  the in-memory one, tie order included.
- `mindcore-runtime`: `MindcoreSurface::retire_embedding_identity` is the one supported host entry for
  identity rotation. It clears the retired identity's in-memory query slot and deletes its stored
  partition in one `identity_hash` statement, returning the rows deleted, and leaves another identity's
  rows and query slot warm. Call it between recalls: it does not drain a recall already in flight, and a
  fill that commits afterwards re-creates rows it deleted.
- **Breaking — `mindcore-spi` / `mindcore-spoke`:** `WorkflowBinding::commit_cognition` takes the
  request deadline as its last parameter, so every implementation and test double carries it. The
  settlement binding bounds its pool-connection wait by that deadline: a settle whose deadline passes
  while it waits for the store's only connection answers `DeadlineExceeded` and starts no write,
  and a connection in hand is re-checked before `BEGIN IMMEDIATE`, so an expiry observed on either
  of those waits refuses and writes nothing. A write that has already begun keeps its actual or
  uncertain outcome, which may land after the deadline. The non-contended commit is unchanged.
  `mindcore-spoke` now names `tokio` with the `time` feature directly; the lockfile is
  unchanged. Closes the residual in which an expired settle could still wait on the store connection.

### Added

- **mindcore-spoke:** Protocol adapter over the borrowed-transaction repository

- **mindcore-spoke:** Journal settlement and same-owner reflection completion

- **mindcore-sqlite:** Compile-time check settlement queries with a sqlx offline cache

- **mindcore-spi:** Add SPI contract crate with pinned MIND capability surface

- **storage:** Add list_unsettled_intents read primitive

- **spoke:** Withhold subject content reads behind unsettled journal intents

- **mindcore-spi:** Recall_context over a DTO-only workflow binding

- **mindcore-spi:** Absorb over the existing capture, review and update path

- **mindcore-spi:** Deliberate over the cognition carrier with bounded CAS retry

- **mindcore-spi:** Hand the validated dismissal rationale to the lens

- **mindcore-sqlite:** Add per-record cognition storage schema

- **mindcore:** Append and read cognition records per row

- **sqlite:** Serve knowledge-only Connect sessions from the shared store

- **mindcore-runtime:** Assemble the served Mind surface

- **mindcore-runtime:** Serve the three Mind workflows as tools

- **mindcore-runtime:** Prove the served surface end to end

- **mindcore-sqlite:** Add identity-keyed retained vector storage

- **mindcore-spi:** Warm retained vectors after absorb settlement

- **mindcore-spi:** Reuse retained vectors on recall

- **runtime:** Retire an embedding identity through one host entry

- **spi:** Stamp an optional assessment context id on deliberate records (I-000065)

- **knowledge:** Keep the preimage of every replaced revision

- **knowledge:** Replay an entry at any assigned revision

- **knowledge:** Mark an entry superseded and keep its anchors resolvable

- **knowledge:** Adopt a shared entry into a personal collection

- **knowledge:** Carry a replay floor and refuse pruned revisions

- **knowledge:** Prune entry history behind an explicit floor

- **sqlite:** Add the transfer plane tables

- **spoke:** Build and partition the memory export bundle

- **spoke:** Serve memory.exports.create and get

- **spoke:** Serve memory.imports.stage

- **spoke:** Serve memory.imports.activate and discard

- **runtime:** Advertise memory transfer only where it is served

- **runtime:** Report served memory operations and advertise transfer

- **runtime:** Validated the adoption source at assembly

- **runtime:** Serve the adoption tool when configured

- **knowledge:** Move the adoption anchor to the protocol field

- **knowledge:** Refuse a local put that changes a stored adoption_anchor

- **sqlite:** Expose retirement-chain reads for adoption

- **spi:** Apply the adoption contract rules

- **runtime:** Serve knowledge adoption over the protocol face

- **spi:** Emit a validated judgment from deliberate

- **runtime:** Return the judgment on the deliberate response

- **runtime:** Advertise spoke-judgment with the deliberate tool

- **history:** Persist prune dedup in the store's own database

- **history:** Serve prune dedup from the store's own database

- **spi:** Hand the settlement binding its request deadline

- **spoke:** Bound the settlement acquire by the request deadline

- **release:** Add the release baseline helper

- **release:** Add the release baseline helper

- **release:** Check SemVer against the previous stable release

- **release:** Lock the published migration set

- **migrations:** Reject duplicate prefixes and add --write-lock

- **release:** Publish from the release workflow

- **release:** Publish with crates.io Trusted Publishing

- **release:** Allow the first release to keep the current version


### Changed

- **mindcore-spoke:** Prove rollback of the mid-staging partial write

- **mindcore-sqlite:** Settle-parity Task 1 — rewired embed_parity onto the borrowed transaction

- **mindcore-sqlite:** Strengthen embed_parity per Task-1 review F1..F3

- **mindcore-sqlite:** Settle-parity Task 2 — Y04, reopen/settle, O1, F2 terminal arms

- **mindcore-sqlite:** Settle-parity QC fix — D3 restricted visibility, D10 into-shared, L3 file/fault/replay

- **mindcore-sqlite:** Settle-parity fix round 2 — baseline D1/D2 scoped captures, D12/F3 paging, typed O2, settle-path fault + replay file-set

- **mindcore-sqlite:** Settle-parity fix round 3 — file-multiset exactly-once, D2 order, D12 page identity

- **mindcore-sqlite:** Settle-parity fix round 4 — tombstone-row proof, page-1 count restored

- **mindcore-sqlite:** Name the content refusal as a reader contract with a defensive guard

- **mindcore-spi:** Prove the SPI surface with a mock external adapter

- **mindcore-sqlite:** Regression for absent include_shared and literal-null filter (I-000053, I-000054)

- **mindcore-spoke:** Adapter regressions for fence, concealment, tombstone and null filters (I-000053, I-000054, I-000056, I-000050, I-000059)

- **mindcore-spi:** Harden the adapter proof against the prompt-bridge regressions

- **mindcore-spi:** Drop mock-driven assertions, assert shipped behavior

- **mindcore-spi:** Remove tautological assertions and orphan call counters

- **spoke:** Assert receipt poll serves recorded result and error envelopes

- **mindcore-sqlite:** Settle journaled intents in embed_parity fixtures for withheld reads

- **mindcore-spoke:** Regress early content decode on withheld by-ID reads

- Rustfmt the withholding regression tests

- **mindcore-spi:** Assert deadline cancellation without wall-clock margins

- **mindcore-spi:** Prove cross-domain reuse with an engineering lens

- **mindcore-spi:** Compare the absorb reasoner payloads across lenses

- **mindcore-sqlite:** Prove tombstone exclusion with a matching query

- **mindcore-spoke:** Read spaces.list grants in one query

- **mindcore-sqlite:** Reuse the record encoding for provenance

- **mindcore-sqlite:** Move owned row fields in row-to-IR conversion

- **mindcore-sqlite:** Pin constant append cost and cognition CAS regressions

- **mindcore-sqlite:** Bound cognition cost by VDBE steps and pinned byte baselines

- **mindcore-sqlite:** Compare rejected appends against the committed record snapshot

- **sqlite:** Prove a memory-only Connect responder under 0.17

- **sqlite:** Prove the ownership gate and unsupported-selection refusals

- **mindcore-sqlite:** Drop explicit borrows clippy flags in cognition_cost

- **mindcore-spi:** Observe a pre-authorization query-slot probe

- **spi:** Assert reloaded score bits match fresh embeddings

- **mindcore-sqlite:** Apply rustfmt to the cognition and knowledge surfaces

- **sqlite:** Carry the snapshot seam as a braced struct so Default is a real constructor

- **runtime:** Retire a warm identity in the loopback

- **mindcore-sqlite:** Apply rustfmt to Task 2 test files

- **mindcore-sqlite:** Read the staged journal intent through the repository

- **memory:** Bound the batch grant read to visible spaces (I-000066)

- **spoke,spi:** Apply rustfmt

- **knowledge:** Force the adoption race through one shared barrier

- **knowledge:** Prove history, adoption and supersede in one lifecycle

- **knowledge:** Close lifecycle-proof QC fix wave 1

- **knowledge:** Close lifecycle-proof QC fix wave 2

- **runtime:** Prove two routed principals and unrouted recall

- Format the routed-principal loopback assertions

- **runtime:** Assert no cross-collection effect around each routed call

- **runtime:** Prove per-principal recall slots and scope the routed spec

- **settlement:** Pinned the retry class the settlement loser reports

- **connect:** Proved the over-bound capacity details cross a signed session

- **knowledge:** Rehearse the five live facts on a shared scope

- **knowledge:** Give the rollback probe a distinct payload

- **knowledge:** Rehearse restore and the single-writer switch

- **knowledge:** Read the original carrier on the restored copy

- **knowledge:** Verify rehearsal claims against persisted state

- **sqlite:** Drop the uncompiled windows symlink arm

- **spi:** Extract adoption algorithm and add a Send entry

- **runtime:** Proved the adoption fault refusal in one call

- **runtime:** Recorded the fault sink write attempt

- Dropped the two dead exports

- **knowledge:** Align connect OCC assertions with the 0.18 responder

- **knowledge:** Rustfmt the connect OCC assertions

- **runtime:** Prove the prune replay deletes nothing

- **sqlite:** Keep the destination refusal propagation defense

- **runtime:** Remove the product adoption tool

- **runtime:** Prove a recorded chain fault beats the resolver's retirement

- **runtime:** Prove knowledge adoption over a signed loopback session

- **runtime:** Restore rustfmt formatting in the loopback tests

- **runtime:** Assert adoption port absence and fresh-key idempotency

- **runtime:** Keep deliberate draft assertions testing draft

- **runtime:** Prove the served judgment on every deliberation branch

- **loopback:** Assert branch verdicts and judgment identity determinism

- Apply cargo fmt to judgment sources

- **runtime:** Route peer-owner to a collection the knowledge face does not serve

- **history:** Replay a prune's outcome across a reopened database

- **spi:** Pin the settle deadline to the call start, not the commit

- **spoke:** Pin the bounded settle wait on a contended pool

- **spoke:** Prove the settle acquire waits out a short connection hold

- **adoption:** Pin the retired destination occupant to the live occupancy

- **spi:** Anchor the deadline upper bound at the call start

- **loopback:** Cover a retired destination occupant on the signed adoption face

- **spoke:** Prove the pre-BEGIN deadline re-check refuses

- **history:** Index the dedup quota count, and fix the ADR references

- **history:** Drop the unreachable quota-drop warning

- **spi:** Loosen the deliberate deadline slack to 100ms

- **release:** Cover the SemVer checker

- **semver:** Cover every packaged dependency table

- **semver:** Cover tag-time blocking and clean scratch dirs

- **semver:** Cover quoted keys and alias tags

- **release:** Cover the migration guard and document the store contract

- **migrations:** Cover --write-lock and duplicate prefixes


### Documentation

- Record standalone SQLite storage decision and narrow timestamp claims (I-000040, I-000038, I-000039, I-000035)

- Describe the busy timeout and rollback-journal contention accurately

- Correct SQLITE_BUSY_SNAPSHOT cause and pipe freshness metadata failures

- **adr:** Record the mindcore-spi capability boundary decision

- **adr:** Correct the four may-fix claims in the capability-boundary ADR

- **adr:** Tighten Status line and Consequences to match shipped types

- **adr:** Drop the invented 'six SPI-owned types' count and spi-* prefix

- **adr:** Give the borrowed-transaction seam record the implemented shape

- Record the mutable pre-release migration policy

- **storage:** Mark cross-commit database compatibility unsupported and untested

- **adr:** Record the executor-independent deadline timer

- **mindcore-spoke:** Record capture/update receipt retention parity

- Align the vector-cache migration and retention statements

- **changelog:** Name the identity-retirement entry

- **mindcore-sqlite:** State the retirement quiesce contract at the storage layer

- **adr:** Name the supported identity rotation entry

- **adr:** State the real test-only observability boundary

- **mindcore-runtime:** Correct Fixture::open schema-source comment

- Recreate a store only when open refuses it

- Recreate a store only for a migration mismatch

- **knowledge:** Capture store bootstrap and replay-decision patterns

- **specs:** Describe the store schema the migration creates

- **adr:** Record why the absorb decision log lives in memory_journal

- **pattern:** State the marker's second transaction and the retry repair

- **readme:** Match the Checks list to the CI steps

- Align the store specs with the protocol schema and make README checks fail fast

- Restate the knowledge-only ports and complete the store-schema page

- Name the real source of the sqlx-cli version

- **knowledge:** Drop the deleted settlement fixture path

- **knowledge:** Capture the trigger-preimage pattern and its cost-contract traps

- **spec:** Record the adoption anchor contract and the single parser

- State the SPI boundary's surviving half and the replay gap's actual range

- State which CAS base compares the column against the payload

- Align the lifecycle contracts with what the code actually enforces

- **knowledge:** Capture per-principal serving routing

- **adr:** Correct implemented ADRs against HEAD and record principal routing

- **adr:** Apply QC findings on routing and serving claims

- **adr:** Name the assembly as what a per-principal surface duplicates

- **knowledge:** Capture implemented-ADR currency

- **spoke:** State the route-builder refusal accurately

- **runtime:** State the one-collection rule where the route map is declared

- **knowledge:** State the one-collection-per-principal rule

- **changelog:** Record the per-principal route map

- State the drift check, the SPI amendment and the replay head the code actually enforces

- State the served failure message, the trigger cost cost and the anchor reader

- **knowledge-base:** Merge the two adoption-anchor summaries into one

- **knowledge:** Record how to prove contention rather than generic failure

- **knowledge:** Each race pins its own reject, and the seam is the only route to the predicate

- **knowledge:** Describe the retain race's scored disjunction, not a single reject

- **knowledge:** A replay floor gates the read before checkpoint selection

- **knowledge:** A rehearsal asserts on read-back state, not return values

- **adr:** Ground capability decisions in shipped contracts

- **adr:** Own the record-extension decision instead of deferring it downstream

- **adr:** Correct contract rationale and cite source

- **adr:** Distinguish wire round trips from SQLite storage

- **adr:** Clarify extension handling in the schema decision

- **specs:** Put principal routing on the required skeleton

- **specs:** Keep routing behaviour out of the location list

- **knowledge:** Crystallize advertise-only-what-is-installed

- **runtime:** Document adoption and assert its advertisement

- **specs:** Correct route-map citation and narrow the wire invariant

- Served transfer in README, recorded_failure substitution documented

- **transfer:** Correct the served op count and two import-identity claims

- **specs:** Promote behavior contracts out of code comments

- **knowledge:** Promote planner, sqlx and fixture notes out of code comments

- **corpus:** Address QC findings on promoted comment homes

- **corpus:** Correct promoted facts flagged by PR review

- **corpus:** Scope staging absence, expiry sweep and listing cost

- **corpus:** Complete the sweep triggers and the revision materialization claim

- **specs:** Name the protocol adoption_anchor and the put gate

- **task-4:** Correct anchor-producer, scope-id and put-decode claims

- Align specs, README and CHANGELOG with knowledge.adopt

- Correct adoption replay and destination-identity claims

- **specs:** Name the revision carrier and return the SPI result directly

- **specs:** Link the judgment owner and correct the ordering comment

- **specs:** Scope the deadline no-write guarantee to the pre-handoff check

- **spi:** Scope the settlement deadline check to the pre-handoff moment

- State the adoption destination break and its assembly refusal

- **adoption:** Align the raced re-read and the anchor bound with the code

- **adoption:** Name KNOWLEDGE_ENTRY_NOT_FOUND for the destination re-read

- **adoption:** Correct the destination default and the anchor-bound fault

- **adoption:** Record permitted occupancy disclosure and qualify the shared slot

- **history:** Record the durable prune dedup across specs and a decision record

- **history:** An unsettled claim does not prove the prune never ran

- **history:** Separate observable history from an unobservable prune outcome

- **history:** The floor reports current history, not what the request did

- Bound the settlement wait in spec, deadline ADR and changelog

- **changelog:** Narrow the deadline guarantee to an observed expiry

- **spec:** Scope the settle deadline refusal to the observation points

- **specs:** State the uniform concealment invariant on both served faces

- **specs:** Name the destination read as the retired occupant's route

- **specs:** State the observable occupancy sequence and narrow the prune migration

- **adr:** Attribute the settle connection bound to the spoke binding

- **history:** The dedup bound is per collection, not per surface

- **history:** Attribute both service compositions to lib.rs

- **store:** Describe history_dedup's two-column identity in the migration

- **history:** The quota refusal is the caller's own, not the namespace's

- **history:** Say unparsable dedup keys share the unknown bucket

- Add bilingual README and usage docs

- Address review findings

- Clarify empty carrier state and version source

- Drop remaining SPOKE version references from crate comments

- **adr:** Record the release pipeline decision

- **adr:** Release notes come from the committed changelog

- **adr:** A missing changelog section tags nothing

- **adr:** A release prepends a changelog section

- **adr:** Build metadata is refused and a re-dispatch keeps the branch

- **adr:** Name how a release is rebuilt on a newer main

- **adr:** Re-dispatch only labels the open release pull request

- **release:** Align the ADR with the shipped publish path

- **release:** State the SemVer, storage and release contracts

- **semver:** Record the 0.18.1 floor the manifests declare

- **release:** Document trusted publishing and clarify the policy scope

- **release:** Explain the lock gate and the tag-before-upload order


### Fixed

- **mindcore-spoke:** Close task-1 review findings F1-F6

- **mindcore-spoke:** Instant-aware grant expiry and original-request digest

- **mindcore-spoke:** Restore the revoked half of grant liveness

- **mindcore-spoke:** Macro-check the record placement read too

- **mindcore-spoke,mindcore-sqlite:** Close settle-adapter QC wave A-1..A-4

- **mindcore-spoke:** Parse the pinned review-decision and fence-target wire shapes

- **mindcore-spoke:** Treat explicit null content_override as absent

- **mindcore-base:** Clear clippy -D warnings on ReceiptRead/PlacementSelection

- **mindcore-spoke:** Advance recall paging past byte-budget overflow; escape front matter

- **mindcore-spoke:** Escape space_id in projections; assert updated_by injection

- **mindcore-sqlite:** Settle pending receipts past lease expiry

- **mindcore-spoke:** Let expired-lease retries reach the settle takeover

- **mindcore-base:** Bound extension maps by key grammar, not value shape

- **mindcore-sqlite:** Refuse undecodable pending content and negative receipt counts

- **mindcore-sqlite,mindcore-spoke:** Strict reflection decode survives legacy rows (I-000053, I-000054)

- **mindcore-spoke:** Persist-row lifecycle gate, by-id concealment, tombstoned delete (I-000056, I-000050, I-000059)

- **mindcore-spoke:** Reject cognition_filter at request boundaries, charge content cognition bytes (I-000055, I-000061)

- **mindcore-spoke,mindcore-base:** Persist lease takeover, reject float belief order (I-000057, I-000036)

- **mindcore-sqlite:** Stamp takeover lease at claim instant (I-000057 review)

- **mindcore-spoke:** Lazy recall budget walk; test gaps from plan QC tri (QC1-02/QC2-001, QC1-01/04/05/03/06, QC2-002)

- **mindcore-spoke:** Withhold by-ID reads before content selection

- **mindcore-spoke:** Admit the bound knowledge collection to its caller

- **mindcore-spi:** Revalidate cited evidence, keep replay outcomes and precheck the publisher

- **mindcore-spi:** Revalidate cited records on refusal and keep replays pending

- **mindcore-spi:** Gate the carrier write on its own authority and deadline

- **mindcore-spi:** Bound provider calls by the request deadline

- **mindcore-spi:** Report a fresh capture-only absorb without reading it back

- **mindcore-spoke:** Report unconfirmed publication or settlement as uncertain

- **mindcore-sqlite:** Keep the grant batch read inside the trait and skip orphans

- **mindcore:** Prove D12 query-shape independence and correct migration/ADR claims

- **mindcore-sqlite:** Keep the stored created_at in the knowledge update payload

- **mindcore-spi:** Clamp the request timeout so the deadline always exists

- **mindcore-spi:** Report a pending replayed candidate without a review read

- **mindcore:** Classify post-staging failures as uncertain and drop dead seams

- **mindcore-sqlite:** Project full DTO reads from one read snapshot

- **mindcore:** Gate the cognition row writer and pin the exported read

- **sqlite:** Keep the served collection out of knowledge put refusals

- **mindcore-sqlite:** Close plan-QC findings F1-F5 on the served knowledge face

- **mindcore-runtime:** Refuse an unsupported host admission as NotAuthorized

- **mindcore-runtime:** Advertise the closed tool argument shapes

- **mindcore-runtime:** Keep recall admission independent of the deliberation route

- **mindcore-spoke:** Keep an unauthorized knowledge slot out of recall's authorization

- **mindcore-runtime:** Advertise the pinned cognition schema instead of an invalid $ref

- **mindcore-runtime:** Close plan-QC findings F1-F6 on the served surface

- **mindcore-sqlite:** Require integral vector keys and representable dimensions

- **mindcore-spi:** Bind the vector warm to the settled revision

- **mindcore-spi:** Keep recall caches behind the final authorization

- **mindcore-spi:** Bind recall release and fills to one boundary

- **mindcore-spoke:** Reserve the recall write before reauthorization

- **mindcore:** Apply disclosure to the knowledge slot and prune tombstoned vectors

- **mindcore-sqlite:** Normalize the cognition module an append re-encodes

- **mindcore-runtime:** Classify tool refusals by retry class and own policy code

- **mindcore-sqlite:** Provision the space and its first grant in one transaction

- **mindcore-spi:** Record an absorb Pending decision durably

- **mindcore-spoke:** Fail malformed absorb decisions closed

- **spoke,sqlite:** Key the absorb marker read by receipt alone

- **spi:** Blame an invalid caller context on the caller, not the reasoner

- **spi:** Record the pending decision a replay could not

- **spoke:** Report a refused write as contention, not InternalError

- **spi:** Record the whole receipt candidate list on a retry repair

- **mindcore-spoke:** Keep write contention in the retryable pre-commit class

- **mindcore-spi:** Record a replay repair only for a wholly pending receipt

- Index the principal grant scan and correct the README and CHANGELOG claims

- Make the principal the driving key of both grant reads

- A replay never writes the absorb decision marker

- **knowledge:** Refuse an unrepresentable revision and a contradicted gap

- **knowledge:** Prove a replay gap by position instead of row count

- **knowledge:** Harden the supersede CAS, marker reads and the anchor parser

- **knowledge:** Close QC fix wave 1 on adoption

- **knowledge:** Adopt by the anchor revision and correct the lifecycle docs

- **knowledge:** Bound the list over live rows and record the SPI dependency

- **knowledge:** Prove the replay gap by position and index the live list

- **knowledge:** Decide the superseded refusal before decoding the payload

- **serving-routing:** Select the carrier from the request's holder

- **spoke:** Keep one destination collection per principal route

- **spoke:** Refuse a repeated destination collection without naming it

- **knowledge:** Keep a storage failure's driver text off the served face

- **knowledge:** Refuse a non-array records member instead of aborting; correct the anchor builder's two roles

- **sqlite:** Classify the over-bound list refusal and pin the contention message

- **knowledge:** Export PruneReport and prove retention by behaviour

- **knowledge:** Probe the prune boundary in constant work

- **knowledge:** Set the history floor above the deleted checkpoint

- **knowledge:** Guard the history floor as an integer and name it correctly

- **spoke:** Withhold unsettled subjects and measure the header chunk

- **spoke:** End a gapped import and screen the source export

- **transfer:** Freeze the staged result and withdraw the gap rule

- **transfer:** Serve receipt polling, recheck adoption at activation, sweep expiry

- **transfer:** Name an expired import to a late chunk

- **transfer:** Decide import expiry by persisted state

- **transfer:** Terminal imports do not expire

- **runtime:** Close the adoption QC findings

- **runtime:** Kept the adoption fault diagnostic from panic

- Unknown recorded reject is terminal, routing page merged, mind-model names CallerId

- **spoke:** Closed the ten transfer-surface review findings

- **transfer:** Persist export expiry, index the reclaim, seal the typed encoding

- **transfer:** Keep explicit nulls through the seal, tighten the token screen

- **transfer:** Refuse explicit null content instead of changing it

- **transfer:** Screen only the lossy null slots

- **adoption:** Return adopted_revision on a repeat conflict

- **spi:** Classify the Connect create-race refusal and tighten adoption docs

- **history:** Hold the replayed payload to the admitted scope

- **runtime:** Validate the adopted scope id and keep retirement faults

- **runtime:** Honour the admitted destination selection and refuse unservable terminals

- **runtime:** Finish the F-001/F-002 guards and their signed cases

- **spi:** Gate the settlement on the deadline after the projection

- **runtime:** Adopt into the knowledge face's collection, not the route map

- **adoption:** Bound the stored anchor revision and classify the raced re-read

- **adoption:** Answer occupancy for a hidden destination occupant

- **knowledge:** Stop disclosing the hidden successor id in a create-only refusal

- **history:** Decode a dedup outcome only in the shape this module writes

- **spi:** State the deadline boundary and derive the hand-off bound

- **spi:** Qualify the deadline boundary and anchor its test on the reasoner

- **history:** Answer the one absence for a retired or hidden prune target

- **adoption,specs:** Address plan QC findings F-001..F-003

- **adoption:** Answer occupancy for a retired destination row

- **adoption:** End the destination-read borrow with a block scope

- **runtime:** Namespace the prune dedup record and bound each namespace

- **history:** Key dedup rows by column, not by a framed string

- **runtime:** Reclaim expired history dedup rows before claiming

- **history:** Bound prune dedup by principal, not by wall clock

- **history:** Report a prune outcome the quota refused to retain

- **history:** Share one quota for odd keys, and record only into a claim

- **spoke:** Read rows frozen before the 0.18.1 gates

- **release:** Strict SemVer, exact label gate, rerun-safe tagging

- **release:** Allow leading zeros in alphanumeric prerelease identifiers

- **release:** Fetch the release branch before the leased push

- **release:** Preserve curated notes, fail loud on missing sections

- **release:** Build release notes from the merged commit

- **release:** Read release notes from the committed changelog

- **release:** Prepend changelog sections, validate body before tagging

- **release:** Always land a changelog body and clean the scratch dir

- **deps:** Keep the spoke cohort on the 0.18.1 floor

- **release:** Ship the license text with each published crate

- **release:** Ignore alias tags when choosing the baseline

- **release:** Ignore alias tags when choosing the baseline

- **semver:** Check every packaged dependency table for a version

- **semver:** Reject leading zeros in version identifiers

- **semver:** Unquote TOML keys before dependency checks

- **semver:** Keep target table labels valid TOML after unquoting

- **ci:** Build the sqlx fixture from every migration

- **release:** Stage the bumped member manifests in the release PR

- **release:** Lock new migrations and keep the token out of build scripts

- **release:** Refuse to upload after the verification build changes tracked files

- **release:** Require the migration lock to cover the tagged commit

- **release:** Match the transient registry failures cargo reports

- **release:** Bump internal path-dependency versions with the workspace

- **release:** Keep the rest of the line when rewriting a dependency

- **ci:** Build the sqlx workspace for the API diff

- **semver:** Classify the API diff by exit status

- **release:** Isolate publish credentials and complete the tag gates

- **release:** Isolate verification builds from publish credentials


### Internal

- Initialize Morning Star harness ([#1](https://github.com/42ch-dev/mindcore/issues/1))

- Crystallize borrowed-tx repository + shared-schema mapping pattern (settle-repo compound)

- Crystallize two-phase adapter pattern (settle-adapter compound)

- **iteration:** Close iter003-settle — specs/ADR promotion

- Print sqlx cache drift before failing the freshness step

- Order sqlx cache freshness first and pin actions (I-000051, I-000052, I-000037)

- **mindcore-spi:** Lock tokio dev-dependency for the SPI adapter proof

- **mindcore-spi:** Rustfmt line-wrap in mock adapter test

- **iteration:** Close v06-spoke017-serve — specs/ADR promotion

- **iteration:** Close v07-store-protocol-schema — specs/ADR promotion

- **iteration:** Close 008-knowledge-lifecycle — promote the lifecycle spec and ADR, capture two patterns

- **iteration:** Close 009-serving-router — specs promotion

- **iteration:** Close 010-retention-and-shared — history floor ADR

- **comments:** Classify non-doc comments into declared shapes

- **comments:** Label observations as notes

- Gate the corpus through the pinned CLI

- **spoke:** Pin 0.18.0 and compile every target

- Refuse below-floor replays as HistoryTruncated

- Serve history over the routed store

- Admit before keep bound, guard public prune zero-keep, typed snapshot envelope

- Bound embedding dimension by the JCS safe integer range

- Split the dimension boundary test by pointer width

- Compose the history face and advertise it

- Prove the history face over a signed loopback session

- Publish the served history face and its replay projection

- State the runtime dedup surface and its residual window

- Qualify the adoption retry outcome

- **history:** Keep the served wire shape in one spec

- **history:** Scope the local disclosure invariant to ordinary reads

- **spoke:** Pin 0.18.1 and keep the IR timestamp gate strict

- **release:** Keep review edits on release re-dispatch

- **release:** Name the lookup step for what it does

- **release:** Leave an open release PR's title and body alone
