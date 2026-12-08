# ADR: The base runs on the host's executor and system services — no runtime, no timer thread, no process-global state

Status: proposed — a Native Shell module's exported `async fn` runs as a task of the core on the engine thread, so three things the base owns today decide where its work runs and none of them is the host's: the deadline timer spins a helper thread of its own, the Knowledge store does its Git work on the caller's thread, and one guard is a process-global static
Date: 2026-12-08
Class: architecture
Scope: Which parts of the Native Shell Rust system surface the family adopts and which it does not; who owns the executor, the deadline timer, the threads and the lifecycle of a handle; where blocking work runs; what a dropped call may leave behind; and how a refusal crosses the boundary
Related: `2026-12-08-mind-access-as-an-nshm.md`, `2026-11-20-embedded-sqlite-storage.md`, `2026-11-20-deadline-timer.md`, `2026-11-20-spi-capability-boundary.md`, `2026-11-27-bare-git-knowledge-store.md`, `2026-11-27-machine-owned-knowledge-writes.md`, `2026-11-28-shutdown-write-before-read.md`, `2026-12-05-public-crate-release-boundary.md`

## Problem

A Native Shell application runs its own code on one **engine thread**, and a module's exported `async fn` runs there as a task of the core: "futures run on the engine thread (they may hold signals and other `!Send` handles) by a small executor of the core, polled inside a tokio runtime's context, so the tokio ecosystem works in them: network and file IO, channels; `Send` work goes to the runtime's threads" (`longbridge/nsh`, `crates/nsh-core/src/element/task.rs`, module documentation; `Executor::poll_ready` enters the surface's runtime `Handle` while it polls). The engine's free functions are how a module reaches the rest: `spawn` for a task, `blocking` and `background` for work that must not hold the engine thread, `timer`/`timer_until` for waiting, `run_on_main_thread` for APIs that only work on the platform's main thread (`crates/nsh-core/src/element/ambient.rs`; nsh.dev/docs/rust).

Three things in this family decide where its work runs, and none of them is the host's:

1. **The deadline timer owns a thread.** `before_deadline` bounds a provider call with `futures_timer::Delay` (`crates/mindcore-spi/src/workflows.rs:1270`), and `Delay::new` binds to "the default timer for this thread", which "will be spun up in a helper thread on first use" (docs.rs `futures-timer` 3.0.4). That helper thread outlives every call, belongs to no handle, and the host cannot shut it down. The SPI chose it deliberately — "Executor-independent timer: the deadline must bound provider futures without this crate depending on a runtime" (`crates/mindcore-spi/Cargo.toml`) — and the property is right while the thread is not.
2. **The Knowledge store's `async fn`s do their Git work on the caller's thread.** `DocumentStore::stage_attributed` and `publish_batch_typed` are `async` (`crates/mindcore-knowledge/src/store/mod.rs:520-553`) and delegate to `stage::stage` and `batch::publish_batch_typed` over `gix`, which is synchronous; the crate's non-test code contains no `spawn_blocking`, no `block_in_place` and no thread hand-off. Under a Native Shell application that thread is the one that also draws the windows, so a document write holds the surface for as long as the repository takes.
3. **One guard is process-global.** The ingest execution guard is `static IN_FLIGHT: LazyLock<Mutex<BTreeSet<String>>>` keyed by authority directory, space, requester and run id (`crates/mindcore-runtime/src/ingest.rs:653`), so two Minds in one process share it.

Two more facts constrain the shape. `SqlitePool` "does require runtime support for timeouts and spawning internal management tasks", while the SQLite driver itself "is runtime-agnostic" (docs.rs `sqlx`), and each `SqliteConnection` owns a background worker thread that ends when the connection is dropped or closed (docs.rs `sqlx::SqliteConnection`). And a Native Shell call can be dropped: "Every path that drops a call settles its promise … the ops the engine drops when the script stops reject theirs" (`longbridge/nsh`, `docs/dev/rust-classes.md`), so a write must be safe to drop mid-flight.

## Proposal

The family owns no executor, no timer thread and no process-global state; the host's system services carry all three.

