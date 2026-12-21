//! Host lifecycle coordinator, trust verification, unit rendering, kernel quota,
//! management TLS, release verification and installation transitions.

pub mod error;
pub mod inplace;
pub mod kernel_quota;
pub mod release;
#[cfg(test)]
pub(crate) mod test_dir;
pub mod tls;
pub mod transition;
pub mod trust;
pub mod units;

pub use error::{LifecycleError, Result};
