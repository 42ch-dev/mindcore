# ADR: Three delivery forms, and the daemon that carries the SPOKE-peer form

Status: implemented — the first release serves three delivery forms and no HTTP API, as the owner settled on 2026-11-25; the Rust embedding form (`crates/mindcore-runtime`) and sidecar daemon (`crates/mindcore-daemon`) shipped, and the TypeScript-host form's native binding is partially superseded by `2026-12-08-mind-access-as-an-nshm.md` (now the nshm, with the native binding retired).
Date: 2026-11-25
Class: architecture
Related: `2026-11-21-spoke-017-serving-cohort.md`, `2026-11-24-release-pipeline.md`, `2026-11-20-embedded-sqlite-storage.md`, `2026-11-25-mind-is-one-memory-space.md`, `2026-12-08-mind-access-as-an-nshm.md`, `docs/serving.md`

## Problem

The owner's target is that every application which uses this repository can take on a Mind's memory, knowledge and cognition storage and read it through simple calls. One way in exists today, and it is not simple: a process embeds the library and assembles each operation itself, opening a transaction, building a `Principal`, shaping a wire request body and matching a `MemoryStage` (`docs/quickstart.md`). The workspace has five library crates and no binary (`Cargo.toml`), so no runnable process exists. It has no binding crate, so a TypeScript process cannot link the library. A SPOKE peer reaches what the served surface offers at assembly: six transfer and receipt memory operations (`crates/mindcore-spoke/src/serve.rs`, `SERVED`; every other `memory.*` operation answers `CAPABILITY_PORT_MISSING`), three workflow tools (`crates/mindcore-runtime/src/tools.rs`) and the knowledge, history and adoption faces of one collection.

Without a decision each downstream picks its own way in. The peer form has no process to carry it, so the planned sidecar daemon grows into whatever its first caller asks for, an HTTP API included. A TypeScript caller, having no binding, is answered with that API. And the documents keep describing the parts: `README.md` opens with "No server, no UI, no transport ships here".

> **Superseded-by:** `2026-12-08-mind-access-as-an-nshm.md` — the TypeScript-host carrier for the second delivery form no longer holds: the native binding is retired and a TypeScript host links the `crates/mindcore-nshm` Native Shell module in-process instead. The Rust embedding and SPOKE-peer delivery forms stand.

## Decision

The first release serves three delivery forms.

1. **A process embedding the Rust library.** The host embeds the workspace as it does today and reaches memory, knowledge and cognition through an in-process facade over the existing adapter, ports and workflows, by way of a Mind handle. The facade is `crates/mindcore-runtime`: that crate is the library's entry crate and holds the in-process entry points beside the served surface; no crate is added and none is renamed (owner, 2026-11-25). Its entry points `create`, `list` and `get` are built (`mindcore_runtime::minds`), and so is the Mind handle (`mindcore_runtime::mind`): capture, recall, review, knowledge get/put/list, cognition read and deliberate. The facade adds no second write path, moves no validation point, and a Mind handle never widens a principal's grants. Its contract spec is written with the facade.
2. **A TypeScript host linking the library in-process.** Originally decided as a native binding library wrapping the in-process facade; `2026-12-08-mind-access-as-an-nshm.md` (implemented) supersedes this form's carrier with the `crates/mindcore-nshm` Native Shell module and retires the native binding. A TypeScript host links the library into its own process and is not a client of another process.
3. **A SPOKE peer.** Any SPOKE Connect peer operates a Mind through standard SPOKE operations. A SPOKE interface change was proposed for SPOKE-side evaluation (`https://github.com/42ch-dev/spoke/issues/222`); the owner stated on 2026-11-25 that SPOKE settled it and that the next SPOKE minor release will carry the three items; what a peer gets without it, and in which stages, is `2026-11-25-one-surface-serves-many-minds.md`.

The three forms reach one kernel, so one authorization rule — live admission of the (principal, Mind) pair before any target is read — holds for each of them.

**What the first release exposes.** Mind-level convenience operations only. The space-level capabilities beneath the facade are an advanced surface that may be exposed later. It also composes none of the operations that are not Mind-routed: until each of `port.knowledge.*`, `history.*` and `knowledge.adopt` is served per Mind, the surface does not compose it, because every operation is to hang off the Mind entity (owner, 2026-11-25).

**An HTTP API is not a delivery form.** The first release ships no HTTP surface over the library: no HTTP listener, route or request type.

**What the sidecar daemon becomes.** The daemon is one process that embeds the Rust library. It is not a fourth form, and no other form passes through it.

- Under the SPOKE-peer form the daemon is the sidecar: it is the process that carries the form. It assembles one served surface with `MindcoreServe::surface` and hands the ports, manifest and handlers to a `ConnectResponder`, which it serves over a Unix socket. The socket is this record's decision for the daemon, not something `docs/serving.md` describes: the runtime opens no transport, and that page leaves it to the host. It is the packaged host of this form, not the only one: an embedding host that assembles its own surface serves peers without it, as `docs/serving.md` describes today.
- Under the embedding form the daemon is one such process and the reference host. Every obligation `docs/serving.md` leaves to the host is the daemon's — transport, identity and peer keys, the peer-to-`Principal` and peer-to-`Scope` admission, the journal publisher, the workflow providers and the manifest metadata — and it loads them from a config file, except the providers: `MindProviders` is a set of Rust trait objects a TOML file cannot name, so the daemon composes `MindProviders::default()` and `tools.mindcore.deliberate` answers the workflow's own unavailability refusal — tracked as a low issue in the project's issue store, which no clone of this repository carries.
- Under the TypeScript form the daemon is not on the path. A TypeScript host that connects to the daemon is using the SPOKE-peer form.
- Its single-instance lock is how one daemon keeps the one-store-per-file obligation (`2026-11-20-embedded-sqlite-storage.md`) and the one-serving-process-per-database obligation (`.agents/specs/architecture/serving-seam.md`). `MindStore::open` is unchanged and still does not detect a second store.

