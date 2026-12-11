# ADR: The Mind access surface is delivered as an nshm, and the Node addon is retired

Status: proposed — the only application that took the TypeScript form is a Native Shell application whose script runtime has no N-API and no `process.dlopen`, so the addon has no host to load it, and the capabilities that application asks for exist in the workspace but not as one exported surface with per-capability features, a caller per principal, paginated reads, an idempotency key on every write and a migrating `open`
Date: 2026-12-08
Class: architecture
Scope: The crate that carries the Mind access surface into a Native Shell application — its package name, its registration entry and specifier, its Cargo features, its declared `nsh-core` version, the client and Mind operations it exports, the principal and provenance rules those operations obey, the durability contract of `open` and of every write, its boundaries, and the retirement of the Node addon
Related: `2026-12-08-base-runs-on-the-host-executor.md`, `2026-11-25-three-delivery-forms.md`, `2026-12-05-public-crate-release-boundary.md`, `2026-11-24-release-pipeline.md`, `2026-11-20-embedded-sqlite-storage.md`, `2026-11-21-principal-routing.md`, `2026-11-25-mind-is-one-memory-space.md`, `2026-11-25-one-surface-serves-many-minds.md`, `2026-11-27-machine-owned-knowledge-writes.md`, `2026-11-28-grants-list-admin-scope-and-cursor.md`, `2026-11-25-create-default-grant-set.md`, `2026-12-02-generic-core-and-consumer-boundary.md`, `https://github.com/42ch-dev/mindcore/issues/87`

## Problem

The second delivery form is a Node addon. `crates/mindcore-binding` is a napi 3 `cdylib` built with `serde-json` and `tokio_rt` (`crates/mindcore-binding/Cargo.toml`), and `bindings/node` loads the cargo artifact through `process.dlopen` with a hand-written `index.d.ts`. Its consumer is no longer a Node process: the application is a Native Shell application whose interface is TypeScript on QuickJS, which supplies web APIs and not Node's, resolves npm packages to their browser builds, and has no N-API and no `process.dlopen` — a `.node` addon has no entry point in it at all (issue #87). The addon is also not a distributed form: the crate is `publish = false` and the package is `private` (`2026-12-05-public-crate-release-boundary.md`), so it is a second surface kept in step with the facade for no consumer, and `crates/mindcore-binding/src/lib.rs` carries 2781 lines of exports that duplicate the facade's refusals.

What the consumer asks for is one crate it links, not an addon. Most of it exists in the workspace and is not exported as one surface:

- **Providers are injectable on the facade already.** `Mind::with_providers` takes `MindProviders` (`crates/mindcore-runtime/src/mind.rs:337`), `Mind::deliberate` runs the workflow with the Mind's providers (`crates/mindcore-runtime/src/mind.rs:1909`), and `Reasoner`, `PolicyHook` and `DomainLens` are object-safe traits over host Rust values (`crates/mindcore-spi/src/lib.rs:202`, `:320`, `:414`). Nothing exports them to a host that links a crate.
- **Grants are Mind operations, but one caller per client.** `issue_grant`, `list_grants` and `revoke_grant` exist (`crates/mindcore-runtime/src/mind.rs:800`, `:827`, `:855`), while a client is opened with one fixed caller (`crates/mindcore-binding/src/lib.rs`, `ClientOptions.caller_id`), so a cell cannot write under its own principal.
- **Reads are bounded but not paginated.** `knowledge_list` answers the served face's 512-entry bound and "offers no pagination: a host whose Mind outgrows the bound embeds the store layer directly" (`crates/mindcore-runtime/src/mind.rs:1121-1135`). A resident application cannot afford an unbounded scan on the thread that also draws its windows, and it cannot embed the store layer either.
- **Idempotency exists below the facade, not on every write.** The memory receipt carries an `idempotency_key` (`crates/mindcore-sqlite/src/repository.rs:686`) and the Knowledge gate records a caller request id with a receipt that answers `committed`, `incomplete`, `in_flight` or `unknown` (`crates/mindcore-runtime/src/scoped_read.rs:128-150`), but a caller that replays after a crash has no key to present on every write, and a repeated put is refused before the store runs (`2026-11-27-machine-owned-knowledge-writes.md`).
- **`open` does not migrate forward; it refuses and is recreated.** `MindStore::open` applies pending embedded files and refuses a database that diverges: "There is no upgrade, downgrade or data-movement path: a refused database is recreated, not converted" (`crates/mindcore-sqlite/src/store.rs:101`; `docs/storage-compatibility.md`). A revision bump that leaves a consumer's memory behind is not an upgrade.

