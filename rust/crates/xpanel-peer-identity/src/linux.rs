//! Linux kernel `AF_UNIX` listener ownership, `SO_PEERCRED`, and `NETLINK_SOCK_DIAG`
//! (`AF_UNIX` + `SO_COOKIE` + `UDIAG_SHOW_PEER`) verification.

use std::ffi::CString;
use std::mem::{size_of, zeroed};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::Mutex;
use xpanel_core::{ErrorCode, Result, XpanelError};

use crate::{AcceptedPeer, KernelPeerCredentials, ListenerConfig, UnixSocketPeerRelation};

const DEFAULT_BACKLOG: i32 = 32;
const SUN_PATH_MAX: usize = 108;

const SOCK_DIAG_BY_FAMILY: u16 = 20;
const UDIAG_SHOW_PEER: u32 = 0x0000_0004;
const UNIX_DIAG_PEER: u16 = 2;
const UNIX_DIAG_SHUTDOWN: u16 = 6;
const TCP_ESTABLISHED: u8 = 1;
const NETLINK_DEADLINE_MS: i64 = 250;
const NETLINK_MAX_ATTEMPTS: usize = 8;

static UMASK_LOCK: Mutex<()> = Mutex::new(());

#[repr(C)]
#[derive(Clone, Copy)]
struct UnixDiagReq {
    sdiag_family: u8,
    sdiag_protocol: u8,
    pad: u16,
    udiag_states: u32,
    udiag_ino: u32,
    udiag_show: u32,
    udiag_cookie: [u32; 2],
}

#[repr(C)]
struct UnixDiagQuery {
    header: libc::nlmsghdr,
    request: UnixDiagReq,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct UnixDiagMsg {
    udiag_family: u8,
    udiag_type: u8,
    udiag_state: u8,
    pad: u8,
    udiag_ino: u32,
    udiag_cookie: [u32; 2],
}

#[repr(C, align(8))]
struct AlignedNetlinkResponse([u8; 8192]);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PeerKernelError {
    pub(crate) native_code: &'static str,
    pub(crate) message: &'static str,
}

impl PeerKernelError {
    const fn new(native_code: &'static str, message: &'static str) -> Self {
        Self {
            native_code,
            message,
        }
    }
}

impl From<PeerKernelError> for XpanelError {
    fn from(err: PeerKernelError) -> Self {
        let code = match err.native_code {
            "EEXIST" => ErrorCode::Conflict,
            _ => ErrorCode::PreconditionFailed,
        };
        XpanelError::new(code, err.message)
    }
}

fn unavailable_relation_error() -> PeerKernelError {
    PeerKernelError::new(
        "UNIX_SOCKET_RELATION_UNAVAILABLE",
        "the held Unix socket has no verified live kernel peer relation",
    )
}

const fn align4(len: usize) -> usize {
    (len + 3) & !3
}

fn last_errno() -> i32 {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

fn lstat_cpath(cpath: &CString) -> std::result::Result<libc::stat, i32> {
    let mut st: libc::stat = unsafe { zeroed() };
    let rc = unsafe { libc::lstat(cpath.as_ptr(), &mut st) };
    if rc == 0 {
        Ok(st)
    } else {
        Err(last_errno())
    }
}

fn fstat_fd(fd: RawFd) -> std::result::Result<libc::stat, i32> {
    let mut st: libc::stat = unsafe { zeroed() };
    let rc = unsafe { libc::fstat(fd, &mut st) };
    if rc == 0 {
        Ok(st)
    } else {
        Err(last_errno())
    }
}

fn is_socket_mode(st_mode: libc::mode_t) -> bool {
    (st_mode & libc::S_IFMT) == libc::S_IFSOCK
}

fn unlink_if_matching(cpath: &CString, dev: u64, ino: u64) {
    if cpath.as_bytes().is_empty() {
        return;
    }
    if let Ok(st) = lstat_cpath(cpath) {
        if is_socket_mode(st.st_mode) && (st.st_dev as u64) == dev && (st.st_ino as u64) == ino {
            unsafe {
                libc::unlink(cpath.as_ptr());
            }
        }
    }
}

fn peer_monotonic_ms() -> Option<i64> {
    let mut now: libc::timespec = unsafe { zeroed() };
    let rc = unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut now) };
    if rc != 0 {
        return None;
    }
    let sec_ms = (now.tv_sec as i64).checked_mul(1000)?;
    let nsec_ms = (now.tv_nsec as i64) / 1_000_000;
    sec_ms.checked_add(nsec_ms)
}

