//! Host lifecycle coordinator, trust verification, unit rendering, kernel quota,
//! management TLS, release verification, installation transitions, and cutover.

pub mod cutover;
pub mod error;
pub mod kernel_quota;
pub mod release;
pub mod tls;
pub mod transition;
pub mod trust;
pub mod units;

pub use error::{LifecycleError, Result};
