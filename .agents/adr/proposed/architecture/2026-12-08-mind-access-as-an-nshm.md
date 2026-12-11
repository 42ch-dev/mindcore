# ADR: The Mind access surface is delivered as an nshm, and the Node addon is retired
Status: proposed — the delivered subset is recorded in the same-name implemented record; unfinished acceptance remains here
Date: 2026-12-08
Related: `2026-12-08-base-runs-on-the-host-executor.md`, `2026-11-25-three-delivery-forms.md`, `2026-12-05-public-crate-release-boundary.md`, `2026-11-24-release-pipeline.md`, `2026-11-20-embedded-sqlite-storage.md`, `2026-11-21-principal-routing.md`, `2026-11-25-mind-is-one-memory-space.md`, `2026-11-25-one-surface-serves-many-minds.md`, `2026-11-27-machine-owned-knowledge-writes.md`, `2026-11-28-grants-list-admin-scope-and-cursor.md`, `2026-11-25-create-default-grant-set.md`, `2026-12-02-generic-core-and-consumer-boundary.md`, `https://github.com/42ch-dev/mindcore/issues/87`

## Problem

The second delivery form is a Node addon. `crates/mindcore-binding` is a napi 3 `cdylib` built with `serde-json` and `tokio_rt` (`crates/mindcore-binding/Cargo.toml`), and `bindings/node` loads the cargo artifact through `process.dlopen` with a hand-written `index.d.ts`. Its consumer is no longer a Node process: the application is a Native Shell application whose interface is TypeScript on QuickJS, which supplies web APIs and not Node's, resolves npm packages to their browser builds, and has no N-API and no `process.dlopen` — a `.node` addon has no entry point in it at all (issue #87). The addon is also not a distributed form: the crate is `publish = false` and the package is `private` (`2026-12-05-public-crate-release-boundary.md`), so it is a second surface kept in step with the facade for no consumer, and `crates/mindcore-binding/src/lib.rs` carries 2781 lines of exports that duplicate the facade's refusals.

What the consumer asks for is one crate it links, not an addon. Most of it exists in the workspace and is not exported as one surface:

- **Providers are injectable on the facade already.** `Mind::with_providers` takes `MindProviders` (`crates/mindcore-runtime/src/mind.rs:337`), `Mind::deliberate` runs the workflow with the Mind's providers (`crates/mindcore-runtime/src/mind.rs:1909`), and `Reasoner`, `PolicyHook` and `DomainLens` are object-safe traits over host Rust values (`crates/mindcore-spi/src/lib.rs:202`, `:320`, `:414`). Nothing exports them to a host that links a crate.
- **Grants are Mind operations, but one caller per client.** `issue_grant`, `list_grants` and `revoke_grant` exist (`crates/mindcore-runtime/src/mind.rs:800`, `:827`, `:855`), while a client is opened with one fixed caller (`crates/mindcore-binding/src/lib.rs`, `ClientOptions.caller_id`), so a cell cannot write under its own principal.
- **Reads are bounded but not paginated.** `knowledge_list` answers the served face's 512-entry bound and "offers no pagination: a host whose Mind outgrows the bound embeds the store layer directly" (`crates/mindcore-runtime/src/mind.rs:1121-1135`). A resident application cannot afford an unbounded scan on the thread that also draws its windows, and it cannot embed the store layer either.
- **Idempotency exists below the facade, not on every write.** The memory receipt carries an `idempotency_key` (`crates/mindcore-sqlite/src/repository.rs:686`) and the Knowledge gate records a caller request id with a receipt that answers `committed`, `incomplete`, `in_flight` or `unknown` (`crates/mindcore-runtime/src/scoped_read.rs:128-150`), but a caller that replays after a crash has no key to present on every write, and a repeated put is refused before the store runs (`2026-11-27-machine-owned-knowledge-writes.md`).
- **`open` does not migrate forward; it refuses and is recreated.** `MindStore::open` applies pending embedded files and refuses a database that diverges: "There is no upgrade, downgrade or data-movement path: a refused database is recreated, not converted" (`crates/mindcore-sqlite/src/store.rs:101`; `docs/storage-compatibility.md`). A revision bump that leaves a consumer's memory behind is not an upgrade.