/// Active Linux `AF_UNIX` listener pinned by `(st_dev, st_ino, uid=0, gid, mode)`.
///
/// Dropping or closing a `PeerListener` unlinks its socket path only if `lstat` still
/// matches the original socket inode and device, preventing blind unlinking of replaced files.
#[derive(Debug)]
pub struct PeerListener {
    listen_fd: Option<OwnedFd>,
    socket_path: PathBuf,
    socket_cpath: CString,
    dev: u64,
    ino: u64,
    gid: u32,
    mode: u32,
    closed: bool,
}

impl PeerListener {
    /// Opens, binds, sets ownership/mode, verifies metadata, and listens on an `AF_UNIX` socket.
    pub fn open(config: &ListenerConfig) -> Result<Self> {
        Self::open_native(config).map_err(XpanelError::from)
    }

    pub(crate) fn open_native(
        config: &ListenerConfig,
    ) -> std::result::Result<Self, PeerKernelError> {
        let path_bytes = config.socket_path.as_os_str().as_bytes();
        if path_bytes.is_empty()
            || path_bytes.len() >= SUN_PATH_MAX
            || path_bytes[0] != b'/'
            || path_bytes.contains(&0)
        {
            return Err(PeerKernelError::new(
                "PRECONDITION_FAILED",
                "agent socket path must be a valid absolute UNIX socket path",
            ));
        }

        if config.gid == 0 {
            return Err(PeerKernelError::new(
                "PRECONDITION_FAILED",
                "invalid agent socket listener parameters",
            ));
        }

        let cpath = CString::new(path_bytes).map_err(|_| {
            PeerKernelError::new(
                "PRECONDITION_FAILED",
                "agent socket path must be a valid absolute UNIX socket path",
            )
        })?;

        match lstat_cpath(&cpath) {
            Ok(_) => {
                return Err(PeerKernelError::new(
                    "EEXIST",
                    "refusing to overwrite an existing agent socket path",
                ));
            }
            Err(errno) if errno != libc::ENOENT => {
                return Err(PeerKernelError::new(
                    "EEXIST",
                    "refusing to overwrite an existing agent socket path",
                ));
            }
            Err(_) => {}
        }

        let raw_fd = unsafe {
            libc::socket(
                libc::AF_UNIX,
                libc::SOCK_STREAM | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC,
                0,
            )
        };
        if raw_fd < 0 {
            return Err(PeerKernelError::new(
                "PRECONDITION_FAILED",
                "unable to create AF_UNIX stream socket",
            ));
        }
        let fd = unsafe { OwnedFd::from_raw_fd(raw_fd) };

        let mut addr: libc::sockaddr_un = unsafe { zeroed() };
        addr.sun_family = libc::AF_UNIX as libc::sa_family_t;
        for (idx, byte) in path_bytes.iter().enumerate() {
            addr.sun_path[idx] = *byte as libc::c_char;
        }

        let bind_rc = {
            let _guard = UMASK_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let previous_umask = unsafe { libc::umask(0o077) };
            let rc = unsafe {
                libc::bind(
                    fd.as_raw_fd(),
                    (&raw const addr).cast::<libc::sockaddr>(),
                    size_of::<libc::sockaddr_un>() as libc::socklen_t,
                )
            };
            unsafe {
                libc::umask(previous_umask);
            }
            rc
        };
        if bind_rc != 0 {
            return Err(PeerKernelError::new(
                "PRECONDITION_FAILED",
                "unable to bind AF_UNIX agent socket",
            ));
        }

        let expected_mode = config.mode & 0o777;
        let chown_rc = unsafe { libc::chown(cpath.as_ptr(), 0, config.gid as libc::gid_t) };
        let chmod_rc = unsafe { libc::chmod(cpath.as_ptr(), expected_mode as libc::mode_t) };
        if chown_rc != 0 || chmod_rc != 0 {
            unsafe {
                libc::unlink(cpath.as_ptr());
            }
            return Err(PeerKernelError::new(
                "PRECONDITION_FAILED",
                "unable to apply ownership and mode to agent socket",
            ));
        }

        let bound_stat = match lstat_cpath(&cpath) {
            Ok(st)
                if is_socket_mode(st.st_mode)
                    && st.st_uid == 0
                    && st.st_gid == config.gid
                    && ((st.st_mode & 0o7777) as u32) == expected_mode =>
            {
                st
            }
            _ => {
                unsafe {
                    libc::unlink(cpath.as_ptr());
                }
                return Err(PeerKernelError::new(
                    "PRECONDITION_FAILED",
                    "verified agent socket metadata did not match contract",
                ));
            }
        };

        let backlog = if config.backlog > 0 {
            config.backlog
        } else {
            DEFAULT_BACKLOG
        };
        if unsafe { libc::listen(fd.as_raw_fd(), backlog) } != 0 {
            unsafe {
                libc::unlink(cpath.as_ptr());
            }
            return Err(PeerKernelError::new(
                "PRECONDITION_FAILED",
                "unable to listen on AF_UNIX agent socket",
            ));
        }

        Ok(Self {
            listen_fd: Some(fd),
            socket_path: config.socket_path.clone(),
            socket_cpath: cpath,
            dev: bound_stat.st_dev as u64,
            ino: bound_stat.st_ino as u64,
            gid: config.gid,
            mode: expected_mode,
            closed: false,
        })
    }

