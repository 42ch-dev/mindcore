//! Knowledge layer: the canonical document grammar, its deterministic
//! compiler, and the write-gate lineage validator.
//!
//! [`compiler::CanonicalCompiler`] implements [`mindcore_spi::knowledge::Compiler`]
//! as a pure function of the submitted bytes; [`digest`] holds the three
//! digests and the drift normaliser; [`metadata`] the block parser;
//! [`grammar`] one constant per document-local refusal rule; [`validator`]
//! the write-gate rules a single compilation cannot see, with [`lineage`]
//! holding its DTOs.

pub mod compiler;
pub mod digest;
pub mod grammar;
pub mod lineage;
pub mod metadata;
pub mod validator;

pub use compiler::{CanonicalCompiler, VERSION};
