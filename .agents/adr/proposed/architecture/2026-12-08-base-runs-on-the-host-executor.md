# ADR: The base runs on the host's executor and system services — no runtime, no timer thread, no process-global state
Status: proposed — the delivered subset is recorded in the same-name implemented record; unfinished acceptance remains here
Date: 2026-12-08
Related: `2026-12-08-mind-access-as-an-nshm.md`, `2026-11-20-embedded-sqlite-storage.md`, `2026-11-20-deadline-timer.md`, `2026-11-20-spi-capability-boundary.md`, `2026-11-27-bare-git-knowledge-store.md`, `2026-11-27-machine-owned-knowledge-writes.md`, `2026-11-28-shutdown-write-before-read.md`, `2026-12-05-public-crate-release-boundary.md`

## Problem

A Native Shell application runs its own code on one **engine thread**, and a module's exported `async fn` runs there as a task of the core: "futures run on the engine thread (they may hold signals and other `!Send` handles) by a small executor of the core, polled inside a tokio runtime's context, so the tokio ecosystem works in them: network and file IO, channels; `Send` work goes to the runtime's threads" (`longbridge/nsh`, `crates/nsh-core/src/element/task.rs`, module documentation; `Executor::poll_ready` enters the surface's runtime `Handle` while it polls). The engine's free functions are how a module reaches the rest: `spawn` for a task, `blocking` and `background` for work that must not hold the engine thread, `timer`/`timer_until` for waiting, `run_on_main_thread` for APIs that only work on the platform's main thread (`crates/nsh-core/src/element/ambient.rs`; nsh.dev/docs/rust).

The motive is weight. `mindcore-runtime`'s normal dependency closure is 391 crates, of which `spoke-connect` accounts for 230 because it depends on `libp2p =0.57.1` unconditionally, `sqlx` 143, `gix` 125 and `tokio` itself 18; building `sqlx` without `runtime-tokio` removes six of them. What couples the family to one runtime is not the dependency but the requirement: a caller must already be inside it.

Four things in this family decide where its work runs, and none of them is the host's:
1. **The deadline timer owns a thread.** `before_deadline` bounds a provider call with `futures_timer::Delay` (`crates/mindcore-spi/src/workflows.rs:1270`), and `Delay::new` binds to "the default timer for this thread", which "will be spun up in a helper thread on first use" (docs.rs `futures-timer` 3.0.4). That helper thread outlives every call, belongs to no handle, and the host cannot shut it down. The SPI chose it deliberately — "Executor-independent timer: the deadline must bound provider futures without this crate depending on a runtime" (`crates/mindcore-spi/Cargo.toml`) — and the property is right while the thread is not.
2. **The Knowledge store's `async fn`s do their Git work on the caller's thread.** `DocumentStore::stage_attributed` and `publish_batch_typed` are `async` (`crates/mindcore-knowledge/src/store/mod.rs:520-553`) and delegate to `stage::stage` and `batch::publish_batch_typed` over `gix`, which is synchronous; the crate's non-test code contains no `spawn_blocking`, no `block_in_place` and no thread hand-off. Under a Native Shell application that thread is the one that also draws the windows, so a document write holds the surface for as long as the repository takes.
3. **One guard is process-global.** The ingest execution guard is `static IN_FLIGHT: LazyLock<Mutex<BTreeSet<String>>>` keyed by authority directory, space, requester and run id (`crates/mindcore-runtime/src/ingest.rs:653`), so two Minds in one process share it.
4. **The library requires a runtime context.** Three synchronous entry points borrow one — `Handle::current().block_on` at `crates/mindcore-runtime/src/lib.rs:600`, `:611` and `:625`; the sweeper asks for one and refuses without it (`crates/mindcore-spoke/src/entry/sweep.rs:158`); the served head read offloads through `spawn_blocking` on one (`crates/mindcore-spoke/src/served_knowledge.rs:588`); and a `tokio::sync` type sits in the family's own code (`crates/mindcore-runtime/src/history_dedup.rs:116`).