    /// Verifies that the socket path on disk still refers to the pinned socket inode and metadata.
    pub fn verify_socket(&self) -> bool {
        if self.closed || self.listen_fd.is_none() || self.socket_cpath.as_bytes().is_empty() {
            return false;
        }
        let Ok(st) = lstat_cpath(&self.socket_cpath) else {
            return false;
        };
        is_socket_mode(st.st_mode)
            && (st.st_dev as u64) == self.dev
            && (st.st_ino as u64) == self.ino
            && st.st_uid == 0
            && st.st_gid == self.gid
            && ((st.st_mode & 0o7777) as u32) == self.mode
    }

    /// Accepts one pending peer connection, verifying listener integrity and `SO_PEERCRED`.
    ///
    /// Returns `Ok(None)` when the non-blocking listener returns `EAGAIN`, `EWOULDBLOCK`, or `EINTR`.
    pub fn accept(&self) -> Result<Option<AcceptedPeer>> {
        self.accept_native().map_err(XpanelError::from)
    }

    pub(crate) fn accept_native(&self) -> std::result::Result<Option<AcceptedPeer>, PeerKernelError> {
        let listen_fd = match (&self.listen_fd, self.closed) {
            (Some(fd), false) => fd.as_raw_fd(),
            _ => {
                return Err(PeerKernelError::new(
                    "PRECONDITION_FAILED",
                    "agent socket listener is not active",
                ));
            }
        };

        let client_raw = unsafe {
            libc::accept4(
                listen_fd,
                ptr::null_mut(),
                ptr::null_mut(),
                libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC,
            )
        };
        if client_raw < 0 {
            let errno = last_errno();
            if errno == libc::EAGAIN || errno == libc::EWOULDBLOCK || errno == libc::EINTR {
                return Ok(None);
            }
            return Err(PeerKernelError::new(
                "ACCEPT_FAILED",
                "failed to accept connection on agent socket",
            ));
        }

        let client_fd = unsafe { OwnedFd::from_raw_fd(client_raw) };
        if !self.verify_socket() {
            return Err(PeerKernelError::new(
                "SOCKET_REPLACED",
                "agent socket path was replaced or modified on disk",
            ));
        }

        let cred = get_socket_peer_cred_native(client_fd.as_raw_fd()).map_err(|_| {
            PeerKernelError::new(
                "PEERCRED_FAILED",
                "kernel SO_PEERCRED lookup failed on accepted socket",
            )
        })?;

        Ok(Some(AcceptedPeer {
            fd: client_fd,
            cred,
        }))
    }

    /// Closes the listener FD and unlinks the socket path only if its inode/dev still match.
    pub fn close(&mut self) {
        if self.closed {
            return;
        }
        self.closed = true;
        drop(self.listen_fd.take());
        unlink_if_matching(&self.socket_cpath, self.dev, self.ino);
        self.socket_cpath = CString::default();
        self.socket_path.clear();
    }

    pub fn as_raw_fd(&self) -> Option<RawFd> {
        if self.closed {
            None
        } else {
            self.listen_fd.as_ref().map(AsRawFd::as_raw_fd)
        }
    }

    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    pub fn dev(&self) -> u64 {
        self.dev
    }

