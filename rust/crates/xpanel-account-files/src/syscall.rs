use std::fs::File;
use std::io::Read;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::path::Path;

use nix::dir::{Dir, Entry};
use nix::errno::Errno;
use nix::fcntl::{AtFlags, OFlag, OpenHow, RenameFlags, ResolveFlag, open, openat2, renameat2};
use nix::sys::stat::{self, FileStat, Mode, fstat, lstat, umask};
use nix::sys::statfs::{CGROUP2_SUPER_MAGIC, fstatfs};
use nix::unistd::{
    self, Gid, Uid, UnlinkatFlags, fchdir, getegid, geteuid, getpid, getresgid, getresuid,
    setgroups, setresgid, setresuid,
};
use xpanel_core::ErrorCode;
use xpanel_core::file_names::{on_disk, text};
use xpanel_core::protocol::HelperWorkerTelemetry;

use crate::error::{HelperError, HelperResult};

pub fn resolve_confined_flags() -> ResolveFlag {
    ResolveFlag::RESOLVE_BENEATH
        | ResolveFlag::RESOLVE_NO_SYMLINKS
        | ResolveFlag::RESOLVE_NO_MAGICLINKS
        | ResolveFlag::RESOLVE_NO_XDEV
}

pub fn is_dir_mode(mode: libc::mode_t) -> bool {
    (mode & libc::S_IFMT) == libc::S_IFDIR
}

pub fn is_reg_mode(mode: libc::mode_t) -> bool {
    (mode & libc::S_IFMT) == libc::S_IFREG
}

pub fn is_lnk_mode(mode: libc::mode_t) -> bool {
    (mode & libc::S_IFMT) == libc::S_IFLNK
}

/// Closes any file descriptors >= 3 inherited from the parent before reading stdin.
pub fn close_extra_fds() {
    // SAFETY: `SYS_close_range` is a direct Linux syscall closing fds `[3, UINT_MAX]`
    // with flags `0`; if unavailable (`ENOSYS`), we close `3..1024` individually.
    let rc = unsafe {
        libc::syscall(
            libc::SYS_close_range,
            3 as libc::c_uint,
            libc::c_uint::MAX,
            0 as libc::c_uint,
        )
    };
    if rc == 0 {
        return;
    }
    for fd in 3..1024 {
        // SAFETY: Closing arbitrary inherited fds above stdio (`0..=2`); `EBADF` is ignored.
        unsafe {
            libc::close(fd);
        }
    }
}

// The operations work on names as text (`xpanel_core::file_names`). A name read from a folder becomes
// text in `entry_name`; a name given to the kernel becomes its bytes in the calls below, and only there.

pub fn entry_name(entry: &Entry) -> String {
    text(entry.file_name().to_bytes())
}

pub fn fstatat<Fd: AsFd>(dirfd: Fd, path: &str, flags: AtFlags) -> nix::Result<FileStat> {
    stat::fstatat(dirfd, &on_disk(path), flags)
}

pub fn unlinkat<Fd: AsFd>(dirfd: Fd, path: &str, flag: UnlinkatFlags) -> nix::Result<()> {
    unistd::unlinkat(dirfd, &on_disk(path), flag)
}

pub fn mkdirat<Fd: AsFd>(dirfd: Fd, path: &str, mode: Mode) -> nix::Result<()> {
    stat::mkdirat(dirfd, &on_disk(path), mode)
}

pub fn xp_openat2<Fd: AsFd>(
    dirfd: Fd,
    path: &str,
    flags: OFlag,
    mode: u32,
) -> std::result::Result<OwnedFd, Errno> {
    let resolved_flags = flags | OFlag::O_CLOEXEC;
    let create_mode = if resolved_flags.contains(OFlag::O_CREAT) {
        Mode::from_bits_truncate(mode as libc::mode_t)
    } else {
        Mode::empty()
    };
    let how = OpenHow::new()
        .flags(resolved_flags)
        .mode(create_mode)
        .resolve(resolve_confined_flags());
    let path = on_disk(path);

    for _ in 0..4 {
        match openat2(dirfd.as_fd(), &path, how) {
            Ok(fd) => return Ok(fd),
            Err(Errno::EAGAIN) => continue,
            Err(e) => return Err(e),
        }
    }
    Err(Errno::EAGAIN)
}

