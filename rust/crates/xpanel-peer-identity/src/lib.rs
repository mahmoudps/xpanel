//! Pure-Rust AF_UNIX socket ownership, `SO_PEERCRED`, and `NETLINK_SOCK_DIAG`
//! peer verification (`openListener`, `acceptPeer`, `verifyListenerSocket`,
//! `closeListener`, `closeFd`, `getSocketPeerCred`, `getUnixSocketPeer`),
//! with an optional `napi` feature for Phase 4A Node integration.

mod linux;
mod policy;

#[cfg(feature = "napi")]
pub mod napi_addon;

use std::os::fd::{OwnedFd, RawFd};
use std::path::PathBuf;
use xpanel_core::Result;

pub use linux::{
    PeerListener, close_fd, get_socket_peer_cred, get_unix_socket_peer,
};
pub use policy::{
    assert_valid_kernel_peer_credentials, normalize_allowed_peer_uids,
    resolve_provisioned_peer_uids, resolve_service_primary_gid,
};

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

/// Core pure-Rust peer verification and AF_UNIX listener contract (`SO_PEERCRED` + `NETLINK_SOCK_DIAG`).
pub trait PeerIdentityVerifier {
    fn open_listener(&self, config: &ListenerConfig) -> Result<PeerListener>;
    fn accept_peer(&self, listener: &PeerListener) -> Result<Option<AcceptedPeer>>;
    fn verify_listener_socket(&self, listener: &PeerListener) -> bool;
    fn close_listener(&self, listener: &mut PeerListener);
    fn close_fd(&self, fd: RawFd);
    fn get_socket_peer_cred(&self, fd: RawFd) -> Result<KernelPeerCredentials>;
    fn get_unix_socket_peer(&self, fd: RawFd) -> Result<UnixSocketPeerRelation>;
}

/// Default Linux kernel verifier backed by `AF_UNIX`, `SO_PEERCRED`, and `NETLINK_SOCK_DIAG`.
#[derive(Debug, Default, Clone, Copy)]
pub struct LinuxPeerIdentityVerifier;

impl PeerIdentityVerifier for LinuxPeerIdentityVerifier {
    fn open_listener(&self, config: &ListenerConfig) -> Result<PeerListener> {
        PeerListener::open(config)
    }

    fn accept_peer(&self, listener: &PeerListener) -> Result<Option<AcceptedPeer>> {
        listener.accept()
    }

    fn verify_listener_socket(&self, listener: &PeerListener) -> bool {
        listener.verify_socket()
    }

    fn close_listener(&self, listener: &mut PeerListener) {
        listener.close();
    }

    fn close_fd(&self, fd: RawFd) {
        linux::close_fd(fd);
    }

    fn get_socket_peer_cred(&self, fd: RawFd) -> Result<KernelPeerCredentials> {
        linux::get_socket_peer_cred(fd)
    }

    fn get_unix_socket_peer(&self, fd: RawFd) -> Result<UnixSocketPeerRelation> {
        linux::get_unix_socket_peer(fd)
    }
}

pub fn open_listener(config: &ListenerConfig) -> Result<PeerListener> {
    PeerListener::open(config)
}

pub fn accept_peer(listener: &PeerListener) -> Result<Option<AcceptedPeer>> {
    listener.accept()
}

pub fn verify_listener_socket(listener: &PeerListener) -> bool {
    listener.verify_socket()
}

pub fn close_listener(listener: &mut PeerListener) {
    listener.close();
}
