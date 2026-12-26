use nix::errno::Errno;
use xpanel_core::protocol::HelperErrorPayload;
use xpanel_core::{ErrorCode, no_room};

#[derive(Debug, Clone)]
pub struct HelperError {
    pub code: ErrorCode,
    pub errno: i32,
    pub errno_name: &'static str,
    pub message: String,
    pub reason: Option<&'static str>,
}

impl HelperError {
    pub fn new(code: ErrorCode, errno: i32, message: impl Into<String>) -> Self {
        Self {
            code,
            errno,
            errno_name: errno_to_name(errno),
            message: message.into(),
            reason: None,
        }
    }

    pub fn with_reason(
        code: ErrorCode,
        errno: i32,
        reason: &'static str,
        message: impl Into<String>,
    ) -> Self {
        Self {
            code,
            errno,
            errno_name: errno_to_name(errno),
            message: message.into(),
            reason: Some(reason),
        }
    }

    pub fn from_errno(err: i32, prefix: &str) -> Self {
        let code = errno_to_xpanel_code(err);
        let errno_name = errno_to_name(err);
        let desc = Errno::from_raw(err).desc();
        Self {
            code,
            errno: err,
            errno_name,
            message: no_room(&std::io::Error::from_raw_os_error(err)).map_or_else(
                || format!("{prefix}: {desc} ({errno_name})"),
                |refusal| refusal.message,
            ),
            reason: None,
        }
    }

    pub fn from_nix(err: Errno, prefix: &str) -> Self {
        Self::from_errno(err as i32, prefix)
    }

    pub fn from_io(err: &std::io::Error, prefix: &str) -> Self {
        let raw = err.raw_os_error().unwrap_or(libc::EIO);
        Self::from_errno(raw, prefix)
    }

    pub fn into_payload(self) -> HelperErrorPayload {
        HelperErrorPayload {
            code: self.code.as_str().to_string(),
            errno: self.errno,
            errno_name: self.errno_name.to_string(),
            message: self.message,
            reason: self.reason.map(str::to_string),
        }
    }
}

pub type HelperResult<T> = std::result::Result<T, HelperError>;

pub const fn errno_to_name(err: i32) -> &'static str {
    match err {
        0 => "OK",
        libc::EPERM => "EPERM",
        libc::ENOENT => "ENOENT",
        libc::EIO => "EIO",
        libc::EBADF => "EBADF",
        libc::EAGAIN => "EAGAIN",
        libc::ENOMEM => "ENOMEM",
        libc::EACCES => "EACCES",
        libc::EEXIST => "EEXIST",
        libc::EXDEV => "EXDEV",
        libc::ENOTDIR => "ENOTDIR",
        libc::EISDIR => "EISDIR",
        libc::EINVAL => "EINVAL",
        libc::ENOSPC => "ENOSPC",
        libc::EROFS => "EROFS",
        libc::EMLINK => "EMLINK",
        libc::EOVERFLOW => "EOVERFLOW",
        libc::EPROTO => "EPROTO",
        libc::ELOOP => "ELOOP",
        libc::ENAMETOOLONG => "ENAMETOOLONG",
        libc::ENOSYS => "ENOSYS",
        libc::ENOTEMPTY => "ENOTEMPTY",
        libc::EDQUOT => "EDQUOT",
        _ => "EUNKNOWN",
    }
}

pub const fn errno_to_xpanel_code(err: i32) -> ErrorCode {
    match err {
        libc::ENOENT | libc::ENOTDIR => ErrorCode::NotFound,
        libc::EEXIST | libc::ENOTEMPTY | libc::EISDIR => ErrorCode::Conflict,
        libc::EDQUOT | libc::ENOSPC | libc::EMLINK => ErrorCode::LimitExceeded,
        libc::EACCES | libc::EPERM | libc::ELOOP | libc::EXDEV | libc::EAGAIN | libc::EROFS => {
            ErrorCode::Forbidden
        }
        libc::ENOSYS => ErrorCode::PreconditionFailed,
        libc::EINVAL | libc::ENAMETOOLONG => ErrorCode::Validation,
        _ => ErrorCode::ConfigTestFailed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_full_account_is_told_so_and_not_with_an_error_name() {
        let full = HelperError::from_errno(libc::EDQUOT, "write");
        assert_eq!(full.errno_name, "EDQUOT");
        assert!(
            full.message
                .starts_with("The account has used all of its disk space")
        );
        let other = HelperError::from_errno(libc::EACCES, "write");
        assert!(other.message.starts_with("write: "));
    }
}
