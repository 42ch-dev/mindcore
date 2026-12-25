# ADR: Publish the runtime closure, keep the delivery surfaces private

Status: implemented — the release surface names seven public crates including mindcore-nshm after retirement of the native binding, superseded in part by `2026-12-25-five-crate-consolidation-and-additive-features.md` which consolidates the public cohort to five crates with additive features; the daemon/reference/consumer-tests privacy boundary and release policy still stand
Date: 2026-12-05

## Problem

The registry carries `mindcore-base`, `mindcore-spi` and `mindcore-sqlite` at their published crates.io
release, while the library a host actually embeds is `mindcore-runtime` over `mindcore-spoke` and
`mindcore-knowledge`. Those three are `publish = false`, so a host that wants the Mind facade cannot
take it from crates.io at all: it takes the whole family from one Git revision, and
`cargo publish` refuses the crate the documentation tells it to depend on.

That gap is not only a distribution annoyance. A registry `mindcore-sqlite` beside a Git
`mindcore-runtime` loads two copies of the same types, so the family has to be one source; and the
API diff that guards the published crates cannot run for crates that never ship, so the largest part
of the public surface has no compatibility gate.

Keeping the boundary honest costs a decision because "public" here means two different things —
`publish = false` on one hand, and the repository's own delivery surfaces on the other. Publishing
everything would put a socket-hosting binary, a native addon and a rendering helper on crates.io
under a SemVer promise nothing needs.

## Decision

The public cohort is the runtime closure plus the nshm, published in dependency order:

```
mindcore-base -> mindcore-spi -> mindcore-sqlite -> mindcore-knowledge -> mindcore-spoke -> mindcore-runtime -> mindcore-nshm
```

