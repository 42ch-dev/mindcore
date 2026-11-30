//! The write entry: per-tenant storage handles and, from the tasks that follow, the state machines
//! that drive a write through the bare-Git store.

pub mod authority;

pub use authority::TenantRepos;