Two more facts constrain the shape. `SqlitePool` "does require runtime support for timeouts and spawning internal management tasks", while the SQLite driver itself "is runtime-agnostic" (docs.rs `sqlx`), and each `SqliteConnection` owns a background worker thread that ends when the connection is dropped or closed (docs.rs `sqlx::SqliteConnection`). And a Native Shell call can be dropped: "Every path that drops a call settles its promise … the ops the engine drops when the script stops reject theirs" (`longbridge/nsh`, `docs/dev/rust-classes.md`), so a write must be safe to drop mid-flight.

## Proposal

The standing decision and implementation evidence for the delivered subset are in
`../../implemented/architecture/2026-12-08-base-runs-on-the-host-executor.md`. That record is authoritative for what runs now. This record retains only the unfinished proposal and acceptance below.

## Alternatives considered

- **Keep `futures-timer`.** Rejected: its default timer is a helper thread that outlives every call and that the host cannot shut down; the executor-independence it was chosen for is kept by injecting the timer instead.
- **Use `tokio::time` directly in the SPI.** Rejected: it makes the published SPI depend on a runtime, which is the property its manifest comment exists to avoid, and a host that polls the SPI's futures outside a tokio context would panic rather than refuse.
- **Keep `SqlitePool`.** Rejected: it requires runtime support for timeouts and spawns internal management tasks on the host's runtime; one connection is already the store's write policy, so the pool buys nothing a handle needs.
- **Keep the Knowledge store's Git work on the caller's thread.** Rejected: under a Native Shell application that thread also commits the frame that draws the windows.
- **Let the host virtual filesystem (`System::filesystem`) carry the store.** Rejected: it is the application's data-directory storage for the VM, and SQLite needs a real file on native targets; the store root stays the host's argument.
- **Adopt the engine's ambient services wholesale** — `access()`, `engine_id()`, `data_dir()`, `global::<T>()`. Rejected: none of them is a capability the family needs, and a module that guards nothing should read no grant.

## Acceptance criteria

- A search of the family's non-test code finds no `tokio::runtime::Runtime`, no `tokio::spawn`, no `futures_timer`, no `spawn_blocking` outside the host seam, and no process-global mutable static.
- A search of the family's non-test code finds no `Handle::current()`, no `Handle::try_current()`, no `tokio::sync` type and no `runtime-tokio`; `sqlx` builds without a runtime feature.
- The whole surface runs with no async runtime present: `cargo test` drives it on a bare executor against a temporary root.
- A Knowledge document write under a Native Shell host runs its Git work off the engine thread, and a test asserts that the engine thread is not held across the write.
- Two Minds in one process: closing one leaves the other unaffected, and no static in the family changes.
- The crate writes nothing outside the store root, opens no socket and reads no credential.
- A refusal reaches the caller with its code and its structured details intact.

## Risks

- **A per-handle connection loses the pool's acquire timeout.** Mitigation: the handle's lock carries its own deadline (`Condvar::wait_timeout`), and SQLite's busy handler stays the second bound — five seconds, "a cap, not a wait guarantee" (`crates/mindcore-sqlite/src/store.rs:24`, `:87-89`).
- **Crate count is not wall clock.** The closure sizes above are counts, not build time: `libsqlite3-sys` compiles bundled C and `sqlx-macros` and `tokio-macros` are procedural macros, and neither shows up in a count. Removing the runtime context is a behavioural contract, not a build-time win.
- **The synchronous entry points now drive their own futures.** A caller that invokes one from inside an async context blocks that thread until the future resolves; the served surface's blocking callbacks already run on a blocking pool, and a host that calls them from a task is calling them wrong.
- **Building `sqlx` without a runtime feature is a claim to verify, not one the docs make.** The documentation says the SQLite driver "is runtime-agnostic, including its integration with the query macros" and that "the use of nearly any async function in the API will panic without at least one runtime feature enabled" (docs.rs `sqlx`); the migrator, the transaction path and the query macros have to be exercised on a bare executor before this record's criterion holds.
- **The provider-facing signature changes.** The deadline's timer becomes an injected capability, so `before_deadline` and the workflow entry points take one more argument; `Reasoner`, `PolicyHook` and `DomainLens` stay object-safe and host-supplied.
- **Git work off the engine thread moves its failures across a thread boundary.** The refusal keeps its code and details, and a join error is a refusal of its own rather than a panic on the engine thread.
- **The engine thread still runs the family's own CPU work** — validation, canonical compilation and projection stay where the caller polls them. Only I/O leaves the thread, so a very large document is still the caller's cost.
