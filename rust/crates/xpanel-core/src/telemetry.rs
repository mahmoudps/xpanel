//! The disk limit of an account in bytes.

use crate::{ErrorCode, Limit, Result, XpanelError};

pub const BYTES_PER_MB: u64 = 1024 * 1024;
pub const MAX_DISK_MB: u64 = 9_007_199_254_740_991 / BYTES_PER_MB; // floor(MAX_SAFE_INTEGER / 1MiB)

pub fn quota_bytes(disk_mb: Limit) -> Result<Option<u64>> {
    match disk_mb {
        Limit::Unlimited => Ok(None),
        Limit::Bounded(mb) => {
            if mb > MAX_DISK_MB {
                return Err(XpanelError::new(
                    ErrorCode::Validation,
                    format!(
                        "disk limit must be an integer of MB between 0 and {MAX_DISK_MB}, or \"unlimited\""
                    ),
                ));
            }
            Ok(Some(mb * BYTES_PER_MB))
        }
    }
}
