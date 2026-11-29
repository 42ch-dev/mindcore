//! Knowledge layer: the canonical document grammar, its deterministic
//! compiler, and the write-gate lineage validator.
//!
//! [`compiler::CanonicalCompiler`] implements [`mindcore_spi::knowledge::Compiler`]
//! as a pure function of the submitted bytes; [`digest`] holds the three
//! digests and the drift normaliser; [`metadata`] the block parser;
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

pub mod compiler;
pub mod digest;
pub mod grammar;
pub mod lineage;
pub mod metadata;
pub mod validator;

pub use compiler::{CanonicalCompiler, VERSION};