    pub fn ino(&self) -> u64 {
        self.ino
    }

    pub fn gid(&self) -> u32 {
        self.gid
    }

    pub fn mode(&self) -> u32 {
        self.mode
    }

    pub fn is_closed(&self) -> bool {
        self.closed
    }
}

impl Drop for PeerListener {
    fn drop(&mut self) {
        self.close();
    }
}

/// Closes a raw file descriptor if `fd >= 0`.
pub fn close_fd(fd: RawFd) {
    if fd >= 0 {
        unsafe {
            libc::close(fd);
        }
    }
}

/// Queries kernel `SO_PEERCRED` on an open `AF_UNIX` socket FD.
pub fn get_socket_peer_cred(fd: RawFd) -> Result<KernelPeerCredentials> {
    get_socket_peer_cred_native(fd).map_err(XpanelError::from)
}

pub(crate) fn get_socket_peer_cred_native(
    fd: RawFd,
) -> std::result::Result<KernelPeerCredentials, PeerKernelError> {
    if fd < 0 {
        return Err(PeerKernelError::new(
            "PRECONDITION_FAILED",
            "getSocketPeerCred requires a valid file descriptor",
        ));
    }

    let mut cred: libc::ucred = unsafe { zeroed() };
    let mut cred_len = size_of::<libc::ucred>() as libc::socklen_t;
    let rc = unsafe {
        libc::getsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&raw mut cred).cast::<libc::c_void>(),
            &mut cred_len,
        )
    };
    if rc != 0 || cred_len != size_of::<libc::ucred>() as libc::socklen_t || cred.pid <= 0 {
        return Err(PeerKernelError::new(
            "PEERCRED_FAILED",
            "kernel SO_PEERCRED lookup failed",
        ));
    }

    Ok(KernelPeerCredentials {
        uid: cred.uid,
        gid: cred.gid,
        pid: cred.pid,
    })
}

/// Read-only exact `AF_UNIX` diagnostic query (`NETLINK_SOCK_DIAG` + `SO_COOKIE` + `UDIAG_SHOW_PEER`)
/// for a root-owned held connected stream socket FD.
pub fn get_unix_socket_peer(fd: RawFd) -> Result<UnixSocketPeerRelation> {
    get_unix_socket_peer_native(fd).map_err(XpanelError::from)
}