- `mindcore-base` — records and invariants, no I/O. No internal dependency.
- `mindcore-spi` — capability and workflow seams over the published SPOKE DTOs; depends on base.
- `mindcore-sqlite` — the one storage implementation; depends on base and spi.
- `mindcore-knowledge` — the canonical document grammar, deterministic compilation and lineage; depends on spi.
- `mindcore-spoke` — the SPOKE memory adapter and the write entry; depends on base, spi, sqlite and knowledge.
- `mindcore-runtime` — the `Mind` facade and the serving surface; depends on all five.
- `mindcore-nshm` — the typed Native Shell module over the Mind facade; depends on base and runtime (with runtime's default features off) and links no serving transport by default.

Each manifest pins the registry version of the crates it actually depends on, and the release
workflow publishes in the topological order of those edges — one `verify-*`/`publish-*` pair per
crate. `PUBLISHABLE` in `tooling/semver/check.mjs` owns the cohort list and places `mindcore-nshm`
last. The six-crate boundary originally recorded here is partially superseded by
`2026-12-08-mind-access-as-an-nshm.md` for the addition of `mindcore-nshm` and the removal of
`mindcore-binding`; the remaining public/private rationale and release policy still stand.

> **Superseded-by:** `2026-12-08-mind-access-as-an-nshm.md` — the six-crate public boundary and the `mindcore-binding` private clause no longer hold: `mindcore-binding` is retired and `mindcore-nshm` joins the public cohort as a seventh crate. The remaining public/private rationale and release policy stand.
>
> **Superseded-by:** `2026-12-25-five-crate-consolidation-and-additive-features.md` — the seven-crate public cohort no longer holds: `mindcore-knowledge` and `mindcore-spoke` are merged into `mindcore-runtime` and their layers ship as additive Cargo features, so the public cohort is five crates. The public/private boundary for the daemon, reference and consumer-tests, and the release policy, still stand.

`mindcore-daemon`, `mindcore-reference` and `mindcore-consumer-tests` declare `publish = false`:

- **`mindcore-daemon`** is a process — one store file, one Unix socket, one config schema and one
  journal directory. A host that wants that shape runs the binary from a checkout; a host that wants
  a different transport, identity or admission supplies those to `MindcoreServe` itself. Publishing
  a library would freeze a deployment shape nothing links as a library.
- **`mindcore-reference`** is an optional host-side rendering and probe reference a host may call or
  replace, and nothing in the public cohort depends on it. Publishing it would promise an API no
  public crate needs.
- **`mindcore-consumer-tests`** is a test-only crate: it holds the external consumer journeys over the
  published `mindcore-runtime` API, so a host's view of the facade is compiled from outside the crate.
  Nothing depends on it and nothing links it as a library; publishing it would ship the test suite as
  an API.

## Why spoke is public

`mindcore-runtime` cannot be published while `mindcore-spoke` is private. Cargo strips `path` from a
published manifest, so `mindcore-runtime`'s dependency on `mindcore-spoke` becomes a registry
requirement; a private spoke makes that requirement unresolvable, and the runtime crate unpackageable.

It is also not an implementation detail of the runtime. The runtime's public surface names spoke
types directly — `pub use mindcore_spoke::Cognition`, and `MindcoreServe` / `ServeFaces` /
`MindcoreSurface` are assembled from spoke ports (`MemoryWorkflowBinding`, `MindKnowledgePort`,
`ScopedKnowledgeBoundary`, `ServedMemory`, `TenantRepos`). A host that assembles its own responder
names those types, so they are part of the contract either way.

`mindcore-knowledge` is public for the same reason one layer down: spoke's `entry` module exposes
`GitDocumentStore`, `CanonicalCompiler` and the projection plan types in its public signatures, so a
published spoke needs published knowledge.

## Alternatives considered

- **Publish only base/spi/sqlite and keep the facade Git-only.** Rejected: this is the state the
  decision replaces. A Rust host cannot depend on the facade from crates.io, and no API diff guards
  spoke or runtime.
- **Publish everything, including daemon and binding.** Rejected: the daemon is a deployed process
  and the addon is a per-platform native artifact shipped inside a `private` npm package. A crates.io
  version promises a library API, and neither has one a host links.
- **Re-export spoke behind a runtime-only surface and keep the crate private.** Rejected: re-exports
  do not publish a crate, so the registry edge still dangles; and hiding ports a host must implement
  would force those types into the runtime crate, which is a larger API change than this boundary.
- **Publish knowledge and spoke now, runtime later.** Rejected: the runtime is the crate the docs
  name; splitting the cohort leaves the same Git/Git mixture one layer up.
- **Keep the private crates' manifests unpinned instead of marking them `publish = false`.** Rejected:
  an unset `publish` is the default registry, so a stray `cargo publish` would claim a name this
  repository does not support. The explicit marker is what makes the boundary checkable.

## Consequences

The boundary holds, and is observable, as follows:

- `node tooling/semver/check.mjs` enumerates the seven public crates (`PUBLISHABLE`, ending with
  `mindcore-nshm`) and exits 0.
- `cargo publish -p <crate> --dry-run` succeeds for each public crate in `PUBLISHABLE`, and refuses
  each of the three `publish = false` crates.
- `.github/workflows/release.yml` publishes in the order above (including the `verify-nshm`/
  `publish-nshm` pair after `publish-runtime`), one `verify-*`/`publish-*` pair per crate,
  `id-token: write` only on the `publish-*` jobs, and no job names a private crate.
- `README.md`, `README.zh-CN.md`, `docs/semver.md`, `docs/releasing.md` and `docs/quickstart.md`
  state the same public/private boundary and publish order.

**The release policy is the owner's.** Releases are cut only by dispatching
`.github/workflows/new-release.yml`; no manual release branch, release pull request, tag or GitHub
Release is a release path. crates.io is the released-version authority — the version published on
crates.io is released and the workspace's `[workspace.package] version` in `Cargo.toml` is
prepared-but-unreleased metadata that grants no authority. An agent-prepared release is a same-core
prerelease of that workspace version, cut by passing that prerelease as `version` together with
`-f prerelease=true` to `.github/workflows/new-release.yml`: the dispatch validates the move against
the matching `v<version>` tag, bumps the manifests, renders the changelog and opens the
`release`-labelled pull request, which is tagged from Git and never uploaded. The stable cut of the
workspace version remains owner-manual through the same dispatch.

## Risks

- **A wider SemVer promise.** Spoke, the runtime and the nshm are public API: an exported item can leave
  only on a minor bump while pre-1.0. Mitigation: that is the same pre-1.0 rule the published
  crates already follow, and the API diff covers every crate in `PUBLISHABLE`.
- **The nshm promotion superseded the six-crate boundary.** `2026-12-08-mind-access-as-an-nshm.md` (implemented) adds `mindcore-nshm` as a public crate and removes `mindcore-binding`; that record owns the TypeScript-host surface and this record's other public/private rules continue to apply.
- **Three placeholder claims.** `mindcore-knowledge`, `mindcore-spoke` and `mindcore-runtime` are
  already claimed on crates.io by minimal placeholder packages. A placeholder reserves a
  name; it is not a supported implementation, and nothing should depend on it. The first supported
  version of the public cohort is the stable release cut by the workflow from `Cargo.toml`; until then
  Git remains the recommended source. Republishing a placeholder is a separate authorization, and this change publishes nothing.
- **First packaging.** These three have never been packaged, so a missing `include` entry or an
  unpackageable path can only show up in the `verify-*` job. Mitigation: verification runs before
  every upload and a failed verify leaves the later crates unpublished rather than half released.
- **The pin becomes bump-sensitive.** Every internal edge now carries a workspace version, so a
  version bump must rewrite the member manifests' internal pins. `tooling/release/bump-version.mjs`
  rewrites the inline version of every internal path dependency between workspace members, so the
  bump stays one step.
