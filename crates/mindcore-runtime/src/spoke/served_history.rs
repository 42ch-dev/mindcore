//! The served history faces — the one port a face installs, the grant rule it shares with the
//! knowledge face, and the cold path's document history, log and diff.
//!
//! `HistoryPort` methods take the admitted [`Principal`], so history needs no `Scope.extensions`
//! binding: the grant to read is the caller's own, in the space the request scope names. The
//! history face grants no access the knowledge face does not (`serving-seam.md`): a replay needs
//! `knowledge_read`, the equivalent of a knowledge get, and a prune needs one grant covering both
//! `knowledge_write` and `knowledge_read`, the equivalent of a knowledge put whose anchor read
//! passes through `get`.
//!
//! An **authorization** refusal is the knowledge face's own fixed `NOT_AUTHORIZED` with no
//! `details`, byte for byte: a refusal for want of a capability is the same answer the equivalent
//! knowledge get or put gives, and it names no caller, capability or space. An **admission**
//! refusal is not identical across the two faces: Connect's knowledge branch replaces every
//! admission `Reject` with its own constant, while its history branch returns this callback's
//! `Reject` verbatim — the Mind admission's own message. Both carry `NOT_AUTHORIZED`, neither
//! carries `details`, and neither reaches a port.
//!
//! The port exists only to serve a Connect face, so it compiles with `serving`; the cold-path
//! reads are transport-free and the in-process ingest and scoped entry use them by default.

mod reads;

#[cfg(feature = "serving")]
mod port;

#[cfg(feature = "serving")]
pub use port::MindHistoryPort;
pub use reads::{MindHistoryReads, ServedRevision};