pub(crate) fn get_unix_socket_peer_native(
    fd: RawFd,
) -> std::result::Result<UnixSocketPeerRelation, PeerKernelError> {
    if unsafe { libc::getuid() != 0 || libc::geteuid() != 0 } || fd < 0 {
        return Err(PeerKernelError::new(
            "PRECONDITION_FAILED",
            "a root-owned connected Unix socket FD is required",
        ));
    }

    let dup_raw = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 3) };
    if dup_raw < 0 {
        return Err(unavailable_relation_error());
    }
    let held_fd = unsafe { OwnedFd::from_raw_fd(dup_raw) };

    let initial = fstat_fd(held_fd.as_raw_fd()).map_err(|_| unavailable_relation_error())?;
    if !is_socket_mode(initial.st_mode)
        || initial.st_ino == 0
        || (initial.st_ino as u64) > (u32::MAX as u64)
    {
        return Err(unavailable_relation_error());
    }
    let local_inode = initial.st_ino as u32;

    let mut socket_type: libc::c_int = 0;
    let mut size = size_of::<libc::c_int>() as libc::socklen_t;
    if unsafe {
        libc::getsockopt(
            held_fd.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_TYPE,
            (&raw mut socket_type).cast::<libc::c_void>(),
            &mut size,
        )
    } != 0
        || size != size_of::<libc::c_int>() as libc::socklen_t
        || socket_type != libc::SOCK_STREAM
    {
        return Err(unavailable_relation_error());
    }

    let mut address: libc::sockaddr_storage = unsafe { zeroed() };
    let mut address_size = size_of::<libc::sockaddr_storage>() as libc::socklen_t;
    if unsafe {
        libc::getsockname(
            held_fd.as_raw_fd(),
            (&raw mut address).cast::<libc::sockaddr>(),
            &mut address_size,
        )
    } != 0
        || address.ss_family != libc::AF_UNIX as libc::sa_family_t
    {
        return Err(unavailable_relation_error());
    }

    address = unsafe { zeroed() };
    address_size = size_of::<libc::sockaddr_storage>() as libc::socklen_t;
    if unsafe {
        libc::getpeername(
            held_fd.as_raw_fd(),
            (&raw mut address).cast::<libc::sockaddr>(),
            &mut address_size,
        )
    } != 0
        || address.ss_family != libc::AF_UNIX as libc::sa_family_t
    {
        return Err(unavailable_relation_error());
    }

    let mut cookie: u64 = 0;
    let mut cookie_size = size_of::<u64>() as libc::socklen_t;
    if unsafe {
        libc::getsockopt(
            held_fd.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_COOKIE,
            (&raw mut cookie).cast::<libc::c_void>(),
            &mut cookie_size,
        )
    } != 0
        || cookie_size != size_of::<u64>() as libc::socklen_t
        || cookie == 0
        || cookie == u64::MAX
    {
        return Err(unavailable_relation_error());
    }

    let diag_raw = unsafe {
        libc::socket(
            libc::AF_NETLINK,
            libc::SOCK_RAW | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC,
            libc::NETLINK_SOCK_DIAG,
        )
    };
    if diag_raw < 0 {
        return Err(unavailable_relation_error());
    }
    let diagnostic_fd = unsafe { OwnedFd::from_raw_fd(diag_raw) };

    let mut local_nl: libc::sockaddr_nl = unsafe { zeroed() };
    local_nl.nl_family = libc::AF_NETLINK as libc::sa_family_t;
    if unsafe {
        libc::bind(
            diagnostic_fd.as_raw_fd(),
            (&raw const local_nl).cast::<libc::sockaddr>(),
            size_of::<libc::sockaddr_nl>() as libc::socklen_t,
        )
    } != 0
    {
        return Err(unavailable_relation_error());
    }

    let mut kernel_nl: libc::sockaddr_nl = unsafe { zeroed() };
    kernel_nl.nl_family = libc::AF_NETLINK as libc::sa_family_t;

    let cookie_lo = cookie as u32;
    let cookie_hi = (cookie >> 32) as u32;
    let query_len = libc::NLMSG_LENGTH(size_of::<UnixDiagReq>()) as u32;
    let query = UnixDiagQuery {
        header: libc::nlmsghdr {
            nlmsg_len: query_len,
            nlmsg_type: SOCK_DIAG_BY_FAMILY,
            nlmsg_flags: libc::NLM_F_REQUEST as u16,
            nlmsg_seq: 1,
            nlmsg_pid: 0,
        },
        request: UnixDiagReq {
            sdiag_family: libc::AF_UNIX as u8,
            sdiag_protocol: 0,
            pad: 0,
            udiag_states: u32::MAX,
            udiag_ino: local_inode,
            udiag_show: UDIAG_SHOW_PEER,
            udiag_cookie: [cookie_lo, cookie_hi],
        },
    };

    let sent = unsafe {
        libc::sendto(
            diagnostic_fd.as_raw_fd(),
            (&raw const query).cast::<libc::c_void>(),
            query_len as usize,
            libc::MSG_DONTWAIT,
            (&raw const kernel_nl).cast::<libc::sockaddr>(),
            size_of::<libc::sockaddr_nl>() as libc::socklen_t,
        )
    };
    if sent != query_len as isize {
        return Err(unavailable_relation_error());
    }

    let started = peer_monotonic_ms().ok_or_else(unavailable_relation_error)?;
    let deadline = started + NETLINK_DEADLINE_MS;
    let mut found = false;
    let mut peer_inode: u32 = 0;

    for _ in 0..NETLINK_MAX_ATTEMPTS {
        if found {
            break;
        }
        let now = peer_monotonic_ms().ok_or_else(unavailable_relation_error)?;
        if now >= deadline {
            return Err(unavailable_relation_error());
        }

        let mut ready = libc::pollfd {
            fd: diagnostic_fd.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let timeout_ms = (deadline - now).min(i32::MAX as i64) as libc::c_int;
        let polled = unsafe { libc::poll(&mut ready, 1, timeout_ms) };
        if polled < 0 && last_errno() == libc::EINTR {
            continue;
        }
        if polled != 1
            || (ready.revents & libc::POLLIN) == 0
            || (ready.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL)) != 0
        {
            return Err(unavailable_relation_error());
        }

        let mut response = AlignedNetlinkResponse([0u8; 8192]);
        let mut sender: libc::sockaddr_nl = unsafe { zeroed() };
        let mut vector = libc::iovec {
            iov_base: response.0.as_mut_ptr().cast::<libc::c_void>(),
            iov_len: response.0.len(),
        };
        let mut message: libc::msghdr = unsafe { zeroed() };
        message.msg_name = (&raw mut sender).cast::<libc::c_void>();
        message.msg_namelen = size_of::<libc::sockaddr_nl>() as libc::socklen_t;
        message.msg_iov = &mut vector;
        message.msg_iovlen = 1 as _;

        let received =
            unsafe { libc::recvmsg(diagnostic_fd.as_raw_fd(), &mut message, libc::MSG_DONTWAIT) };
        if received < 0 {
            let errno = last_errno();
            if errno == libc::EAGAIN || errno == libc::EWOULDBLOCK || errno == libc::EINTR {
                continue;
            }
            return Err(unavailable_relation_error());
        }
        if received == 0
            || (received as usize) > response.0.len()
            || (message.msg_flags & (libc::MSG_TRUNC | libc::MSG_CTRUNC)) != 0
            || message.msg_namelen != size_of::<libc::sockaddr_nl>() as libc::socklen_t
            || sender.nl_family != libc::AF_NETLINK as libc::sa_family_t
            || sender.nl_pid != 0
        {
            return Err(unavailable_relation_error());
        }

        let parsed = parse_unix_diag_response(
            &response.0[..(received as usize)],
            local_inode,
            cookie_lo,
            cookie_hi,
            found,
        )
        .ok_or_else(unavailable_relation_error)?;
        if let Some(inode) = parsed {
            peer_inode = inode;
            found = true;
        }
    }

    if !found {
        return Err(unavailable_relation_error());
    }

    let final_stat = fstat_fd(held_fd.as_raw_fd()).map_err(|_| unavailable_relation_error())?;
    if final_stat.st_dev != initial.st_dev || final_stat.st_ino != initial.st_ino {
        return Err(unavailable_relation_error());
    }

    let mut final_cookie: u64 = 0;
    let mut final_cookie_size = size_of::<u64>() as libc::socklen_t;
    if unsafe {
        libc::getsockopt(
            held_fd.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_COOKIE,
            (&raw mut final_cookie).cast::<libc::c_void>(),
            &mut final_cookie_size,
        )
    } != 0
        || final_cookie_size != size_of::<u64>() as libc::socklen_t
        || final_cookie != cookie
    {
        return Err(unavailable_relation_error());
    }

    let finished = peer_monotonic_ms().ok_or_else(unavailable_relation_error)?;
    if finished >= deadline {
        return Err(unavailable_relation_error());
    }

    let mut peek: u8 = 0;
    let available = unsafe {
        libc::recv(
            held_fd.as_raw_fd(),
            (&raw mut peek).cast::<libc::c_void>(),
            1,
            libc::MSG_PEEK | libc::MSG_DONTWAIT,
        )
    };
    if available == 0 {
        return Err(unavailable_relation_error());
    }
    if available < 0 {
        let errno = last_errno();
        if errno != libc::EAGAIN && errno != libc::EWOULDBLOCK {
            return Err(unavailable_relation_error());
        }
    }

    Ok(UnixSocketPeerRelation {
        socket_inode: local_inode,
        peer_inode,
        cookie_lo,
        cookie_hi,
    })
}

