# For agents

This page is for agents working **in** this repository, not embedding the library. It lists the repository layout, CI checks, and documentation conventions. For user-facing usage, read [Quick start](quickstart.md), [Concepts](concepts.md), and [Serve a peer](serving.md).

## Repository map

The table lists the main directories in the workspace.

| Path | Contents |
| --- | --- |
| `crates/mindcore-base` | Domain types, IR, and cognition derivation, with no I/O |
| `crates/mindcore-spi` | Workflow contracts and provider interfaces |
| `crates/mindcore-sqlite` | SQLite store, scoped ports, and embedded migrations |
| `crates/mindcore-runtime` | Mind facade, workflow composition, and Connect serving API assembly. Includes `knowledge` (`src/knowledge`) and `spoke` (`src/spoke`) as additive Cargo features (`knowledge`, `spoke`, `deliberation`, and `serving`, with defaults `spoke` and `deliberation`) |
| `crates/mindcore-daemon` | Unix-socket SPOKE host |
| `crates/mindcore-nshm` | Public typed `"mindcore"` Native Shell module over the facade. This is the only in-process TypeScript-host form |
| `crates/mindcore-cli` | Public standalone CLI, stdio JSON-RPC 2.0 MCP server, and embedded `SKILL.md` (`mindcore` binary) |
| `crates/mindcore-reference` | Host-side rendering reference and probe |
| `crates/mindcore-consumer-tests` | External consumer journeys |
| `apps/mind-viewer` | Reference Mind Viewer application built on Native Shell |
| `apps/mind-viewer/ext/folder-source` | App-owned private `mind-viewer-folder-source` workspace member (`publish = false`) |
| `tooling/` | CI gates, migration lock checker, SemVer checker, and release scripts |
| `.agents/specs/` | Normative architecture and data contracts |
| `.agents/adr/` | Decision records, one decision per file |
| `.agents/knowledge/` | Reusable implementation patterns |
| `fixtures/` | Versioned wire fixtures used by tests |
| `.mstar/` | Local Morning Star state, gitignored |

Process artifacts stay under `.mstar/`. Results under `.agents/` are tracked and shared.

## Checks

Run the checks that CI executes:

```sh
cargo fmt --all -- --check
SQLX_OFFLINE=true cargo clippy --locked --workspace --all-targets -- -D warnings
SQLX_OFFLINE=true cargo test --locked --workspace
SQLX_OFFLINE=true cargo test --locked -p mindcore-cli
SQLX_OFFLINE=true cargo check --locked -p mindcore-nshm --features deliberation
node --test tooling/ci/*.test.mjs
bun test tooling/ci/viewer-imports.test.mjs
bun tooling/ci/viewer-imports.mjs apps/mind-viewer
bun test fixtures/viewer-loopback-provider/responder.test.mjs
(cd fixtures/native-shell-consumer && SQLX_OFFLINE=true nsh check && SQLX_OFFLINE=true nsh test)
```

The CI aggregate requires the `nshm` fixture lane. Use the Native Shell CLI version pinned in `.github/workflows/ci.yml`. That lane checks and tests the consumer fixture without deploying it.

CI also builds the additive feature matrix:

- `mindcore-runtime` builds with `--no-default-features --features knowledge`, with `--features spoke`, with `--features serving`, and with its default features.
- `mindcore-nshm` builds with its default (persistence-only) features and with `--features deliberation`.

The `knowledge` and `spoke` dependency closures must stay free of the optional dependencies those features exclude.

`tooling/ci/test-supervisor.sh` bounds CI test execution and captures diagnostics before terminating a hung process tree. CI compiles workspace tests with `--no-run` under a separate compile budget, then runs the unchanged suite under its own execution deadline. Fix hangs at the owning test or synchronization boundary. Do not skip a test or extend the deadline as a waiver.

### SQLx offline cache

The SQLx offline cache is compiled into `mindcore-sqlite`. Refresh it only when queries or migrations change. Install `sqlx-cli` at the `sqlx` crate version resolved by `cargo metadata --locked`, matching CI. For the migration contract itself, read [Storage compatibility](storage-compatibility.md).