pub fn xp_renameat2<Fd1: AsFd, Fd2: AsFd>(
    old_dirfd: Fd1,
    old_path: &str,
    new_dirfd: Fd2,
    new_path: &str,
    flags: RenameFlags,
) -> std::result::Result<(), Errno> {
    renameat2(
        old_dirfd,
        &on_disk(old_path),
        new_dirfd,
        &on_disk(new_path),
        flags,
    )
}

pub fn canonical_cgroup_path(path: &str) -> bool {
    if !path.starts_with('/') {
        return false;
    }
    if path == "/" {
        return true;
    }
    for byte in path.bytes().skip(1) {
        if byte <= 0x20 || byte == 0x7f || byte == b'\\' {
            return false;
        }
    }
    path[1..]
        .split('/')
        .all(|seg| !seg.is_empty() && seg != "." && seg != "..")
}

pub fn read_self_cgroup() -> Option<String> {
    let fd = open(
        Path::new("/proc/self/cgroup"),
        OFlag::O_RDONLY | OFlag::O_CLOEXEC | OFlag::O_NOFOLLOW,
        Mode::empty(),
    )
    .ok()?;
    let mut file = File::from(fd);
    let mut buf = [0u8; 4096];
    let end = buf.len() - 1;
    let mut used = 0usize;
    while used < end {
        match file.read(&mut buf[used..end]) {
            Ok(0) => break,
            Ok(n) => used += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return None,
        }
    }
    if used == buf.len() - 1 {
        let mut extra = [0u8; 1];
        loop {
            match file.read(&mut extra) {
                Ok(0) => break,
                Ok(_) => return None,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => return None,
            }
        }
    }
    if used == 0 {
        return None;
    }
    let text = std::str::from_utf8(&buf[..used]).ok()?;
    let mut found: Option<String> = None;
    for line in text.split('\n') {
        if let Some(path) = line.strip_prefix("0::") {
            if found.is_some() || path.len() >= 512 || !canonical_cgroup_path(path) {
                return None;
            }
            found = Some(path.to_string());
        }
    }
    found
}

pub fn current_worker_telemetry(override_cgroup: Option<&str>) -> HelperWorkerTelemetry {
    let cgroup = match override_cgroup {
        Some(cg) => cg.to_string(),
        None => read_self_cgroup().unwrap_or_else(|| "unknown".to_string()),
    };
    HelperWorkerTelemetry {
        pid: getpid().as_raw() as u32,
        uid: geteuid().as_raw(),
        gid: getegid().as_raw(),
        cgroup,
    }
}

fn require_root_owned_fd(fd: BorrowedFd<'_>, directory: bool, message: &str) -> HelperResult<()> {
    let st = fstat(fd)
        .map_err(|_| HelperError::new(ErrorCode::PreconditionFailed, libc::EACCES, message))?;
    let type_ok = if directory {
        is_dir_mode(st.st_mode)
    } else {
        is_reg_mode(st.st_mode)
    };
    if !type_ok || st.st_uid != 0 || st.st_gid != 0 || (st.st_mode & 0o022) != 0 {
        return Err(HelperError::new(
            ErrorCode::PreconditionFailed,
            libc::EACCES,
            message,
        ));
    }
    Ok(())
}

fn open_confined_cgroup_dir(parent_fd: BorrowedFd<'_>, name: &str) -> HelperResult<OwnedFd> {
    let fd = xp_openat2(
        parent_fd,
        name,
        OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_NOFOLLOW,
        0,
    )
    .map_err(|e| {
        HelperError::new(
            ErrorCode::PreconditionFailed,
            e as i32,
            "required account cgroup directory is unavailable",
        )
    })?;
    require_root_owned_fd(
        fd.as_fd(),
        true,
        "account cgroup directories must be root-owned and nondelegated",
    )?;
    Ok(fd)
}

