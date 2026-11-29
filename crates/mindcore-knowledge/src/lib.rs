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
pub mod store;
pub mod validator;

pub use compiler::{CanonicalCompiler, VERSION};