`crates/mindcore-runtime` stays a library crate: it opens no listener and owns no accept loop. The daemon is the host that `2026-11-21-spoke-017-serving-cohort.md` names, and the transport lives in the daemon binary. That record keeps its decision; its rejected "standalone serving binary" alternative gains one sentence of history saying so.

**Pages this changes.** `README.md` and `docs/quickstart.md` lead with the Mind path instead of the parts. `docs/serving.md` names the daemon as the host that takes the obligations it lists. If the facade's crate or the TypeScript-host crate is published, `2026-11-24-release-pipeline.md` changes with it. The daemon's crate layout and the operations its first release serves belong to a spec that does not exist yet.

## Alternatives considered

- **Sidecar-only delivery: every caller goes through the daemon.** Rejected: it retires the embedding path the workspace serves today (`docs/quickstart.md`, `docs/serving.md`) and puts a process boundary and a second deployment unit in front of every caller. A TypeScript host able to link the library in-process would be made a client of another process for nothing.
- **Embedded-only delivery: the embedding path alone.** Rejected: a caller that cannot link Rust is left out, and every other host language needs a binding of its own before it can create a Mind. The served surface already delivered by `2026-11-21-spoke-017-serving-cohort.md` would have no product form.
- **An HTTP API over the library.** Rejected: the cross-process contract is already SPOKE Connect, so an HTTP API would be a second operation surface with its own request types, admission and refusal table. The serving seam removed one such second authority when it retired the private adoption tool in favour of `knowledge.adopt` (`.agents/specs/architecture/serving-seam.md`), and an HTTP API brings one back. The three settled forms keep every cross-process call on the one contract.

## Consequences

- An in-process caller reaches memory, knowledge and cognition through a Mind handle without opening a transaction, building a `Principal`, supplying a wire-shaped request body or matching `MemoryStage`.
- The facade's first release exposes Mind-level convenience operations only; the space-level capabilities beneath it are not exposed before that advanced surface is decided.
- A TypeScript host creates a Mind, lists Minds and operates memory, knowledge and cognition through `crates/mindcore-nshm` (`2026-12-08-mind-access-as-an-nshm.md`). A refusal on the facade surfaces through the nshm with its code and details intact, and the Native Shell consumer fixture runs the consumer journey through the nshm.
- A SPOKE peer lists the Minds it is admitted to and operates one, as the acceptance criteria of `2026-11-25-one-surface-serves-many-minds.md` state.
- A `mindcore-daemon` binary loads a config file, takes a single-instance lock, serves a `ConnectResponder` over its transport, and exits cleanly on `SIGTERM`; an integration test drives one hello and one invoke. Which knowledge operations its first release serves follows the daemon spec and the settled composition rule recorded in `2026-11-25-one-surface-serves-many-minds.md`: the surface composes none of the operations that are not Mind-routed until each is served per Mind.
- `crates/mindcore-runtime` remains a library crate with no listener and no accept loop.
- The repository contains no HTTP surface over the library: no HTTP listener, route or request type.
- `README.md` and `docs/quickstart.md` lead with the Mind path, and the facade, the nshm and the crates they need are consumable by a downstream.

## Risks and open items

- **None of the three forms exists in full.** At the decision the facade, the binding and the daemon binary are unbuilt. A first release that claims all three owes all three.
- **The SPOKE-side items wait for a cohort this repository does not yet pin.** The planned SPOKE minor release will carry them (owner, 2026-11-25); until that cohort is pinned here, a peer gets per-Mind memory and cognition only (`2026-11-25-one-surface-serves-many-minds.md`).
- **Downstream consumption of the facade and the nshm.** The facade and its public closure are published crates (`2026-12-05-public-crate-release-boundary.md`), and the TypeScript-host form is the public `mindcore-nshm` crate (publishable; no upload has occurred yet) (`2026-12-08-mind-access-as-an-nshm.md`); the native binding packaging question is closed by the addon's retirement.
- **Formerly decided binding packaging, now retired.** The napi-rs native binding with a `process.dlopen` loader was retired and removed with the addon cutover (`2026-12-08-mind-access-as-an-nshm.md`); the TypeScript-host surface is the public `mindcore-nshm` crate (publishable; no upload has occurred yet), not an npm binary package.
- **The daemon's boundary is fixed here only in position and transport.** Its crate layout, config file format and admission model are not written down.
- **The daemon is one more artifact to release and to operate,** and it takes in configuration what an embedding host writes for itself: identity, admission, a journal publisher and workflow providers.
- **The TypeScript-host carrier is partially superseded.** `2026-12-08-mind-access-as-an-nshm.md` (implemented) delivers the TypeScript-host form as an nshm and retires the addon, superseding the native-binding carrier while the Rust-embedding form, the SPOKE-peer form and the no-HTTP decision in this record stand.
- **No release before the required SPOKE cohort.** Changes merge to `main`; the first Mind-centric release follows the SPOKE minor carrying those items and ships the served surface's two stages as one minor (owner, 2026-11-25).
