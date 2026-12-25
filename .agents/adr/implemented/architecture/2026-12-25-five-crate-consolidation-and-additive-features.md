# ADR: Consolidate the public surface into five crates and ship the knowledge, SPOKE and deliberation layers as additive Cargo features
Status: implemented — the public cohort is five crates (`mindcore-base`, `mindcore-spi`, `mindcore-sqlite`, `mindcore-runtime`, `mindcore-nshm`); `mindcore-knowledge` and `mindcore-spoke` are merged into `mindcore-runtime` and their layers ship as additive Cargo features
Date: 2026-12-25
Related: `2026-12-05-public-crate-release-boundary.md`, `2026-12-08-mind-access-as-an-nshm.md`, `2026-11-20-storage-ir-layering.md`, `2026-11-27-machine-owned-knowledge-writes.md`, `2026-12-02-generic-core-and-consumer-boundary.md`
Supersedes: `2026-12-05-public-crate-release-boundary.md` (the seven-crate public cohort and the separate `mindcore-knowledge` and `mindcore-spoke` crates: the public cohort is five crates and those two layers are additive Cargo features of `mindcore-runtime`; the public/private boundary for the daemon, reference and consumer-tests, and the release policy, still stand)

## Problem

`2026-12-05-public-crate-release-boundary.md`, as amended by `2026-12-08-mind-access-as-an-nshm.md`,
made seven crates public: `mindcore-base`, `mindcore-spi`, `mindcore-sqlite`, `mindcore-knowledge`,
`mindcore-spoke`, `mindcore-runtime` and `mindcore-nshm`. Two of those — `mindcore-knowledge` and
`mindcore-spoke` — exist only to be consumed by `mindcore-runtime`: no host depends on either
directly, and the runtime re-exports the SPOKE types its own public signatures name. Publishing them
adds two public SemVer surfaces, two more `verify-*`/`publish-*` pairs, two crates.io name claims and
Trusted Publishing registrations, and two more manifests whose internal pins must move on every
release, without adding a consumer-facing capability.

The same boundary also makes the dependency closure all-or-nothing. `mindcore-runtime` is the crate a
host embeds, yet every embedder compiles the document grammar, the bare-Git store, the SQLite-backed
SPOKE adapter and the reasoner-driven settlement leg whether it uses them or not. A host that only
wants the canonical document grammar and compiler, or only the persistence facade without the
settlement leg, has no supported way to say so. A host that wants the Connect serving surface should
opt into its transport explicitly rather than receive `spoke-connect` and `libp2p` in the default
closure.

## Decision

### Five-crate public cohort

The workspace merges `mindcore-knowledge` and `mindcore-spoke` into `mindcore-runtime`:

- `crates/mindcore-runtime/src/knowledge/` — the canonical document grammar, deterministic compiler,
  projection classification and bare-Git store (formerly `crates/mindcore-knowledge/src/`), exposed
  as `mindcore_runtime::knowledge`.
- `crates/mindcore-runtime/src/spoke/` — the SPOKE memory adapter, the write entry, the served faces
  and the in-process entry points (formerly `crates/mindcore-spoke/src/`), exposed as
  `mindcore_runtime::spoke`.

The module boundaries and their purity rules stay: the compile/validate modules remain free of the
clock, the connection and the store, and the write entry stays in the `spoke` module because it
needs SQLite and a wall clock. The grammar page moves with the module to
`crates/mindcore-runtime/docs/grammar.md`.

`PUBLISHABLE` in `tooling/semver/check.mjs` is exactly five crates, in the topological order of
their internal dependencies:

```
mindcore-base -> mindcore-spi -> mindcore-sqlite -> mindcore-runtime -> mindcore-nshm
```

- `mindcore-base` — records and invariants, no I/O. No internal dependency.
- `mindcore-spi` — capability and workflow seams over the published SPOKE DTOs; depends on base.
- `mindcore-sqlite` — the one storage implementation; depends on base and spi.
- `mindcore-runtime` — the `Mind` facade, the knowledge and SPOKE layers, and the serving surface;
  depends on base, spi and sqlite.
- `mindcore-nshm` — the typed Native Shell module over the Mind facade; depends on base and runtime
  with runtime's default features off and the `spoke` feature on; links no serving transport by
  default.

`mindcore-daemon`, `mindcore-reference` and `mindcore-consumer-tests` remain private with
`publish = false` for the reasons `2026-12-05-public-crate-release-boundary.md` records.