And the crate an application links must not carry a transport. `spoke-connect` depends on `libp2p =0.57.1` unconditionally, so `mindcore-runtime`'s normal dependency closure is 391 crates, 230 of them through `spoke-connect`. An nshm that opens no socket links none of it.

## Proposal

The Mind access surface is delivered as an **nshm**: one Rust crate, one registration entry, one specifier.

**Package and boundary.**

- The crate is `mindcore-nshm` — `mindcore-nshm` is unclaimed on crates.io, while `mindcore` is held by an unrelated crate at `0.2.0` — and its root carries one `#[native_module("mindcore")]` entry, so a TypeScript interface imports it by that specifier with declarations generated from its Rust types.
- The exported surface is the contract. It is typed: `#[derive(JsObject)]` request and answer structs and `#[derive(PropEnum)]` enums, `Vec<u8>` for bytes, `SystemTime` for instants. The internal crates are not the API, and semver is promised on the exported surface rather than on internals.
- **Cargo features per capability**, so an application that uses persistence and recall does not link deliberation: `client`, `memory`, `knowledge`, `grants`, `deliberate`. An app turns on only what it calls and pays only its size, build time and dependencies.
- **A declared `nsh-core` version** in the crate's manifest (`nsh-core = "=0.9.0"`), matching the owner-selected Native Shell 0.9.0 host. The consumer module and a minimal host application build against that exact dependency. Version-mismatch behavior is not assumed to be an `nsh add` refusal: compatibility is established by the manifest, the host APIs used and the consumer build.
- **The closure carries no transport.** The Connect serving surface — `mindcore-spoke`'s `serve.rs` and `mindcore-runtime`'s `MindcoreServe`, workflow tools, scoped-read session and history dedup — is a Cargo feature of those crates, and the nshm enables none of it. `spoke-connect` and its unconditional `libp2p` therefore never enter the nshm's dependency closure; an application that wants the SPOKE-peer form enables that feature on the crates it composes itself.
- **Not in the package:** no Node-API addon, no npm package, no loader, and no second delivery form for a Native Shell application.

**Client and Minds.**

- `open(storePath, callerId, journalDir)` and the authenticated composition over an authority root — the tenant's `authority.sqlite3` beside its bare repository, the shape `authority_database` names (`crates/mindcore-runtime/src/lib.rs:120`) — plus `createMind`, `listMinds`, `getMind`, `ensureSubject`.
- **Many Minds in one process, with no global state.** No process-global registry, no singleton Mind, no shared mutable state between Minds, and no second async runtime or background thread that outlives a call. Shutdown is the host's: a Mind handle is an instance the host owns and disposes.
- **A caller per principal.** A client admits the caller it was opened with, and a cell writes under its own principal through a grant rather than the foreman's.

**Mind surface.**

- **Reads:** `knowledgeGet`, `knowledgePut`, `knowledgeList`, `capture`, `recall`, `cognitionRead`, `recall_context`.
- **Writes:** `review`, `absorb`, `knowledge.adopt`.
- **Every read is bounded and paginated.** Each list takes a cursor and a page bound; the 512-entry collection cap becomes one page rather than the whole answer. No read scans a collection without a bound.
- **Reads answer with stored records, never with generated text.** What comes back is what was written; any synthesis is the host's.
- **The Knowledge document write path is the validated gate** — the one controlled entry point of `2026-11-27-machine-owned-knowledge-writes.md`, not a row writer that accepts any bytes.

**Principals and provenance.**

- **The cell-principal grant**, so a cell writes under its own principal: grant and revoke on the client, typed to `memory.grants.grant`.
- **Every write carries and returns its provenance** — principal, subject, context, carrier, and the identity of the record it created — so a caller's intent log and the store's records reconcile.

**Deliberation.**

- `deliberate`, with `set_providers(reasoner, policy, lens)` taking trait objects from the host's Rust code. A trait object does not cross into the script runtime, so the interface calls `deliberate` and reads the result; it never supplies a provider.
- **The provider traits are async, deadline-bounded and cancellable.** `deliberate` takes a deadline; a provider future still running at expiry is dropped and the call answers a deadline refusal; a cancelled deliberation writes nothing.

