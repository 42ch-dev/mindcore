//! Knowledge layer: the canonical document grammar, its deterministic
//! compiler, and the write-gate lineage validator.
//!
//! [`compiler::CanonicalCompiler`] implements [`mindcore_spi::knowledge::Compiler`]
//! as a pure function of the submitted bytes; the private `digest` and `metadata`
//! modules hold the three digests, the drift normaliser and the block parser;
//! [`grammar`] one constant per document-local refusal rule; [`validator`]
//! the write-gate rules a single compilation cannot see, with [`lineage`]
//! holding its DTOs.
//!
//! # Compile/validate purity boundary
//!
//! Those six modules — `compiler`, `grammar`, `metadata`, `digest`, `validator`,
//! `lineage` — are this crate's compile and validate surface, and none of them
//! names `gix`, `serde_json`, `std::time`, `std::net` or a randomness source:
//! they reach `pulldown-cmark`, `blake3`, `std` and the `mindcore-spi` knowledge
//! API and nothing else. That seam is consumed as DTOs and implemented as the
//! `Compiler` trait — [`compiler::CanonicalCompiler`] is the implementation, so
//! the boundary is a dependency edge, not a data shape. A store provider living
//! beside them may read the clock and the process; the compile path may not,
//! which is what makes a [`Compilation`] a function of the submitted bytes alone.
//! Scanning those six files for those names is the check — see the purity note on
//! [`compiler`] for the one dependency-internal caveat.
//!
//! [`Compilation`]: mindcore_spi::knowledge::Compilation
//!
//! # The store, and why it lives here
//!
//! [`store`] is the bare-Git `DocumentStore` provider: one repository per tenant,
//! no working tree, one ref edit with an explicit precondition per write, and the
//! attempt, staging, batch, lineage and settlement namespaces under
//! `refs/mindcore/`. It shares this crate with the compile path because both are
//! the knowledge domain's implementation, not because they share a dependency
//! edge — `gix` is the store's alone, and the purity boundary above is what keeps
//! that visible.
//!
//! ## Why the store is one module tree with a narrow public facade
//!
//! The store is split by responsibility — encoding and ref names, objects, attempts and staging,
//! the batch decision, settlement and recovery, history, lineage — and each module owns one
//! question. Those implementation modules are private, and the `store` module is the facade over
//! them: it re-exports the provider (`GitDocumentStore`), the types the seam names, and the
//! ref-identity helpers (`operation_id`, `operation_of`, `OperationId`, `AttemptState`,
//! `SettledRecord`), and it defines the read-only view (`ReadOnlyStore`, with `open_contained` and
//! `ExportedVersion`) beside `Repo` and its compare-and-swap primitives, which the provider's own
//! documentation names, so a caller can open a repository without a second convention. What a
//! consumer does not get is a module to reach into: no writable ref edit, no object helper, nothing
//! that would let it bypass the fences and state transitions the store maintains. The crate's own
//! tests reach the internals through `cfg(test)` and through `pub(crate)` constructors such as
//! `open_raw`, so the boundary is real without costing the tests their access.
//!
//! ## The diagnostic surface
//!
//! One documented part of that facade is diagnostic state, and it is supported read-only API rather
//! than test-only reach. Five items report what the instrumented store paths cost: the process-global
//! [`store::reads`] tally — `(document reads, commit reads, parent-link reads)` since
//! [`store::reads::reset`], instrumented operation attempts rather than a physical I/O meter — and
//! four per-`GitDocumentStore` counters,
//! [`ancestry_queries`] / [`reset_ancestry_queries`] beside
//! [`reaches`](store::GitDocumentStore::reaches), and [`blob_reads_for`] / [`reset_blob_reads`]
//! beside the `DocumentStore::blob` deliveries.
//!
//! They are public because the read-cost and receipt contracts are asserted from integration test
//! binaries, which link this crate as an ordinary dependency, so `cfg(test)` cannot hide them. Each
//! is a diagnostic only: only the instrumented paths are metered — a read performed by another
//! route, such as the read-only export view's `head`, leaves these counts untouched — none performs
//! an authorization check, none is a synchronization primitive or an input to a decision, and none
//! returns document bytes, tenant identity or caller identity — only the defined counts since its
//! last reset, under the relaxed-counter caveat it documents.
//!
//! [`ancestry_queries`]: store::GitDocumentStore::ancestry_queries
//! [`reset_ancestry_queries`]: store::GitDocumentStore::reset_ancestry_queries
//! [`blob_reads_for`]: store::GitDocumentStore::blob_reads_for
//! [`reset_blob_reads`]: store::GitDocumentStore::reset_blob_reads
//!
//! ## Why the `gix` umbrella crate, and why these two features
//!
//! The store reads and writes loose objects and refs, and never the network, a
//! worktree or a checkout, so it takes `gix` with `default-features = false`. The
//! defaults would pull the `max-performance` bundle, the encoding transcoding
//! tables, and the worktree and index components this provider has no use for;
//! the broader component bundles are off for the same reason. Exactly two
//! features are on:
//!
//! - `sha1` — the crate does not compile with no hash algorithm enabled, and every
//!   object id this store names is a SHA-1 id.
//! - `parallel` — the repository data structures are `Send + Sync` only with it,
//!   and `DocumentStore: Send + Sync` requires that across every async method.
//!
//! `max-control` (the pack-cache LRU) is deliberately absent: the store reads
//! loose objects and packs only through a later maintenance pass, so the cache is
//! added if that pass is measured slow. Every API the store calls — `init_bare`,
//! `open`, `write_blob`, `write_object`, `new_commit_as`, `find_commit`,
//! `find_tree`, `find_blob`, `try_find_reference`, `edit_references_as` with a
//! single edit — is ungated in the umbrella crate. The per-feature rationale is
//! repeated beside the declaration in `Cargo.toml`.
//!
//! # The projection classification
//!
//! [`projection`] classifies one document's cursor against its head — the six-row table of the
//! projection spec's §2.2. Like the compile path it is pure of the clock and the pool, and it
//! names no store either: the caller hands it the cursor and the chain it already read, and it
//! answers what to do — adopt, catch up, reindex, or refuse a desync.
//!
//! # The grammar, and why the parser is pinned
//!
//! The dialect, its rule list and the digest definitions live in
//! `docs/grammar.md` beside this crate. That page is normative: a byte sequence
//! this compiler accepts or refuses is described there by name, and a change to
//! either is a change to both.
//!
//! Fence recognition and container structure come from the parser, so
//! [`compiler::VERSION`] names an output contract that is only valid together with
//! the exact parser release it was derived against. That release is pinned with an
//! exact requirement in `Cargo.toml`, not a compatible range: a consumer's own
//! lockfile would otherwise select a different patch release while the compiler
//! version — a derivation-cache key component — stayed the same. Any parser upgrade
//! that changes a derived output therefore requires a compiler version bump, and
//! `canonical-knowledge/2` is the current such contract.

pub mod compiler;
mod digest;
pub mod grammar;
pub mod lineage;
mod metadata;
pub mod projection;
pub mod standard_id;
pub mod store;
pub mod validator;

pub use compiler::{CanonicalCompiler, VERSION};