fn parse_unix_diag_response(
    bytes: &[u8],
    local_inode: u32,
    cookie_lo: u32,
    cookie_hi: u32,
    already_found: bool,
) -> Option<Option<u32>> {
    const NLMSG_HDRLEN: usize = align4(size_of::<libc::nlmsghdr>());
    const UNIX_DIAG_MSG_ALIGNED: usize = align4(size_of::<UnixDiagMsg>());
    const RTA_HDRLEN: usize = size_of::<libc::rtattr>();

    let mut offset = 0usize;
    let mut remaining = bytes.len() as isize;
    let mut found = already_found;
    let mut observed_peer_inode: Option<u32> = None;

    while remaining >= size_of::<libc::nlmsghdr>() as isize {
        let hdr_slice = bytes.get(offset..offset + size_of::<libc::nlmsghdr>())?;
        let header = unsafe { ptr::read_unaligned(hdr_slice.as_ptr().cast::<libc::nlmsghdr>()) };
        if (header.nlmsg_len as usize) < size_of::<libc::nlmsghdr>()
            || (header.nlmsg_len as isize) > remaining
        {
            return None;
        }

        if found
            || header.nlmsg_seq != 1
            || header.nlmsg_type != SOCK_DIAG_BY_FAMILY
            || (header.nlmsg_len as usize) < NLMSG_HDRLEN + size_of::<UnixDiagMsg>()
        {
            return None;
        }

        let record_offset = offset + NLMSG_HDRLEN;
        let record_slice = bytes.get(record_offset..record_offset + size_of::<UnixDiagMsg>())?;
        let record = unsafe { ptr::read_unaligned(record_slice.as_ptr().cast::<UnixDiagMsg>()) };

        if record.udiag_family != libc::AF_UNIX as u8
            || record.udiag_type != libc::SOCK_STREAM as u8
            || record.udiag_state != TCP_ESTABLISHED
            || record.udiag_ino != local_inode
            || record.udiag_cookie[0] != cookie_lo
            || record.udiag_cookie[1] != cookie_hi
        {
            return None;
        }

        let msg_len = header.nlmsg_len as usize;
        let attrs_start = offset + NLMSG_HDRLEN + UNIX_DIAG_MSG_ALIGNED;
        if attrs_start > offset + msg_len {
            return None;
        }

        let mut attr_offset = attrs_start;
        let mut attrs_remaining = (offset + msg_len - attrs_start) as isize;
        let mut has_peer = false;
        let mut peer_inode = 0u32;

        while attrs_remaining >= RTA_HDRLEN as isize {
            let rta_slice = bytes.get(attr_offset..attr_offset + RTA_HDRLEN)?;
            let rta = unsafe { ptr::read_unaligned(rta_slice.as_ptr().cast::<libc::rtattr>()) };
            let rta_len = rta.rta_len as usize;
            if rta_len < RTA_HDRLEN || (rta_len as isize) > attrs_remaining {
                return None;
            }
            let payload_len = rta_len - RTA_HDRLEN;
            let payload = bytes.get(attr_offset + RTA_HDRLEN..attr_offset + rta_len)?;

            if rta.rta_type == UNIX_DIAG_PEER {
                if has_peer || payload_len != size_of::<u32>() {
                    return None;
                }
                peer_inode = u32::from_ne_bytes(payload.try_into().ok()?);
                has_peer = true;
            } else if rta.rta_type == UNIX_DIAG_SHUTDOWN {
                if payload_len != 1 {
                    return None;
                }
                if payload[0] != 0 {
                    return None;
                }
            }

            let step = align4(rta_len);
            attr_offset += step;
            attrs_remaining -= step as isize;
        }

        if attrs_remaining != 0 || !has_peer || peer_inode == 0 || peer_inode == local_inode {
            return None;
        }

        found = true;
        observed_peer_inode = Some(peer_inode);

        let nl_step = align4(msg_len);
        offset += nl_step;
        remaining -= nl_step as isize;
    }

    if remaining != 0 {
        return None;
    }

    Some(observed_peer_inode)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixStream;

    fn append_attr(buf: &mut Vec<u8>, rta_type: u16, payload: &[u8]) {
        let rta_len = (size_of::<libc::rtattr>() + payload.len()) as u16;
        let rta = libc::rtattr { rta_len, rta_type };
        let rta_bytes = unsafe {
            std::slice::from_raw_parts((&raw const rta).cast::<u8>(), size_of::<libc::rtattr>())
        };
        buf.extend_from_slice(rta_bytes);
        buf.extend_from_slice(payload);
        let pad = align4(rta_len as usize) - (rta_len as usize);
        buf.resize(buf.len() + pad, 0);
    }

    #[test]
    fn parses_valid_unix_diag_response() {
        let mut msg = Vec::new();
        let record = UnixDiagMsg {
            udiag_family: libc::AF_UNIX as u8,
            udiag_type: libc::SOCK_STREAM as u8,
            udiag_state: TCP_ESTABLISHED,
            pad: 0,
            udiag_ino: 42,
            udiag_cookie: [0x1122_3344, 0x5566_7788],
        };
        let mut attrs = Vec::new();
        append_attr(&mut attrs, UNIX_DIAG_PEER, &99u32.to_ne_bytes());
        append_attr(&mut attrs, UNIX_DIAG_SHUTDOWN, &[0u8]);

        let nlmsg_len =
            (align4(size_of::<libc::nlmsghdr>()) + align4(size_of::<UnixDiagMsg>()) + attrs.len())
                as u32;
        let header = libc::nlmsghdr {
            nlmsg_len,
            nlmsg_type: SOCK_DIAG_BY_FAMILY,
            nlmsg_flags: 0,
            nlmsg_seq: 1,
            nlmsg_pid: 0,
        };
        msg.extend_from_slice(unsafe {
            std::slice::from_raw_parts((&raw const header).cast::<u8>(), size_of::<libc::nlmsghdr>())
        });
        msg.extend_from_slice(unsafe {
            std::slice::from_raw_parts((&raw const record).cast::<u8>(), size_of::<UnixDiagMsg>())
        });
        msg.extend_from_slice(&attrs);

        let parsed = parse_unix_diag_response(&msg, 42, 0x1122_3344, 0x5566_7788, false);
        assert_eq!(parsed, Some(Some(99)));
    }

    #[test]
    fn rejects_shutdown_or_same_inode_in_unix_diag_response() {
        let mut msg = Vec::new();
        let record = UnixDiagMsg {
            udiag_family: libc::AF_UNIX as u8,
            udiag_type: libc::SOCK_STREAM as u8,
            udiag_state: TCP_ESTABLISHED,
            pad: 0,
            udiag_ino: 42,
            udiag_cookie: [1, 2],
        };
        let mut attrs = Vec::new();
        append_attr(&mut attrs, UNIX_DIAG_PEER, &99u32.to_ne_bytes());
        append_attr(&mut attrs, UNIX_DIAG_SHUTDOWN, &[1u8]);

        let nlmsg_len =
            (align4(size_of::<libc::nlmsghdr>()) + align4(size_of::<UnixDiagMsg>()) + attrs.len())
                as u32;
        let header = libc::nlmsghdr {
            nlmsg_len,
            nlmsg_type: SOCK_DIAG_BY_FAMILY,
            nlmsg_flags: 0,
            nlmsg_seq: 1,
            nlmsg_pid: 0,
        };
        msg.extend_from_slice(unsafe {
            std::slice::from_raw_parts((&raw const header).cast::<u8>(), size_of::<libc::nlmsghdr>())
        });
        msg.extend_from_slice(unsafe {
            std::slice::from_raw_parts((&raw const record).cast::<u8>(), size_of::<UnixDiagMsg>())
        });
        msg.extend_from_slice(&attrs);

        assert_eq!(parse_unix_diag_response(&msg, 42, 1, 2, false), None);
    }

    #[test]
    fn reads_so_peercred_on_unix_stream_pair() {
        let (a, _b) = UnixStream::pair().expect("unix stream pair");
        let cred = get_socket_peer_cred(a.as_raw_fd()).expect("SO_PEERCRED");
        assert!(cred.pid > 0);
        assert_eq!(cred.uid, unsafe { libc::getuid() });
        assert_eq!(cred.gid, unsafe { libc::getgid() });
    }

    #[test]
    fn rejects_invalid_fd_for_peer_cred() {
        assert!(get_socket_peer_cred(-1).is_err());
        let err = get_socket_peer_cred_native(-1).unwrap_err();
        assert_eq!(err.native_code, "PRECONDITION_FAILED");
    }

    #[test]
    fn preserves_native_error_codes_and_xpanel_mapping() {
        let eexist = PeerListener::open_native(&ListenerConfig {
            socket_path: PathBuf::from("/"),
            gid: 1000,
            mode: 0o660,
            backlog: 8,
        })
        .unwrap_err();
        assert_eq!(eexist.native_code, "EEXIST");
        let mapped: XpanelError = eexist.into();
        assert_eq!(mapped.code, ErrorCode::Conflict);

        let unavailable = unavailable_relation_error();
        assert_eq!(unavailable.native_code, "UNIX_SOCKET_RELATION_UNAVAILABLE");
        let mapped_unavail: XpanelError = unavailable.into();
        assert_eq!(mapped_unavail.code, ErrorCode::PreconditionFailed);
    }
}
