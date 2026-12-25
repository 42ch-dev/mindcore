# For agents

You are working **in** this repository, not embedding the library. This page is the operational
entry: layout, checks, and documentation conventions. User-facing usage lives in
[Quick start](quickstart.md), [Concepts](concepts.md) and [Serving a surface](serving.md).

## Repository map

| Path | Contents |
| --- | --- |
| `crates/mindcore-base` | Domain types, IR, cognition derivation; no I/O |
| `crates/mindcore-spi` | Workflow contracts and provider seams |
| `crates/mindcore-sqlite` | SQLite store, scoped ports, embedded migrations |
| `crates/mindcore-runtime` | Mind facade, workflow composition and Connect surface assembly; carries the knowledge (`src/knowledge`) and spoke (`src/spoke`) modules as additive Cargo features (`knowledge`, `spoke`, `deliberation`, `serving`; default `spoke` + `deliberation`) |
| `crates/mindcore-daemon` | Unix-socket SPOKE host |
| `crates/mindcore-nshm` | Public typed `"mindcore"` Native Shell module over the facade; the only in-process TypeScript-host form |
| `crates/mindcore-reference` | Host-side rendering reference and probe |
| `crates/mindcore-consumer-tests` | External consumer journeys |
| `.agents/specs/` | Normative architecture and data contracts |
| `.agents/adr/` | Decision records, one decision per file |
| `.agents/knowledge/` | Reusable implementation patterns |
| `fixtures/` | Versioned wire fixtures used by tests |
| `.mstar/` | Local harness state; gitignored |

Process artifacts stay under `.mstar/`; results under `.agents/` are tracked and shared.

## Checks

Use the checks CI actually runs:

```sh
cargo fmt --all -- --check
SQLX_OFFLINE=true cargo clippy --locked --workspace --all-targets -- -D warnings
SQLX_OFFLINE=true cargo test --locked --workspace
node --test tooling/ci/*.test.mjs
(cd fixtures/native-shell-consumer && SQLX_OFFLINE=true nsh check && SQLX_OFFLINE=true nsh test)
```

The `nshm` fixture lane is required by the CI aggregate. Use the Native Shell CLI version pinned by
`.github/workflows/ci.yml`; the lane checks and tests the consumer fixture without deploying it.

CI also checks the additive feature matrix: `mindcore-runtime` builds with
`--no-default-features --features knowledge`, `--features spoke` and `--features serving`, and
with its default features; `mindcore-nshm` builds with its default (persistence-only) features and
with `--features deliberation`. The `knowledge` and `spoke` closures must stay free of the optional
dependencies those features exist to exclude.

`tooling/ci/test-supervisor.sh` bounds CI test execution and captures diagnostics before
terminating a hung process tree. CI builds workspace tests with `--no-run` under a separate
compile budget, then runs the unchanged suite under its own execution deadline. Fix hangs at the
owning test or synchronization boundary; do not skip a test or extend the deadline as a waiver.

The SQLx offline cache is compiled into `mindcore-sqlite`. Refresh it only when the query or
migration surface changes. This is the check CI runs: the loop applies every migration in
`crates/mindcore-sqlite/migrations/` in order — a query against a table an appended migration adds
must be checked against the full embedded schema — then regenerates the cache and fails on any
drift. Install `sqlx-cli` at the `sqlx` crate version the workspace resolves (`cargo metadata
--locked`), as CI does. The migration contract itself is owned by
[storage compatibility](storage-compatibility.md).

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

To watch the story end to end:

```sh
cargo run --locked -p mindcore-sqlite --example iteration_01
```

The delivered contract is documented in `.agents/specs/architecture/mind-model.md`.

## Documentation conventions

- `README.md` is English; `README.zh-CN.md` is its Chinese translation. Change both in the same
  change and keep the language switcher links intact.
- Everything under `docs/` is English and follows Diátaxis: tutorials, how-to guides, reference
  and explanation. Do not duplicate the specs; link to them.
- `docs/assets/architecture.svg` is the generated architecture diagram. Its Archify source is
  `docs/assets/architecture.archify.json`. Run Archify `finalize` to an untracked
  `docs/assets/architecture.html`, then export the light/dark SVG from the viewer; only the source
  JSON and the SVG are tracked.
- Do not restate `CONTRIBUTING.md` or `CHANGELOG.md` in the README.

## Decisions and specs

A change that picks one option among real alternatives — a type boundary, a persistence choice, a
dependency — records an ADR under `.agents/adr/`. Changing the schema, a write path or the carrier
shape carries the obligations listed in `.agents/specs/architecture/mind-model.md` § Change
obligations.

## Harness

Morning Star owns this repository's process state. Only `project-manager` sets a plan `Done`;
implementers set `InReview`. Plan, workflow and iteration state resolve through
`mstar path resolve`, never through a path composed from the current worktree.
