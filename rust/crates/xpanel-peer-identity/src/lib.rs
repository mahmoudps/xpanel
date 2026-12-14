//! Pure-Rust AF_UNIX socket ownership, `SO_PEERCRED`, and `NETLINK_SOCK_DIAG`
//! peer verification (`getSocketPeerCred`, `getUnixSocketPeer`, `openListener`, `acceptPeer`),
//! with an optional `napi` feature for Phase 4A Node integration.

use std::os::fd::{OwnedFd, RawFd};
use std::path::PathBuf;
use xpanel_core::{ErrorCode, Result, XpanelError};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KernelPeerCredentials {
    pub uid: u32,
    pub gid: u32,
    pub pid: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UnixSocketPeerRelation {
    pub socket_inode: u32,
    pub peer_inode: u32,
    pub cookie_lo: u32,
    pub cookie_hi: u32,
}

#[derive(Debug)]
pub struct AcceptedPeer {
    pub fd: OwnedFd,
    pub cred: KernelPeerCredentials,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListenerConfig {
    pub socket_path: PathBuf,
    pub gid: u32,
    pub mode: u32,
    pub backlog: i32,
}

/// Core pure-Rust peer verification contract (`SO_PEERCRED` + `NETLINK_SOCK_DIAG`).
pub trait PeerIdentityVerifier {
    fn get_socket_peer_cred(&self, fd: RawFd) -> Result<KernelPeerCredentials>;
    fn get_unix_socket_peer(&self, fd: RawFd) -> Result<UnixSocketPeerRelation>;
}

/// Placeholder constructor for Wave 2 implementation.
pub fn unimplemented_peer_error() -> XpanelError {
    XpanelError::new(
        ErrorCode::PreconditionFailed,
        "xpanel-peer-identity kernel verifier is awaiting Wave 2 implementation",
    )
}

#[cfg(feature = "napi")]
pub mod napi_addon {
    //! Phase 4A N-API bindings (`openListener`, `acceptPeer`, `verifyListenerSocket`,
    //! `closeListener`, `closeFd`, `getSocketPeerCred`, `getUnixSocketPeer`) implemented in Wave 2.
    use napi_derive::napi;

    #[napi(object)]
    pub struct JsKernelPeerCredentials {
        pub uid: u32,
        pub gid: u32,
        pub pid: i32,
    }
}
