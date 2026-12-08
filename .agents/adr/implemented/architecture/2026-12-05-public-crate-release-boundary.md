# ADR: Publish the runtime closure, keep the delivery surfaces private

Status: implemented — the release surface names six public crates where the registry still carries three, and daemon/binding/reference stay private while the consumer-test crate stays test-only
Date: 2026-12-05

## Problem

The registry carries `mindcore-base`, `mindcore-spi` and `mindcore-sqlite` at `0.1.0`, while the
library a host actually embeds is `mindcore-runtime` over `mindcore-spoke` and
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

The public cohort is the runtime closure, published in dependency order:

```
mindcore-base -> mindcore-spi -> mindcore-sqlite -> mindcore-knowledge -> mindcore-spoke -> mindcore-runtime
```

- `mindcore-base` — records and invariants, no I/O. No internal dependency.
- `mindcore-spi` — capability and workflow seams over the published SPOKE DTOs; depends on base.
- `mindcore-sqlite` — the one storage implementation; depends on base and spi.
- `mindcore-knowledge` — the canonical document grammar, deterministic compilation and lineage; depends on spi.
- `mindcore-spoke` — the SPOKE memory adapter and the write entry; depends on base, spi, sqlite and knowledge.
- `mindcore-runtime` — the `Mind` facade and the serving surface; depends on all five.

Each manifest pins the registry version of the crates it actually depends on, and the release
workflow publishes in the topological order of those edges — one `verify-*`/`publish-*` pair per
crate.

`mindcore-daemon`, `mindcore-binding`, `mindcore-reference` and `mindcore-consumer-tests` declare
`publish = false`:

- **`mindcore-daemon`** is a process — one store file, one Unix socket, one config schema and one
  journal directory. A host that wants that shape runs the binary from a checkout; a host that wants
  a different transport, identity or admission supplies those to `MindcoreServe` itself. Publishing
  a library would freeze a deployment shape nothing links as a library.
- **`mindcore-binding`** is a napi `cdylib` built per platform and loaded by `bindings/node`, a
  package that is itself `private` and not on npm. A native addon is not distributed as a crate, and
  its ABI is decided by the Node host, not by a crates.io version.
- **`mindcore-reference`** is an optional host-side rendering and probe reference a host may call or
  replace, and nothing in the six public crates depends on it. Publishing it would promise an API no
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

- `node tooling/semver/check.mjs` enumerates exactly the six public crates and exits 0.
- `cargo publish -p <crate> --dry-run` succeeds for each of the six, and refuses each of the four
  private crates with `publish = false`.
- `.github/workflows/release.yml` publishes in the order above, one `verify-*`/`publish-*` pair per
  crate, `id-token: write` only on the `publish-*` jobs, and no job names a private crate.
- `README.md`, `README.zh-CN.md`, `docs/semver.md`, `docs/releasing.md` and `docs/quickstart.md`
  list ten crates and state the same public/private boundary and publish order.

**The release policy is the owner's.** Releases are cut only by dispatching
`.github/workflows/new-release.yml`; no manual release branch, release pull request, tag or GitHub
Release is a release path. crates.io is the released-version authority — `0.1.0` is released and the
workspace's `0.2.0` is prepared-but-unreleased metadata that grants no authority. An agent-prepared
release is the same-core prerelease `0.2.0-alpha.1`, cut with
`-f version=0.2.0-alpha.1 -f prerelease=true`: the dispatch validates the move against the `v0.2.0`
tag, bumps the manifests, sets `bindings/node/package.json`, renders the changelog and opens the
`release`-labelled pull request, which is tagged from Git and never uploaded. The stable cut of
`0.2.0` remains owner-manual through the same dispatch.

## Risks

- **A wider SemVer promise.** Spoke and the runtime become public API: an exported item can leave
  only on a minor bump while pre-1.0. Mitigation: that is the same pre-1.0 rule the three published
  crates already follow, and the API diff now covers all six.
- **A proposed record would add a seventh public crate.** `2026-12-08-mind-access-as-an-nshm.md` proposes `mindcore-nshm` as the TypeScript-host form and the removal of `mindcore-binding`; this record's six-crate boundary stands until that one is implemented.
- **Three placeholder claims.** `mindcore-knowledge`, `mindcore-spoke` and `mindcore-runtime` are
  already claimed on crates.io by minimal `0.0.0` placeholder packages. A placeholder reserves a
  name; it is not a supported implementation, and nothing should depend on it. The first supported
  version of all six is `0.2.0`, published by the workflow; until then Git remains the recommended
  source. Republishing a placeholder is a separate authorization, and this change publishes nothing.
- **First packaging.** These three have never been packaged, so a missing `include` entry or an
  unpackageable path can only show up in the `verify-*` job. Mitigation: verification runs before
  every upload and a failed verify leaves the later crates unpublished rather than half released.
- **The pin becomes bump-sensitive.** Every internal edge now carries a workspace version, so a
  version bump must rewrite six manifests' pins. `tooling/release/bump-version.mjs` already rewrites
  the inline pin of every workspace member from `[workspace].members`, so the bump stays one step.