**Durability.**

- **An idempotency key on every write**, and the receipt lookup that answers a replay — one record for a write delivered twice.
- **A schema version with forward migration on `open`.** A revision bump migrates a store forward with its memory intact, and an unknown newer version is refused by name. Memory is never dropped to make an upgrade work.
- **Confinement to the store root.** The crate writes only under the root the host hands it, so the boundary is assertable even though an nshm runs with the application's permissions.

**Boundaries and testability.**

- **No network and no credentials.** The crate opens no socket, reads no provider credential and writes no secret; everything external is the host's.
- **Testable against a temporary root**, so headless tests exercise the real crate without a real store.

**The Node addon is retired.** `crates/mindcore-binding` and `bindings/node` are removed, the second delivery form of `2026-11-25-three-delivery-forms.md` becomes this nshm, and the public cohort of `2026-12-05-public-crate-release-boundary.md` becomes seven crates published in dependency order with `mindcore-nshm` last.

**Records and pages this replaces.** `2026-11-25-three-delivery-forms.md` (form 2); `2026-12-05-public-crate-release-boundary.md` (six public crates, the addon private); `2026-11-24-release-pipeline.md` (one `verify-*`/`publish-*` pair per public crate, and the `bindings/node` version rewrite); `2026-12-06-spoke-standardisation-cohort.md`, `2026-11-27-spoke-knowledge-protocol-gaps.md`, `2026-12-02-generic-core-and-consumer-boundary.md`, `2026-12-02-mind-frame-deterministic-assembly.md` and `2026-12-02-mindframe-consumption-and-delivery-contract.md`, which name the native binding as a receiver, a parity form or a kernel crate; `.agents/specs/architecture/native-binding.md`, `.agents/specs/architecture/scoped-knowledge-parity.md`, `.agents/specs/architecture/daemon-kernel.md`, `.agents/specs/architecture/facade.md` and `.agents/specs/README.md`; `.agents/knowledge/architecture-patterns/a-native-addon-needs-one-failure-channel.md` and `.agents/knowledge/architecture-patterns/three-form-parity-oracles.md`; `README.md`, `README.zh-CN.md`, `docs/quickstart.md`, `docs/semver.md`, `docs/releasing.md` and `docs/serving.md`; `tooling/semver/check.mjs` and `tooling/semver/check.test.mjs`, which enumerate the public crates; `tooling/release/bump-version.mjs` and `tooling/release/release.test.mjs`, which rewrite the package's version; `tooling/eval/fixtures/pilot-40.jsonl`, whose questions name the form; and the workspace members `crates/mindcore-binding` and `bindings/node`.

**Pages the serving feature changes.** `2026-11-21-spoke-017-serving-cohort.md`, `2026-11-25-one-surface-serves-many-minds.md` and `2026-11-24-durable-prune-dedup.md`, which compose the served surface from the runtime; `.agents/specs/architecture/serving-seam.md`, `.agents/specs/architecture/daemon-kernel.md`, `.agents/specs/architecture/scoped-knowledge-parity.md` and `.agents/specs/architecture/knowledge-write-entry.md`; `docs/serving.md`.

**Ablation.** Features per capability — removal would make every application link deliberation it never calls, which is the cost the consumer's request names. The declared `nsh-core` version — removal gives up the explicit 0.9.0 compatibility target and leaves the host API contract to transitive resolution. The serving feature — removal puts `spoke-connect` and its 206 crates of `libp2p` into the closure of an application that opens no socket. The typed surface — removal makes the wire JSON the contract, and the crate's semver promise would then be a promise about JSON shapes nobody declared.

## Alternatives considered