Run this check to apply every migration in `crates/mindcore-sqlite/migrations/` in order, regenerate the cache, and fail on drift. Queries against tables added by appended migrations must be checked against the full embedded schema.

```sh
fixture_dir="$(mktemp -d)"
trap 'rm -rf "$fixture_dir"' EXIT
for migration in crates/mindcore-sqlite/migrations/*.sql; do
  sqlite3 -bail "$fixture_dir/settlement.db" < "$migration"
done
SQLX_OFFLINE=false DATABASE_URL="sqlite://$fixture_dir/settlement.db" \
  cargo sqlx prepare --workspace -- --locked --workspace --all-targets
if [ -n "$(git status --porcelain --untracked-files=all -- .sqlx/)" ]; then
  echo ".sqlx offline cache is stale"
  git status --porcelain --untracked-files=all -- .sqlx/
  exit 1
fi
```

### End-to-end example

Run the bundled example to watch the full workflow:

```sh
cargo run --locked -p mindcore-sqlite --example iteration_01
```

The delivered contract is documented in [`.agents/specs/architecture/mind-model.md`](../.agents/specs/architecture/mind-model.md).

## Documentation conventions

Follow these documentation rules in every change:

- `README.md` is English, and `README.zh-CN.md` is its Chinese translation. Update both in the same change and keep the language switcher links intact.
- Keep everything under `docs/` in English and follow Diátaxis (tutorials, how-to guides, reference, and explanation). Link to the specs instead of duplicating them.
- `docs/assets/architecture.svg` is generated from `docs/assets/architecture.archify.json`. Run Archify `finalize` to create an untracked `docs/assets/architecture.html`, then export the light and dark SVG from the viewer. Track only the source JSON and the SVG.
- Do not restate `CONTRIBUTING.md` or `CHANGELOG.md` in either README.

## Decisions and specs

When a change selects one option among real alternatives (such as a type boundary, a persistence choice, or a dependency), record an ADR under `.agents/adr/`.

When a change alters the schema, a write path, or the carrier shape, follow the rules in [Change obligations](../.agents/specs/architecture/mind-model.md#change-obligations).

## Public API invariants

When you change the runtime facade or the Native Shell module, keep these shipped contracts intact and link to their specs instead of duplicating the prose:

- The unified `MindFrame` carries optional `cognition`, `fact_knowledge`, and `completeness_flags.retrieval_readiness` alongside the hard-rule, retrieval, and completeness fields, and absent optional fields stay omitted on the wire. See [`facade.md`](../.agents/specs/architecture/facade.md) and [`knowledge-layered-read-contract.md`](../.agents/specs/architecture/knowledge-layered-read-contract.md).
- `recall_context` excludes the registered cognition carrier from its packed Knowledge entries and token charge while its snapshot digest still covers every admitted live non-document row, so page cursors and revalidation stay exact.
- `Mind::knowledge_list_retired` and `Mind::knowledge_history_chain` are kernel-native in-process reads (live `knowledge_read`, safe under `ReadOnly` and `SharedSqlite`); the SPOKE wire `HistoryPort` exposes neither.
- `Mind::search` ranks lexically plus by vector when a bound embedder supplies a serving identity and falls back to lexical otherwise; `Mind::search_with_vector` takes an explicit query vector. Both preserve live admission and release revalidation.
- Capture provenance is typed under `extensions.mindcore.provenance_kind` (`document_span`, `conversation_ref`, `manual_note`); non-document anchors carry no file byte span.
- Publisher-less `Mind::update_record` and `Mind::delete_record` settle in pure-SQLite single-transaction mode under both `ReadWrite` and `SharedSqlite`; publisher-bound handles stay `ReadWrite`-only. See [Storage compatibility](storage-compatibility.md).
- Native Shell mirrors those reads and writes (`listRetiredKnowledge`, `knowledgeHistory`, `updateRecord`, `deleteRecord`); see [`native-shell-module.md`](../.agents/specs/architecture/native-shell-module.md).

## Morning Star process state

Morning Star owns this repository's process state. Only `project-manager` sets a plan to `Done`. Implementers set `InReview`. Resolve plan, workflow, and iteration state through `mstar path resolve`, never through a path composed from the current worktree.