fn read_cgroup_text_at(parent_fd: BorrowedFd<'_>, name: &str) -> HelperResult<String> {
    let fd = xp_openat2(parent_fd, name, OFlag::O_RDONLY | OFlag::O_NOFOLLOW, 0).map_err(|e| {
        HelperError::new(
            ErrorCode::PreconditionFailed,
            e as i32,
            "required cgroup controller interface is unavailable",
        )
    })?;
    require_root_owned_fd(
        fd.as_fd(),
        false,
        "cgroup controller interfaces must be root-owned and nondelegated",
    )?;
    let mut file = File::from(fd);
    let mut buf = [0u8; 4096];
    let end = buf.len() - 1;
    let mut used = 0usize;
    while used < end {
        match file.read(&mut buf[used..end]) {
            Ok(0) => break,
            Ok(n) => used += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => {
                return Err(HelperError::new(
                    ErrorCode::PreconditionFailed,
                    e.raw_os_error().unwrap_or(libc::EIO),
                    "cgroup controller interface read failed",
                ));
            }
        }
    }
    if used == buf.len() - 1 {
        let mut extra = [0u8; 1];
        loop {
            match file.read(&mut extra) {
                Ok(0) => break,
                Ok(_) => {
                    return Err(HelperError::new(
                        ErrorCode::PreconditionFailed,
                        libc::EOVERFLOW,
                        "cgroup controller interface exceeded the bounded read",
                    ));
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => {
                    return Err(HelperError::new(
                        ErrorCode::PreconditionFailed,
                        e.raw_os_error().unwrap_or(libc::EIO),
                        "cgroup controller interface read failed",
                    ));
                }
            }
        }
    }
    let text = std::str::from_utf8(&buf[..used]).map_err(|_| {
        HelperError::new(
            ErrorCode::PreconditionFailed,
            libc::EINVAL,
            "cgroup controller interface contained invalid UTF-8",
        )
    })?;
    Ok(text.trim_end_matches(['\n', '\r']).to_string())
}

fn positive_decimal(value: &str) -> Option<u64> {
    if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let parsed: u64 = value.parse().ok()?;
    if parsed > 0 { Some(parsed) } else { None }
}

fn valid_cpu_max(value: &str, worker_budget: bool) -> bool {
    let mut parts = value.split_whitespace();
    let Some(quota) = parts.next() else {
        return false;
    };
    let Some(period) = parts.next() else {
        return false;
    };
    if parts.next().is_some() {
        return false;
    }
    let Some(period_val) = positive_decimal(period) else {
        return false;
    };
    if quota == "max" {
        return !worker_budget;
    }
    let Some(quota_val) = positive_decimal(quota) else {
        return false;
    };
    if !worker_budget {
        return true;
    }
    quota_val <= period_val
}

fn verify_controller_contract(
    parent_fd: BorrowedFd<'_>,
    leaf_fd: BorrowedFd<'_>,
    memory: u64,
) -> HelperResult<()> {
    let val = read_cgroup_text_at(parent_fd, "cgroup.type")?;
    if val != "domain" {
        return Err(HelperError::new(
            ErrorCode::PreconditionFailed,
            libc::EINVAL,
            "account cgroup must be a valid domain",
        ));
    }
    let val = read_cgroup_text_at(parent_fd, "memory.max")?;
    if val != "max" && positive_decimal(&val).is_none() {
        return Err(HelperError::new(
            ErrorCode::PreconditionFailed,
            libc::EINVAL,
            "invalid account memory controller contract",
        ));
    }
    let val = read_cgroup_text_at(parent_fd, "pids.max")?;
    if val != "max" && positive_decimal(&val).is_none() {
        return Err(HelperError::new(
            ErrorCode::PreconditionFailed,
            libc::EINVAL,
            "invalid account pids controller contract",
        ));
    }
    let val = read_cgroup_text_at(parent_fd, "cpu.max")?;
    if !valid_cpu_max(&val, false) {
        return Err(HelperError::new(
            ErrorCode::PreconditionFailed,
            libc::EINVAL,
            "invalid account CPU controller contract",
        ));
    }
    let _ = read_cgroup_text_at(parent_fd, "io.max")?;

    let val = read_cgroup_text_at(leaf_fd, "cgroup.type")?;
    if val != "domain" {
        return Err(HelperError::new(
            ErrorCode::PreconditionFailed,
            libc::EINVAL,
            "file worker cgroup must be a valid domain leaf",
        ));
    }
    let val = read_cgroup_text_at(leaf_fd, "cgroup.subtree_control")?;
    if !val.is_empty() {
        return Err(HelperError::new(
            ErrorCode::PreconditionFailed,
            libc::EINVAL,
            "file worker cgroup cannot distribute controllers to children",
        ));
    }
    let val = read_cgroup_text_at(leaf_fd, "memory.max")?;
    if val != memory.to_string() {
        return Err(HelperError::new(
            ErrorCode::PreconditionFailed,
            libc::EINVAL,
            "file worker memory safety budget is not applied",
        ));
    }
    let val = read_cgroup_text_at(leaf_fd, "memory.swap.max")?;
    if val != "0" {
        return Err(HelperError::new(
            ErrorCode::PreconditionFailed,
            libc::EINVAL,
            "file worker swap safety budget is not applied",
        ));
    }
    let val = read_cgroup_text_at(leaf_fd, "pids.max")?;
    if val != "1" {
        return Err(HelperError::new(
            ErrorCode::PreconditionFailed,
            libc::EINVAL,
            "file worker process safety budget is not applied",
        ));
    }
    let val = read_cgroup_text_at(leaf_fd, "cpu.max")?;
    if !valid_cpu_max(&val, true) {
        return Err(HelperError::new(
            ErrorCode::PreconditionFailed,
            libc::EINVAL,
            "file worker CPU safety budget is not applied",
        ));
    }

    let scan_fd = leaf_fd.try_clone_to_owned().map_err(|e| {
        HelperError::new(
            ErrorCode::PreconditionFailed,
            e.raw_os_error().unwrap_or(libc::EIO),
            "file worker leaf inspection failed",
        )
    })?;
    let mut dir = Dir::from_fd(scan_fd).map_err(|e| {
        HelperError::new(
            ErrorCode::PreconditionFailed,
            e as i32,
            "file worker leaf inspection failed",
        )
    })?;
    for entry_res in dir.iter() {
        let entry = entry_res.map_err(|e| {
            HelperError::new(
                ErrorCode::PreconditionFailed,
                e as i32,
                "file worker leaf inspection failed",
            )
        })?;
        let name = entry.file_name().to_bytes();
        if name == b"." || name == b".." {
            continue;
        }
        let st = stat::fstatat(leaf_fd, entry.file_name(), AtFlags::AT_SYMLINK_NOFOLLOW).map_err(
            |_| {
                HelperError::new(
                    ErrorCode::PreconditionFailed,
                    libc::EINVAL,
                    "file worker must occupy a nondelegated leaf without child cgroups",
                )
            },
        )?;
        if is_dir_mode(st.st_mode) || is_lnk_mode(st.st_mode) {
            return Err(HelperError::new(
                ErrorCode::PreconditionFailed,
                libc::EINVAL,
                "file worker must occupy a nondelegated leaf without child cgroups",
            ));
        }
    }
    Ok(())
}

pub fn verify_account_cgroup(
    cgroup_path: &str,
    worker_unit: &str,
    account_uid: u32,
    memory: u64,
) -> HelperResult<String> {
    let account_name = format!("xpanel-{account_uid}.slice");
    let expected_parent = format!("/sys/fs/cgroup/xpanel.slice/{account_name}");
    let unit_prefix = format!("xpanel-files-{account_uid}-");
    let valid_unit = worker_unit
        .strip_prefix(&unit_prefix)
        .and_then(|rest| rest.strip_suffix(".service"))
        .is_some_and(|hex| {
            hex.len() == 32
                && hex
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        });
    if cgroup_path != expected_parent || !valid_unit {
        return Err(HelperError::new(
            ErrorCode::Validation,
            libc::EINVAL,
            "file worker identity must match the canonical account UID slice and generated service",
        ));
    }

    let etc_fd = open(
        Path::new("/etc"),
        OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC,
        Mode::empty(),
    )
    .map_err(|e| {
        HelperError::new(
            ErrorCode::PreconditionFailed,
            e as i32,
            "account unit policy directory is unavailable",
        )
    })?;
    require_root_owned_fd(
        etc_fd.as_fd(),
        true,
        "account unit policy directory must be root-owned and nondelegated",
    )?;
    let systemd_fd = xp_openat2(
        etc_fd.as_fd(),
        "systemd",
        OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_NOFOLLOW,
        0,
    )
    .map_err(|e| {
        HelperError::new(
            ErrorCode::PreconditionFailed,
            e as i32,
            "account unit policy directory is unavailable",
        )
    })?;
    drop(etc_fd);
    require_root_owned_fd(
        systemd_fd.as_fd(),
        true,
        "account unit policy ancestors must be root-owned and nondelegated",
    )?;
    let policy_dir_fd = xp_openat2(
        systemd_fd.as_fd(),
        "system",
        OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_NOFOLLOW,
        0,
    )
    .map_err(|e| {
        HelperError::new(
            ErrorCode::PreconditionFailed,
            e as i32,
            "account unit policy directory is unavailable",
        )
    })?;
    drop(systemd_fd);
    require_root_owned_fd(
        policy_dir_fd.as_fd(),
        true,
        "account unit policy directory must be root-owned and nondelegated",
    )?;
    let policy_fd = xp_openat2(
        policy_dir_fd.as_fd(),
        &account_name,
        OFlag::O_RDONLY | OFlag::O_NONBLOCK | OFlag::O_NOFOLLOW,
        0,
    )
    .map_err(|e| {
        HelperError::new(
            ErrorCode::PreconditionFailed,
            e as i32,
            "provisioned account slice policy is required",
        )
    })?;
    drop(policy_dir_fd);
    require_root_owned_fd(
        policy_fd.as_fd(),
        false,
        "account slice policy must be root-owned and nondelegated",
    )?;

    let mount_fd = open(
        Path::new("/sys/fs/cgroup"),
        OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC,
        Mode::empty(),
    )
    .map_err(|e| {
        HelperError::new(
            ErrorCode::PreconditionFailed,
            e as i32,
            "cgroup v2 mount is unavailable",
        )
    })?;
    let mount_info = fstatfs(mount_fd.as_fd()).map_err(|_| {
        HelperError::new(
            ErrorCode::PreconditionFailed,
            libc::EINVAL,
            "native file workers require the unified cgroup v2 mount",
        )
    })?;
    if mount_info.filesystem_type() != CGROUP2_SUPER_MAGIC {
        return Err(HelperError::new(
            ErrorCode::PreconditionFailed,
            libc::EINVAL,
            "native file workers require the unified cgroup v2 mount",
        ));
    }
    require_root_owned_fd(
        mount_fd.as_fd(),
        true,
        "cgroup mount must be root-owned and nondelegated",
    )?;

    let xpanel_fd = open_confined_cgroup_dir(mount_fd.as_fd(), "xpanel.slice")?;
    let parent_fd = open_confined_cgroup_dir(xpanel_fd.as_fd(), &account_name)?;
    let leaf_fd = open_confined_cgroup_dir(parent_fd.as_fd(), worker_unit)?;
    verify_controller_contract(parent_fd.as_fd(), leaf_fd.as_fd(), memory)?;

    let expected_membership = format!("/xpanel.slice/{account_name}/{worker_unit}");
    let actual_membership = read_self_cgroup().ok_or_else(|| {
        HelperError::new(
            ErrorCode::PreconditionFailed,
            libc::EPERM,
            "file worker is not in its exact systemd account service cgroup",
        )
    })?;
    if actual_membership != expected_membership {
        return Err(HelperError::new(
            ErrorCode::PreconditionFailed,
            libc::EPERM,
            "file worker is not in its exact systemd account service cgroup",
        ));
    }
    Ok(actual_membership)
}

pub fn open_and_verify_home_root(
    home_root: &str,
    account_uid: u32,
    account_gid: u32,
) -> HelperResult<OwnedFd> {
    if home_root.len() < 2
        || !home_root.starts_with('/')
        || home_root.ends_with('/')
        || home_root.bytes().any(|b| b == 0)
    {
        return Err(HelperError::new(
            ErrorCode::Validation,
            libc::EINVAL,
            "homeRoot must be a canonical absolute path",
        ));
    }
    let Some(slash) = home_root.rfind('/') else {
        return Err(HelperError::new(
            ErrorCode::Forbidden,
            libc::EACCES,
            "homeRoot must reside under a root-owned parent directory",
        ));
    };
    if slash == 0 {
        return Err(HelperError::new(
            ErrorCode::Forbidden,
            libc::EACCES,
            "homeRoot must reside under a root-owned parent directory",
        ));
    }
    let parent_path = &home_root[..slash];
    let home_leaf = &home_root[slash + 1..];
    if parent_path.len() >= 4097 {
        return Err(HelperError::new(
            ErrorCode::Validation,
            libc::ENAMETOOLONG,
            "homeRoot parent too long",
        ));
    }

    let parent_lst = lstat(Path::new(parent_path))
        .map_err(|e| HelperError::from_nix(e, "lstat homeRoot parent failed"))?;
    if is_lnk_mode(parent_lst.st_mode) || !is_dir_mode(parent_lst.st_mode) {
        return Err(HelperError::new(
            ErrorCode::Forbidden,
            libc::EACCES,
            "homeRoot parent must be a real directory, not a symlink",
        ));
    }
    let parent_fd = open(
        Path::new(parent_path),
        OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC,
        Mode::empty(),
    )
    .map_err(|e| HelperError::from_nix(e, "open homeRoot parent failed"))?;
    let parent_st = fstat(parent_fd.as_fd())
        .map_err(|e| HelperError::from_nix(e, "fstat homeRoot parent failed"))?;
    if !is_dir_mode(parent_st.st_mode)
        || parent_st.st_uid != 0
        || parent_st.st_gid != 0
        || (parent_st.st_mode & 0o022) != 0
    {
        return Err(HelperError::new(
            ErrorCode::Forbidden,
            libc::EACCES,
            "homeRoot parent must be owned by root:root without group or world write access",
        ));
    }

    let home_fd = match xp_openat2(
        parent_fd.as_fd(),
        home_leaf,
        OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_NOFOLLOW,
        0,
    ) {
        Ok(fd) => fd,
        Err(Errno::ENOSYS) => {
            return Err(HelperError::new(
                ErrorCode::PreconditionFailed,
                libc::ENOSYS,
                "kernel openat2 support is required for confined file operations",
            ));
        }
        Err(e) => return Err(HelperError::from_nix(e, "openat2 account homeRoot failed")),
    };
    drop(parent_fd);

    let home_st: FileStat = fstat(home_fd.as_fd())
        .map_err(|e| HelperError::from_nix(e, "fstat account homeRoot failed"))?;
    if !is_dir_mode(home_st.st_mode) {
        return Err(HelperError::new(
            ErrorCode::Forbidden,
            libc::ENOTDIR,
            "account homeRoot is not a directory",
        ));
    }
    if home_st.st_uid != account_uid || home_st.st_gid != account_gid {
        return Err(HelperError::new(
            ErrorCode::Forbidden,
            libc::EACCES,
            "account homeRoot ownership does not match account UID/GID",
        ));
    }
    if (home_st.st_mode & 0o027) != 0 {
        return Err(HelperError::new(
            ErrorCode::Forbidden,
            libc::EACCES,
            "account homeRoot permissions must be 0750 or stricter",
        ));
    }
    Ok(home_fd)
}

pub fn drop_privileges_irreversibly(
    home_dirfd: BorrowedFd<'_>,
    uid: u32,
    gid: u32,
) -> HelperResult<()> {
    umask(Mode::from_bits_truncate(0o027));
    fchdir(home_dirfd).map_err(|e| HelperError::from_nix(e, "fchdir to home_dirfd failed"))?;
    setgroups(&[]).map_err(|e| HelperError::from_nix(e, "setgroups(0, NULL) failed"))?;
    let gid_t = Gid::from_raw(gid);
    let uid_t = Uid::from_raw(uid);
    setresgid(gid_t, gid_t, gid_t).map_err(|e| HelperError::from_nix(e, "setresgid failed"))?;
    setresuid(uid_t, uid_t, uid_t).map_err(|e| HelperError::from_nix(e, "setresuid failed"))?;

    let res_uid = getresuid()
        .map_err(|e| HelperError::from_nix(e, "getresuid/getresgid verification failed"))?;
    let res_gid = getresgid()
        .map_err(|e| HelperError::from_nix(e, "getresuid/getresgid verification failed"))?;
    if res_uid.real != uid_t
        || res_uid.effective != uid_t
        || res_uid.saved != uid_t
        || res_gid.real != gid_t
        || res_gid.effective != gid_t
        || res_gid.saved != gid_t
    {
        return Err(HelperError::new(
            ErrorCode::PreconditionFailed,
            libc::EPERM,
            "privilege drop verification failed: UID/GID mismatch",
        ));
    }

    // SAFETY: Probe that privilege drop is irreversible; `setuid(0)` / `seteuid(0)`
    // must fail when running as an unprivileged UID with cleared saved UID.
    unsafe {
        if libc::setuid(0) == 0 || libc::seteuid(0) == 0 {
            std::process::exit(1);
        }
    }

    // SAFETY: Direct `prctl(PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0)` on the current thread/process.
    let nnp = unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) };
    if nnp != 0 {
        return Err(HelperError::from_errno(
            Errno::last_raw(),
            "prctl(PR_SET_NO_NEW_PRIVS) failed",
        ));
    }

    // SAFETY: Best-effort `prctl(PR_SET_DUMPABLE, 0, 0, 0, 0)` to disable core dumps and ptrace attach.
    unsafe {
        let _ = libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0);
    }

    Ok(())
}