The release workflow publishes that cohort in that order:
`prepare -> semver-gate -> bind -> verify-base/publish-base -> verify-spi/publish-spi ->
verify-sqlite/publish-sqlite -> tag-sqlite -> verify-runtime -> publish-runtime -> verify-nshm ->
publish-nshm -> finalize`. The `verify-knowledge`, `publish-knowledge`, `verify-spoke` and
`publish-spoke` jobs are removed; `tag-sqlite` marks the published migration set and the chain runs
`tag-sqlite -> verify-runtime -> publish-runtime -> verify-nshm -> publish-nshm` after it.

### Additive Cargo features on `mindcore-runtime`

The knowledge, SPOKE, deliberation and serving layers become positive, additive Cargo features of
`mindcore-runtime`; each crate's `Cargo.toml` is the declaration of its feature set and default
features:

- `knowledge` — the document grammar, compiler, projection classification and bare-Git store on
  their own: no SQLite and no SPOKE protocol adapter.
- `spoke` — implies `knowledge`; adds the `Mind` facade, the SPOKE protocol adapter and the
  in-process entry points, and stays transport-free.
- `deliberation` — implies `spoke`; adds the reasoner-driven settlement leg (`Mind::deliberate`) and
  forwards `mindcore-spi/deliberation`.
- `serving` — implies `deliberation` and `spoke`; enables `mindcore-sqlite/serving`, adds
  `spoke-connect` with its remote adapter, and turns on `tokio-completion`.
- `tokio-completion` — the host-selected async executor adapter; off by default so the default
  closure is runtime-free.
- `default = ["spoke", "deliberation"]` — the existing default consumer set (the facade, the SPOKE
  adapter and the settlement leg) with no transport.

`test-gates` stays a dev-dependency-only test seam that never reaches a host. The features are
additive: there is no mutually exclusive `knowledge-only`/`spoke-only` pair and no separate `mind`
feature. `mindcore-spi` keeps `default = ["deliberation"]` and a host turns it off with
`default-features = false`; `mindcore-sqlite` keeps its `serving` and `test-gates` features.

`mindcore-nshm` depends on `mindcore-runtime` with
`default-features = false, features = ["spoke"]`. Its own `default = []` remains persistence-only
and transport-free, and its `deliberation` feature forwards `mindcore-runtime/deliberation`.

### The `knowledge` feature and transitive dependencies via `mindcore-spi`

The `knowledge` feature still requires `mindcore-spi`, because the compiler implements
`mindcore_spi::knowledge::Compiler` and the knowledge DTOs are part of that crate's public API.
`mindcore-base`, `spoke-schemas` and `spoke-operations` are allowed under `knowledge` only as
transitive dependencies of `mindcore-spi`; `mindcore-runtime`'s `knowledge` feature must not depend
on them directly. Removing those transitives would require changing `mindcore-spi`'s public API,
which is out of scope for this consolidation. Under `knowledge`, `sqlx`, `libsqlite3-sys`,
`mindcore-sqlite`, `spoke-connect` and `libp2p` remain forbidden; under `spoke`, `spoke-connect`
and `libp2p` remain forbidden. The CI feature matrix asserts the closures with `cargo tree`, and the
feature names, their implication chains and each publishable crate's default set are part of the
published contract (`docs/semver.md`).

### Implementation evidence

- `crates/mindcore-runtime/Cargo.toml`, `crates/mindcore-runtime/src/lib.rs` (feature-gated modules
  and re-exports)
- `crates/mindcore-runtime/src/knowledge/`, `crates/mindcore-runtime/src/spoke/`,
  `crates/mindcore-runtime/docs/grammar.md`
- `crates/mindcore-nshm/Cargo.toml` (`default-features = false, features = ["spoke"]`)
- `tooling/semver/check.mjs` (`PUBLISHABLE`), `.github/workflows/release.yml`, `.github/workflows/ci.yml`
- `docs/semver.md`, `docs/releasing.md`, `README.md`, `README.zh-CN.md` and the `.agents/specs/`
  pages updated to the five-crate layout

## Alternatives considered

- **Keep seven crates and publish knowledge and spoke.** Rejected: neither crate has a consumer
  outside the runtime, and the runtime already names their public types; publishing them adds two
  public SemVer surfaces, release jobs, name claims and version pins for no host capability.
- **Keep the crates and add features only.** Rejected: a feature on `mindcore-runtime` cannot hide
  the dependency on a private sibling crate, and keeping the two crates public preserves the extra
  surfaces this decision removes.
- **Make `knowledge` and `spoke` mutually exclusive features, or add a `mind` feature.** Rejected:
  mutually exclusive features break Cargo feature unification when two consumers of one graph select
  different layers, and a separate `mind` feature would duplicate `spoke`. Additive positive features
  compose; a host narrows its own selection with `default-features = false`.
