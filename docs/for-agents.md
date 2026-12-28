# For agents

This page is for agents working **in** this repository, not embedding the library. It lists the repository layout, CI checks, and documentation conventions. For user-facing usage, read [Quick start](quickstart.md), [Concepts](concepts.md), and [Serve a peer](serving.md).

## Repository map

The repository groups its code, checks, and contracts into these areas:

- `crates/` holds the workspace crates. Read the root `Cargo.toml` for the live member list and `PUBLISHABLE` in `tooling/semver/check.mjs` for the crates that publish to crates.io. `mindcore-embed` and `mindcore-embed-nshm` are outer runtime-adapter and Native Shell module crates; no core crate depends on them.
- `apps/` holds reference applications built on Native Shell and `mindcore-nshm`, including Mind Viewer.
- `tooling/` holds CI and release gates, including the migration lock, SemVer checker, and docs-only classifier. `fixtures/` holds versioned wire fixtures used by tests.
- `docs/` holds the English Diátaxis user guides.
- `.agents/` holds tracked results (specs, ADRs, and knowledge) shared across clones. `.mstar/` holds local Morning Star process artifacts and stays gitignored.

## Mind Viewer

`apps/mind-viewer` is a reference living workbench built on Native Shell, `mindcore-nshm`, and the shared `mindcore-embed` module (`mindcore-embed-nshm`).

- Read the [Mind Viewer specification](../.agents/specs/applications/mind-viewer.md) for its architecture, consent tiers, UI contracts, and `mindcore-embed` boundaries.
- `tooling/ci/viewer-imports.mjs` enforces the import, capability, and dependency rules in CI. Run it with `bun tooling/ci/viewer-imports.mjs apps/mind-viewer`.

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

CI also checks the embed adapter crates: `cargo check` and `clippy` cover `mindcore-embed` feature combinations and `mindcore-embed-nshm`, an explicit `nextest` run covers both crates, and a `cargo tree` red line asserts that no core crate closure contains `mindcore-embed`, `mindcore-embed-nshm`, `ureq`, `reqwest`, `hyper`, or `rustls`.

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

When you change the runtime facade or the Native Shell module, keep the shipped contracts in these specs intact instead of restating them here:

- [`facade.md`](../.agents/specs/architecture/facade.md) defines the runtime facade surface, unified `MindFrame` reads, search, and capture provenance.
- [`knowledge-layered-read-contract.md`](../.agents/specs/architecture/knowledge-layered-read-contract.md) defines layered Knowledge reads, `recall_context` packing, and retired and history reads.
- [`native-shell-module.md`](../.agents/specs/architecture/native-shell-module.md) defines the Native Shell module and its mirrored client and handle methods.
- [Storage compatibility](storage-compatibility.md) defines settlement, transaction, and publisher-mode guarantees.

## Morning Star process state

Morning Star owns this repository's process state. Only `project-manager` sets a plan to `Done`. Implementers set `InReview`. Resolve plan, workflow, and iteration state through `mstar path resolve`, never through a path composed from the current worktree.
