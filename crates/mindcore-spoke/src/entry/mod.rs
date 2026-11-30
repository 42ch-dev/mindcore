//! The write entry: per-tenant storage handles and the state machines that drive a write through
//! the bare-Git store.

pub mod authority;
pub mod intent;
pub mod receipt;

pub use authority::TenantRepos;
