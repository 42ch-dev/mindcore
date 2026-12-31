# For agents

This page is for agents working **in** this repository, not embedding the library. It lists the repository layout, CI checks, and documentation conventions. For user-facing usage, read [Quick start](quickstart.md), [Concepts](concepts.md), and [Serve a peer](serving.md).

## Repository map

The repository groups its code, checks, and contracts into these areas:

- `crates/` holds the workspace crates. Read the root `Cargo.toml` for the live member list and `PUBLISHABLE` in `tooling/semver/check.mjs` for the crates that publish to crates.io.
- `apps/` holds reference applications built on Native Shell and `mindcore-nshm`, including Mind Viewer.
- `tooling/` holds CI and release gates, including the migration lock, SemVer checker, and docs-only classifier. `fixtures/` holds versioned wire fixtures used by tests.
- `docs/` holds the English Diátaxis user guides.
- `.agents/` holds tracked results — specs (`.agents/specs/`), ADRs (`.agents/adr/`), knowledge (`.agents/knowledge/`), decisions (`.agents/decisions/`), and project-local skills (`.agents/skills/`) — shared across clones. `.mstar/` holds local Morning Star process artifacts and stays gitignored.

## Mind Viewer

`apps/mind-viewer` is a reference workbench built on Native Shell and `mindcore-nshm`, with optional embeddings from the `"mindcore-embed"` module (`mindcore-embed-nshm`).

- Read the [Mind Viewer specification](../.agents/specs/applications/mind-viewer.md) for its architecture, consent tiers, UI contracts, and `mindcore-embed` boundaries.
- [`apps/mind-viewer/DESIGN.md`](../apps/mind-viewer/DESIGN.md) defines the single light theme contract (no `DESIGN.dark.md`). Validate changes with `mstar-harness lint apps/mind-viewer --type design-md`.
- `tooling/ci/viewer-imports.mjs` enforces the import, capability, and dependency rules in CI. Run it with `bun tooling/ci/viewer-imports.mjs apps/mind-viewer`.

## Checks

Run these local checks to cover what CI runs:

```sh
cargo fmt --all -- --check
node tooling/semver/check.mjs --static
node tooling/migrations/check.mjs
SQLX_OFFLINE=true cargo clippy --locked --workspace --all-targets -- -D warnings
SQLX_OFFLINE=true cargo clippy --locked -p mindcore-nshm --features deliberation --all-targets -- -D warnings
SQLX_OFFLINE=true cargo test --locked --workspace
SQLX_OFFLINE=true cargo test --locked -p mindcore-nshm --features deliberation
SQLX_OFFLINE=true cargo test --locked -p mindcore-embed -p mindcore-embed-nshm
SQLX_OFFLINE=true cargo test --locked -p mindcore-cli
node --test tooling/ci/docs-only.test.mjs tooling/ci/workflows-concurrency.test.mjs tooling/ci/affected.test.mjs tooling/ci/viewer-oracle.test.mjs
node --test tooling/semver/check.test.mjs tooling/migrations/check.test.mjs tooling/release/reconcile-intents.test.mjs
bun test tooling/ci/viewer-imports.test.mjs
bun tooling/ci/viewer-imports.mjs apps/mind-viewer
bun test fixtures/viewer-loopback-provider/responder.test.mjs
mstar-harness lint .agents/specs --type specs
mstar-harness lint .agents/adr --type adr
mstar-harness lint --type decisions
mstar-harness lint --type repo-skills
mstar-harness lint apps/mind-viewer --type design-md
mstar-harness audit health
mstar-harness audit drift --include-decisions
(cd fixtures/native-shell-consumer && SQLX_OFFLINE=true nsh check && SQLX_OFFLINE=true nsh test)
```

Note that `viewer-imports.test.mjs` runs under Bun rather than `node --test`, so the CI test list names the Node test files explicitly.

CI's `tests` lane executes unit and integration tests with `cargo nextest run --profile ci` in two disjoint partitions (narrowed to affected packages on pull requests and merge queue entries through `tooling/ci/affected.mjs`) and runs doctests separately with `cargo test --doc`. It runs `mindcore-nshm --features deliberation` and the `mindcore-embed` and `mindcore-embed-nshm` suites in separate nextest invocations because the default workspace run skips their feature-gated or outer tests. CI's `windows` lane runs `cargo test --locked -p mindcore-cli` and `cargo test --locked -p mindcore-sqlite --tests`. CI's `tooling` and `corpus` lanes also run the migration, SemVer, and release script tests under `tooling/`. The `corpus` lane runs `tooling/release/release.test.mjs` with `REQUIRE_GIT_CLIFF=1` and `git-cliff` installed, plus `mstar-harness lint` for `specs`, `adr`, `decisions`, `repo-skills`, and `design-md`; the pinned CLI version lives in `.github/workflows/ci.yml`.