1. **No runtime of its own.** No crate in the family constructs a `tokio::runtime::Runtime`, and no production code calls `tokio::spawn` — already true: every `tokio::spawn` and `tokio::time` in the family sits inside a `mod tests` (`crates/mindcore-knowledge/src/store/{batch,recovery,publish,stage}.rs`, `crates/mindcore-spoke/src/entry/batch.rs`, `crates/mindcore-sqlite/src/{knowledge,projection}.rs`). Work runs on whatever polls the call: a core task on a Native Shell engine thread, a host runtime in the sidecar daemon, a test runtime in `cargo test`. `tokio::sync` primitives stay; they need no reactor.
2. **Deadlines come from the host's timer.** `before_deadline` takes its timer future from an injected capability instead of constructing one: a Native Shell host passes `nsh_core::element::timer_until`, a daemon host passes its own. The SPI keeps its executor-independence and owns no thread, and dropping the provider future at expiry stays the cancellation mechanism (`crates/mindcore-spi/src/workflows.rs:1265-1281`).
3. **Blocking work leaves the engine thread.** The Knowledge store's Git work runs through the host's blocking seam — `nsh_core::element::blocking` under a Native Shell host — so a document write never holds the thread that draws the windows. SQL statements already run on the connection's own worker thread; the caller only awaits a channel.
4. **One connection per handle, not a pool.** The store opens one `SqliteConnection`, which is the policy its own options already state — "One connection serializes that database's writes" (`crates/mindcore-sqlite/src/store.rs:16-17`) — instead of a `SqlitePool` with `max_connections(1)` (`:105-107`). No pool management task is spawned on the host's runtime, and the only thread a handle owns is the connection's, which ends when the host closes it.
5. **No process-global state.** The ingest guard becomes per-Mind handle state. Native Shell's own scoping is per surface (`global::<T>()`) and per VM (`System::locals`); nothing in the family keeps a process-wide registry, a singleton Mind or shared mutable state between Minds, and a closed handle leaves nothing behind.
6. **Every write is safe to drop.** A dropped call leaves no half-written record: an uncommitted transaction rolls back, and a Knowledge write's attempt and intent records make an interrupted attempt recoverable through the receipt (`2026-11-27-machine-owned-knowledge-writes.md`). A deadline that elapses after a write transaction has begun does not interrupt it, the rule `crates/mindcore-spi/src/workflows.rs:299-316` already states.
7. **Confinement is the crate's own.** Native Shell does not gate Rust's `std::fs`; `System::readable_file` checks a path against the `capabilities.fs.read` roots for reads only, and Rust code "is native code compiled into the app and runs with the app's trust" (nsh.dev/docs/sandbox-and-capabilities). The store root is the host's argument, every path the family writes is resolved under it, and no capability declaration is claimed for it.
8. **No Native Shell UI, network or capability surface.** The family opens no socket and reads no credential, so it needs no `fetch`, no capability entry and no `[package.metadata.nsh]` declaration. It shows no system UI, so it needs no `run_on_main_thread`, no file dialog and no path hand-off. It does not read `System::data_dir` or `System::paths` for the store root: the host hands the root.
9. **Typed refusals.** A refusal crosses as `Result<T, JsError>` carrying `code` and its structured fields, so a `SpokeReject`'s code, message and details survive the boundary and the promise is the one failure channel.

**Ablation.** The injected timer capability — removal puts a helper thread back under the SPI, which is the one background thread the host cannot shut down. The blocking seam for the Knowledge store — removal puts Git work on the engine thread that draws the windows. One connection per handle — removal brings back a pool that needs a runtime for timeouts and spawns management tasks on the host's runtime, for a store whose write policy is already one connection. `Result<T, JsError>` — removal turns a typed refusal into a message, and a caller that switches on `code` loses the refusal's identity.

## Alternatives considered

- **Keep `futures-timer`.** Rejected: its default timer is a helper thread that outlives every call and that the host cannot shut down; the executor-independence it was chosen for is kept by injecting the timer instead.
- **Use `tokio::time` directly in the SPI.** Rejected: it makes the published SPI depend on a runtime, which is the property its manifest comment exists to avoid, and a host that polls the SPI's futures outside a tokio context would panic rather than refuse.
- **Keep `SqlitePool`.** Rejected: it requires runtime support for timeouts and spawns internal management tasks on the host's runtime; one connection is already the store's write policy, so the pool buys nothing a handle needs.
- **Keep the Knowledge store's Git work on the caller's thread.** Rejected: under a Native Shell application that thread also commits the frame that draws the windows.
- **Let the host virtual filesystem (`System::filesystem`) carry the store.** Rejected: it is the application's data-directory storage for the VM, and SQLite needs a real file on native targets; the store root stays the host's argument.
- **Adopt the engine's ambient services wholesale** — `access()`, `engine_id()`, `data_dir()`, `global::<T>()`. Rejected: none of them is a capability the family needs, and a module that guards nothing should read no grant.

## Acceptance criteria

- A search of the family's non-test code finds no `tokio::runtime::Runtime`, no `tokio::spawn`, no `futures_timer`, no `spawn_blocking` outside the host seam, and no process-global mutable static.
- A deadline that elapses during a host `Reasoner` call answers the deadline refusal, writes nothing, and drops the reasoner's future; no helper thread is created by the call.
- A Knowledge document write under a Native Shell host runs its Git work off the engine thread, and a test asserts that the engine thread is not held across the write.
- A store handle owns exactly one connection, and closing it ends the connection's worker thread; no pool management task is spawned.
- Two Minds in one process: closing one leaves the other unaffected, and no static in the family changes.
- A call dropped mid-write leaves no half-written record, and the receipt answers the caller's own request id.
- The crate writes nothing outside the store root, opens no socket and reads no credential.
- A refusal reaches the caller with its code and its structured details intact.
- `cargo test` exercises the whole surface against a temporary root with no Native Shell runtime present.

## Risks

- **A per-handle connection loses the pool's acquire timeout.** SQLite's own busy handler stays the contention bound — five seconds, "a cap, not a wait guarantee" (`crates/mindcore-sqlite/src/store.rs:24`, `:87-89`) — so a contended write is bounded by SQLite rather than by a pool.
- **The provider-facing signature changes.** The deadline's timer becomes an injected capability, so `before_deadline` and the workflow entry points take one more argument; `Reasoner`, `PolicyHook` and `DomainLens` stay object-safe and host-supplied.
- **Git work off the engine thread moves its failures across a thread boundary.** The refusal keeps its code and details, and a join error is a refusal of its own rather than a panic on the engine thread.
- **The engine thread still runs the family's own CPU work** — validation, canonical compilation and projection stay where the caller polls them. Only I/O leaves the thread, so a very large document is still the caller's cost.