- **Keep the addon and add the nshm as a fourth form.** Rejected: no Node host exists to load it (issue #87), it is `publish = false` and `private`, and a second surface that must track every facade refusal doubles the contract for a consumer that does not exist.
- **Publish a prebuilt `.node` addon.** Rejected: the consumer's script runtime has no entry point for one; this is the item the consumer withdrew.
- **Make `mindcore-runtime` itself the nshm.** Rejected: every Rust embedder and the sidecar daemon would then link `nsh-core` — taffy, skrifa, rust-i18n and a non-optional tokio — and the published facade's semver surface would carry a registration entry only one host needs.
- **Deliver through the sidecar daemon over its socket.** Rejected: a resident application would put a process boundary and a second deployment unit in front of every call, and the consumer asks for a crate its own Rust links.
- **Answer reads with generated text.** Rejected: reads answer with stored records, and synthesis is the host's.
- **A serializable file form for `DomainLens`.** Rejected: the host implements `DomainLens` in Rust and injects it, so a loader for the four `LensOutput` fields stays optional and is not part of this surface.
- **A second registration entry or a second specifier.** Rejected: one crate, one entry, one specifier is what makes the exported surface checkable as the contract.

## Acceptance criteria

- One module in the consumer application depends on the nshm, and a repository-wide search in that application finds no other import of a Mindcore crate.
- Two Minds are open in one process at the same time, and closing one leaves the other unaffected.
- The consumer opens its own `authority.sqlite3` through the nshm, creates its Mind (`mind_id = "factory:<factory_id>"`), and persists, recalls and settles through it.
- `deliberate` runs with a `Reasoner` the host's Rust supplies, under a deadline, and a cancelled deliberation leaves no half-written record; a `DomainLens` and a `PolicyHook` are injectable; a cell-principal grant is issued; a Knowledge document is written through the validated gate.
- A write replayed under the same idempotency key creates one record, and the write's returned provenance reconciles with the caller's intent log.
- A revision bump migrates an existing store forward with its memory intact, and a store written by a newer version is refused by name.
- The crate writes nothing outside the store root, opens no socket and reads no credential.
- Every read answers one bounded page: no read scans a collection without a bound, and a collection larger than one page is read by cursor.
- An application that turns on persistence and recall links no deliberation code.
- The nshm's dependency closure contains no `spoke-connect` and no `libp2p`, and building the nshm alone compiles neither; an application that wants the served form enables that feature explicitly, and its absence changes no operation the nshm exports.
- The consumer module declares `nsh-core = "=0.9.0"`, uses the host APIs available in that release, and builds through `nsh add` and `nsh build` on the pinned Native Shell 0.9.0 toolchain.
- The whole surface is exercised on darwin arm64 and the result is recorded.
- A repository-wide search of this workspace finds no `napi`, no `process.dlopen`, no `mindcore-binding` and no `bindings/node`; `tooling/semver/check.mjs` enumerates seven public crates; `README.md`, `README.zh-CN.md`, `docs/quickstart.md`, `docs/semver.md`, `docs/releasing.md` and `docs/serving.md` name the nshm as the TypeScript-host form.

## Risks

- **A new semver promise on typed structs.** The exported surface can change shape only on a minor bump while pre-1.0, as the six public crates already are (`2026-12-05-public-crate-release-boundary.md`). Mitigation: the API diff covers the new crate with the rest.
- **The toolchain floor rises with `nsh-core`.** `nsh-core` `0.9.0` is edition 2024 and declares `rust-version = 1.97`; the workspace's other crates stay on edition 2021 and CI tracks `stable` (`.github/workflows/ci.yml`), so this crate is the only edition-2024 member. The Native Shell CLI is pinned to 0.9.0 rather than a floating release.
- **An nshm runs with the application's permissions.** Its build scripts and procedural macros run when the application builds, and any crate in the graph can add system permissions, manifest components and linker arguments through `[package.metadata.nsh]` (nsh.dev/docs/nshm, "Security"). Mitigation: this crate declares no `[package.metadata.nsh]` entry, and a consumer reviews `nsh.lock` as it reviews its own code.
- **A published nshm cannot name `"targets"`.** The application decides on which targets the crate is linked (nsh.dev/docs/nshm, "Dependencies"), and a target without a native filesystem has no store at all.
- **The Knowledge receipt is an existence oracle by design** (`2026-11-27-machine-owned-knowledge-writes.md`). Mitigation: the lookup keeps the caller's own request id and digest as its key, and another principal's request answers as unknown.
- **`knowledge_list`'s cap changes meaning.** A caller that relied on the `COLLECTION_OVER_CAPACITY` refusal now paginates; the refusal stops being the answer to a large collection.
- **The served form keeps its weight.** The feature removes `spoke-connect` and `libp2p` from the nshm's closure, not from an application that serves peers: that application still links 206 crates of `libp2p`, and the split makes the boundary explicit rather than cheaper for everyone.
- **Crate count is not build time.** The counts in this record are closure sizes; `libsqlite3-sys` compiles bundled C and `sqlx-macros` is a procedural macro, and neither shows up in a count.