And the crate an application links must not carry a transport by default. The resolved
`spoke-connect` dependency is optional and enabled by the `serving` feature in
`crates/mindcore-runtime/Cargo.toml`; the machine dependency graph, not a count in this ADR, is
authoritative. An nshm that opens no socket links none of it.

## Proposal

The standing decision and implementation evidence for the delivered subset are in
`../../implemented/architecture/2026-12-08-mind-access-as-an-nshm.md`. That record is authoritative for what runs now. This record retains only the unfinished proposal and acceptance below.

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
- The consumer opens its own `authority.sqlite3` through the nshm, creates its Mind (`mind_id = "factory:<factory_id>"`), and persists, recalls and settles through it.
- `deliberate` runs with a `Reasoner` the host's Rust supplies, under a deadline, and a cancelled deliberation leaves no half-written record; a `DomainLens` and a `PolicyHook` are injectable; a cell-principal grant is issued; a Knowledge document is written through the validated gate.
- A write replayed under the same idempotency key creates one record, and the write's returned provenance reconciles with the caller's intent log.
- The crate writes nothing outside the store root, opens no socket and reads no credential.
- An application that turns on persistence and recall links no deliberation code.
- The nshm's dependency closure contains no `spoke-connect` and no `libp2p`, and building the nshm alone compiles neither; an application that wants the served form enables that feature explicitly, and its absence changes no operation the nshm exports.
- The nshm declares its host dependency only in its own manifest, and the pinned consumer fixture builds against the Native Shell CLI configured in CI. This ADR stores no competing host version.
- The whole surface is exercised on darwin arm64 and the result is recorded.
- A repository-wide search of this workspace finds no `napi`, no `process.dlopen`, no `mindcore-binding` and no `bindings/node`; the publishable cohort is owned by `tooling/semver/check.mjs`; `README.md`, `README.zh-CN.md`, `docs/quickstart.md`, `docs/semver.md`, `docs/releasing.md` and `docs/serving.md` name the nshm as the TypeScript-host form.

## Risks

- **A new semver promise on typed structs.** The exported surface can change shape only on a minor bump while the project is pre-stable, as the publishable cohort already does (`2026-12-05-public-crate-release-boundary.md`). Mitigation: the API diff covers the new crate with the rest.
- **The nshm may require a newer toolchain than the rest of the workspace.** The host crate's edition and `rust-version` are authoritative; this ADR does not duplicate them. The nshm may therefore use a per-crate edition override and require a CI toolchain floor that the other crates do not, which the consumer fixture must prove.
- **An nshm runs with the application's permissions.** Its build scripts and procedural macros run when the application builds, and any crate in the graph can add system permissions, manifest components and linker arguments through `[package.metadata.nsh]` (nsh.dev/docs/nshm, "Security"). Mitigation: this crate declares no `[package.metadata.nsh]` entry, and a consumer reviews `nsh.lock` as it reviews its own code.
- **A published nshm cannot name `"targets"`.** The application decides on which targets the crate is linked (nsh.dev/docs/nshm, "Dependencies"), and a target without a native filesystem has no store at all.
- **The Knowledge receipt is an existence oracle by design** (`2026-11-27-machine-owned-knowledge-writes.md`). Mitigation: the lookup keeps the caller's own request id and digest as its key, and another principal's request answers as unknown.
- **`knowledge_list`'s cap changes meaning.** A caller that relied on the `COLLECTION_OVER_CAPACITY` refusal now paginates; the refusal stops being the answer to a large collection.
- **The served form keeps its weight.** The feature removes `spoke-connect` and `libp2p` from the nshm's closure, not from an application that serves peers: that application still links the `libp2p` closure, and the split makes the boundary explicit rather than cheaper for everyone.
- **Closure size is not build time.** Dependency counts omit compilation costs: `libsqlite3-sys` compiles bundled C, `sqlx-macros` is a procedural macro, and neither cost is visible in a count. Measure a consumer build instead of inferring build time from closure size.
