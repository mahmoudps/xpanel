//! Host lifecycle coordinator, trust verification, unit rendering, kernel quota,
//! management TLS, release verification and installation transitions.

pub mod account_calendars;
pub mod account_database;
pub mod error;
pub mod inplace;
pub mod kernel_quota;
pub mod keys;
pub mod release;
pub mod release_index;
pub mod safe_path;
#[cfg(test)]
pub(crate) mod test_dir;
pub mod tls;
pub mod transition;
pub mod trust;
pub mod units;

pub use error::{LifecycleError, Result};
