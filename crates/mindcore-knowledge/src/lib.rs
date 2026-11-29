//! Knowledge layer: the canonical document grammar and its deterministic
//! compiler.
//!
//! [`compiler::CanonicalCompiler`] implements [`mindcore_spi::knowledge::Compiler`]
//! as a pure function of the submitted bytes; [`digest`] holds the three
//! digests and the drift normaliser; [`metadata`] the block parser;
//! [`grammar`] one constant per refusal rule.

pub mod compiler;
pub mod digest;
pub mod grammar;
pub mod metadata;

pub use compiler::{CanonicalCompiler, VERSION};