- **Move the write entry and gate into the `knowledge` module.** Rejected: the knowledge module is
  the dependency-light, clock-free provider, and the write entry needs a SQLite connection and a
  wall clock. Keeping the gate in the `spoke` module preserves the purity boundary while the two
  live in one crate.
- **Make the default features include `serving`.** Rejected: every default consumer would link
  `spoke-connect` and `libp2p`, and the Native Shell module must link no transport. `serving` stays
  opt-in, and `mindcore-nshm` selects `spoke` explicitly.
- **Let `mindcore-nshm` take `mindcore-runtime`'s default features.** Rejected: the defaults include
  `deliberation`, which the nshm turns off by default, and a default that later added a transport
  would leak into the nshm closure. The explicit `default-features = false, features = ["spoke"]`
  makes the closure checkable.
- **Keep the deleted crate names as placeholder publications.** Rejected: the names were cleaned up
  on crates.io and the layers ship from `mindcore-runtime`; a placeholder would promise a crate this
  repository no longer builds.

## Consequences

- **The public cohort is five crates.** `node tooling/semver/check.mjs` enumerates five crates in
  `PUBLISHABLE` and the API diff covers those five; the release workflow publishes five in
  topological order and no job names the deleted crates.
- **Callers of the deleted crates must migrate.** A host that named `mindcore_knowledge::` or
  `mindcore_spoke::` imports `mindcore_runtime::knowledge::` or `mindcore_runtime::spoke::`, and a
  manifest that depended on either crate depends on `mindcore-runtime` with the feature it uses.
  This is a breaking change to the public API and lands on a minor bump under the pre-stable rules
  (`docs/semver.md`).
- **Default consumers keep their behavior.** `mindcore-runtime`'s default set still includes the
  facade, the SPOKE adapter and the settlement leg, with no transport; the daemon and the external
  consumer journeys build on the defaults without rewriting their feature selection.
- **Narrower closures are observable.** The `knowledge` selection links neither SQLite nor the
  SPOKE protocol adapter, the `spoke` selection links no transport, and the nshm default closure
  links no transport and no deliberation leg; the CI feature matrix asserts these with `cargo tree`.
- **The crates.io surface shrinks.** `mindcore-knowledge` and `mindcore-spoke` are no longer
  published and their placeholders are cleaned up; `mindcore-nshm` still awaits the owner's name
  claim and Trusted Publishing registration (`docs/releasing.md`). The release policy is unchanged:
  releases are cut only by dispatching `.github/workflows/new-release.yml`, and crates.io and the
  release tags remain the released-version authority.
- **Specs and diagrams name the merged layout.** Specs reference
  `crates/mindcore-runtime/src/knowledge/...` and `crates/mindcore-runtime/src/spoke/...`, and the
  generated architecture asset describes the `spoke` layer as a module of `mindcore-runtime`.

## Risks

- **Feature unification widens the closure.** In a workspace where one member selects `knowledge`
  and another selects `serving`, Cargo compiles the union of the selected features. Mitigation: the
  closure assertions run against an isolated selection (`cargo tree -p mindcore-runtime
  --no-default-features --features <layer>`) rather than a shared workspace build.
- **Changing a default feature set is breaking.** Removing a module from the default closure or
  adding a default that links a transport is a breaking change for default consumers and follows
  the pre-stable minor-bump rule. Mitigation: the feature contract is stated in `docs/semver.md`
  and the nshm pins its own selection explicitly.
- **`knowledge` still links `mindcore-spi` transitively.** `mindcore-base`, `spoke-schemas` and
  `spoke-operations` remain in the `knowledge` closure through `mindcore-spi`; the r2 allowance
  accepts that transitive path and forbids a direct edge from `mindcore-runtime`. Mitigation: the
  feature matrix asserts the depth-one closure contains none of the three, and the forbidden
  dependencies stay absent.
- **One larger public crate.** `mindcore-runtime` now carries two modules and their APIs under one
  SemVer surface; an API change in either module is a change to that crate. Mitigation: the API diff
  covers the merged crate, and the module boundaries keep the compile path separable.
- **Release claims for the removed names.** A name that was once published must stay absent; the
  owner cleans up the registry placeholders and registers Trusted Publishing for the remaining
  public crates before a stable cut. Mitigation: `docs/releasing.md` records the claim state and
  `PUBLISHABLE` in `tooling/semver/check.mjs` names only the five public crates, so no release job
  or API-diff baseline covers the deleted names.