On pull requests and merge queue entries, pure documentation changes (the allowlist in `tooling/ci/docs-only.mjs`, checked by `tooling/ci/docs-only-gate.sh` from the base commit) skip the `lint`, `tooling`, `tests`, `nshm`, and `windows` lanes. The `rust` aggregate check requires all five lanes to succeed or to be skipped behind a proven docs-only verdict. The `corpus` lane runs on every event, including documentation-only pull requests.

The CI `nshm` lane runs `nsh check` and `nsh test` in parallel legs in `fixtures/native-shell-consumer`. Use the Native Shell CLI version pinned by `NSH_VERSION` in `.github/workflows/ci.yml`. That lane checks and tests the consumer fixture without deploying it.

CI also builds the additive feature matrix:

- `mindcore-runtime` builds with `--no-default-features --features knowledge`, with `--no-default-features --features spoke`, with `--no-default-features --features serving`, and with its default features. It also compiles the knowledge-only and spoke-only test targets with `cargo test --no-run`.
- `mindcore-nshm` builds with `default = []` (which includes the pull-based `absorbStep` and `absorbAnswer` Reasoner bridge) and with `--features deliberation` (which adds `deliberate`, `deliberateStep`, `deliberateAnswer`, and the Rust-only `MindcoreClient::set_providers`).

The `knowledge` and `spoke` dependency closures must stay free of the optional dependencies those features exclude, and `mindcore-nshm`'s default closure must stay free of `spoke-connect` and `libp2p`. The `windows` lane also checks `mindcore-cli`'s normal dependency closure for `spoke-connect`, `libp2p`, and `tokio` and fails if any of them appears.

CI checks `mindcore-embed` feature combinations and `mindcore-embed-nshm` with `cargo check`, `clippy`, and `nextest`. A `cargo tree` check fails CI if a core crate closure (`mindcore-base`, `mindcore-spi`, `mindcore-sqlite`, `mindcore-runtime`, `mindcore-nshm`, or default-feature `mindcore-cli`) contains `mindcore-embed`, `mindcore-embed-nshm`, `ureq`, `reqwest`, `hyper`, or `rustls`.

`tooling/ci/test-supervisor.sh` bounds CI test execution and captures diagnostics before terminating a hung process tree. CI compiles the selected tests with `--no-run` under a separate compile budget, then runs them under nextest with its own execution deadline. Fix hangs at the owning test or synchronization boundary. Do not skip a test or extend the deadline as a waiver.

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

The repository keeps a four-layer tracked corpus under `.agents/`:

- `{SPECS_DIR}` (`.agents/specs/`) holds current-state system and application specifications.
- `{ADR_DIR}` (`.agents/adr/`) records one option chosen among real alternatives (such as a type boundary, a persistence choice, or a dependency).
- `{KNOWLEDGE_DIR}` (`.agents/knowledge/`) captures reusable operational and engineering knowledge.
- `{DECISIONS_DIR}` (`.agents/decisions/`) holds decision rules, tradeoff principles, subsystem goals, autonomy tiers, and boundary precedents.

[`.agents/skills/project-decision/SKILL.md`](../.agents/skills/project-decision/SKILL.md) is the fixed zero-CLI static router into those decision rules. Maintain the corpus with the self-regulating audit commands:

- `mstar-harness audit health` checks corpus health.
- `mstar-harness audit drift --include-decisions` checks drift against Git history (including decisions).
- `mstar-harness audit decision-eval init|lint|score` manages decision evaluation fixtures and scoring.

When a change alters the schema, a write path, or the carrier shape, follow the rules in [Change obligations](../.agents/specs/architecture/mind-model.md#change-obligations).

## Public API invariants

When you change the runtime facade or the Native Shell module, keep the shipped contracts in these specs intact instead of restating them here:

- [`facade.md`](../.agents/specs/architecture/facade.md) defines the runtime facade surface, unified `MindFrame` reads, search, and capture provenance.
- [`knowledge-layered-read-contract.md`](../.agents/specs/architecture/knowledge-layered-read-contract.md) defines layered Knowledge reads, `recall_context` packing, and retired and history reads.
- [`native-shell-module.md`](../.agents/specs/architecture/native-shell-module.md) defines the Native Shell module, its client and handle methods, and its pull-based Reasoner bridge.
- [`embedding-vector-store.md`](../.agents/specs/data/embedding-vector-store.md) defines canonical embedding identities, vector cache schemas and freshness, `reindex_vectors` and auto-fill behavior, and identity retirement.
- [Storage compatibility](storage-compatibility.md) defines settlement, transaction, and publisher-mode guarantees.

## Morning Star process state

Morning Star owns this repository's process state. Only `project-manager` sets a plan to `Done`. Implementers set `InReview`. Resolve plan, workflow, and iteration state through `mstar path resolve`, never through a path composed from the current worktree.
