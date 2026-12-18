use std::collections::BTreeSet;
use std::convert::Infallible;
use std::fs;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use hyper::Request;
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use tokio::net::UnixListener;
use tokio::sync::{Semaphore, watch};
use tower::ServiceExt;
use xpanel_core::{ErrorCode, Result};

use crate::error::xpanel_err;
use crate::peer_auth::{
    VerifiedRequestPeer, assert_root_owned_agent_path, chmod_path, chown_root_group,
    resolve_group_gid_by_name, strip_forged_peer_headers, verify_socket_metadata,
};

pub const MAX_AGENT_SOCKET_CONNECTIONS: usize = 64;
pub const DEFAULT_SOCKET_MODE: u32 = 0o660;

pub async fn serve_unix_listener(
    socket_path: &Path,
    socket_gid: u32,
    allowed_peer_uids: BTreeSet<u32>,
    router: Router,
    mut shutdown_rx: watch::Receiver<bool>,
) -> Result<()> {
    prepare_socket_parent(socket_path, socket_gid)?;
    remove_existing_socket(socket_path)?;

    let listener = UnixListener::bind(socket_path).map_err(|e| {
        xpanel_err(
            ErrorCode::PreconditionFailed,
            format!("Failed binding agent socket {}: {e}", socket_path.display()),
        )
    })?;

    let euid = unsafe { libc::geteuid() };
    let allow_dev_os = std::env::var("XPANEL_ALLOW_DEV_OS").as_deref() == Ok("1");
    apply_and_verify_socket_security(socket_path, socket_gid, euid, allow_dev_os)?;

    let conn_semaphore = Arc::new(Semaphore::new(MAX_AGENT_SOCKET_CONNECTIONS));
    tracing::info!(
        socket = %socket_path.display(),
        gid = socket_gid,
        mode = format_args!("{DEFAULT_SOCKET_MODE:o}"),
        "xpanel-agent listening on AF_UNIX socket"
    );

    loop {
        tokio::select! {
            biased;
            changed = shutdown_rx.changed() => {
                if changed.is_err() || *shutdown_rx.borrow() {
                    break;
                }
            }
            accept_res = listener.accept() => {
                match accept_res {
                    Ok((stream, _addr)) => {
                        let Ok(permit) = conn_semaphore.clone().try_acquire_owned() else {
                            tracing::warn!("agent unix socket connection limit reached ({MAX_AGENT_SOCKET_CONNECTIONS}); dropping connection");
                            drop(stream);
                            continue;
                        };
                        let peer_cred = match xpanel_peer_identity::get_socket_peer_cred(stream.as_raw_fd()) {
                            Ok(cred) => cred,
                            Err(err) => {
                                tracing::warn!(error = %err, "failed reading SO_PEERCRED from accepted socket");
                                drop(permit);
                                continue;
                            }
                        };
                        let verified_peer = VerifiedRequestPeer {
                            peer: peer_cred,
                            allowed_uids: allowed_peer_uids.clone(),
                        };
                        let app = router.clone();
                        let mut conn_shutdown = shutdown_rx.clone();
                        tokio::spawn(async move {
                            let _permit = permit;
                            let io = TokioIo::new(stream);
                            let svc = service_fn(move |req: Request<Incoming>| {
                                let app = app.clone();
                                let peer = verified_peer.clone();
                                async move {
                                    let (mut parts, body) = req.into_parts();
                                    strip_forged_peer_headers(&mut parts.headers);
                                    parts.extensions.insert(peer);
                                    let axum_req = Request::from_parts(parts, Body::new(body));
                                    // A caller that gives up closes the connection, which drops this
                                    // future; the handler runs in its own task so a host change it
                                    // started (a reconcile mid-activate) always runs to its end.
                                    let resp = match tokio::spawn(app.oneshot(axum_req)).await {
                                        Ok(resp) => resp?,
                                        Err(err) => {
                                            tracing::error!(error = %err, "agent request task failed");
                                            StatusCode::INTERNAL_SERVER_ERROR.into_response()
                                        }
                                    };
                                    Ok::<_, Infallible>(resp)
                                }
                            });
                            let conn = http1::Builder::new()
                                .keep_alive(true)
                                .serve_connection(io, svc);
                            tokio::pin!(conn);
                            tokio::select! {
                                res = &mut conn => {
                                    if let Err(err) = res {
                                        tracing::debug!(error = %err, "http1 unix connection closed");
                                    }
                                }
                                _ = conn_shutdown.changed() => {
                                    conn.as_mut().graceful_shutdown();
                                }
                            }
                        });
                    }
                    Err(err) => {
                        tracing::error!(error = %err, "failed accepting connection on agent socket");
                    }
                }
            }
        }
    }

    let _ = fs::remove_file(socket_path);
    Ok(())
}

fn prepare_socket_parent(socket_path: &Path, socket_gid: u32) -> Result<()> {
    let parent = socket_path.parent().ok_or_else(|| {
        xpanel_err(
            ErrorCode::PreconditionFailed,
            "Agent socket path has no parent directory",
        )
    })?;
    if !parent.exists() {
        fs::create_dir_all(parent).map_err(|e| {
            xpanel_err(
                ErrorCode::PreconditionFailed,
                format!("Failed creating socket directory {}: {e}", parent.display()),
            )
        })?;
        if unsafe { libc::geteuid() } == 0 && socket_gid > 0 {
            let _ = chown_root_group(parent, socket_gid);
        }
        let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o711));
    }
    let meta = fs::symlink_metadata(parent).map_err(|e| {
        xpanel_err(
            ErrorCode::PreconditionFailed,
            format!(
                "Cannot stat socket parent directory {}: {e}",
                parent.display()
            ),
        )
    })?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(xpanel_err(
            ErrorCode::PreconditionFailed,
            format!(
                "Socket parent {} must be a real directory",
                parent.display()
            ),
        ));
    }
    if unsafe { libc::geteuid() } == 0 {
        let _ = assert_root_owned_agent_path(parent);
    }
    Ok(())
}

fn remove_existing_socket(socket_path: &Path) -> Result<()> {
    match fs::symlink_metadata(socket_path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.file_type().is_socket() {
                return Err(xpanel_err(
                    ErrorCode::PreconditionFailed,
                    format!(
                        "Refusing to unlink non-socket path at {}",
                        socket_path.display()
                    ),
                ));
            }
            fs::remove_file(socket_path).map_err(|e| {
                xpanel_err(
                    ErrorCode::PreconditionFailed,
                    format!(
                        "Failed removing stale socket {}: {e}",
                        socket_path.display()
                    ),
                )
            })
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(xpanel_err(
            ErrorCode::PreconditionFailed,
            format!("Failed inspecting socket {}: {e}", socket_path.display()),
        )),
    }
}

pub(crate) fn resolve_socket_gid(group_name: &str) -> Result<u32> {
    for var in ["XPANEL_AGENT_GID", "XPANEL_AGENT_SOCKET_GID"] {
        if let Ok(raw) = std::env::var(var) {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                let gid = trimmed
                    .parse::<u32>()
                    .ok()
                    .filter(|&v| v > 0)
                    .ok_or_else(|| {
                        xpanel_err(
                            ErrorCode::PreconditionFailed,
                            format!("{var} must be a positive dedicated group ID"),
                        )
                    })?;
                return Ok(gid);
            }
        }
    }
    for candidate in [group_name, "xpanel-agent", "xpanel"] {
        if let Some(gid) = resolve_group_gid_by_name(candidate)
            && gid > 0
        {
            return Ok(gid);
        }
    }
    let euid = unsafe { libc::geteuid() };
    if euid == 0 {
        Ok(0)
    } else {
        Ok(unsafe { libc::getegid() })
    }
}

#[allow(dead_code)]
fn _default_socket_dir(path: &Path) -> PathBuf {
    path.parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("/run/xpanel"))
}

fn apply_and_verify_socket_security(
    socket_path: &Path,
    socket_gid: u32,
    euid: u32,
    allow_dev_os: bool,
) -> Result<()> {
    if euid == 0 {
        chown_root_group(socket_path, socket_gid)?;
        chmod_path(socket_path, DEFAULT_SOCKET_MODE)?;
        verify_socket_metadata(socket_path, socket_gid, DEFAULT_SOCKET_MODE)?;
        return Ok(());
    }
    if !allow_dev_os {
        return Err(xpanel_err(
            ErrorCode::PreconditionFailed,
            "xpanel-agent must run as root to set socket ownership",
        ));
    }
    chmod_path(socket_path, DEFAULT_SOCKET_MODE)?;
    let meta = fs::symlink_metadata(socket_path).map_err(|_| {
        xpanel_err(
            ErrorCode::PreconditionFailed,
            "agent socket metadata unreadable",
        )
    })?;
    if !meta.file_type().is_socket()
        || meta.uid() != euid
        || meta.gid() != socket_gid
        || (meta.mode() & 0o7777) != DEFAULT_SOCKET_MODE
    {
        return Err(xpanel_err(
            ErrorCode::PreconditionFailed,
            "agent socket permissions were not applied",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::apply_and_verify_socket_security;
    use std::fs;
    use std::os::unix::net::UnixListener;
    use xpanel_core::ErrorCode;

    #[test]
    fn unprivileged_socket_security_fails_closed_unless_dev_os_enabled() {
        let dir = std::env::temp_dir().join(format!("xpanel-sock-test-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let sock_path = dir.join("agent.sock");
        let _listener = UnixListener::bind(&sock_path).unwrap();
        let euid = unsafe { libc::geteuid() };
        let egid = unsafe { libc::getegid() };
        if euid != 0 {
            let err = apply_and_verify_socket_security(&sock_path, egid, euid, false).unwrap_err();
            assert_eq!(err.code, ErrorCode::PreconditionFailed);

            apply_and_verify_socket_security(&sock_path, egid, euid, true).unwrap();
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_request_runs_to_its_end_when_the_caller_hangs_up() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};
        use tokio::io::AsyncWriteExt;
        // SAFETY: no other test in this crate reads or writes this variable concurrently.
        unsafe { std::env::set_var("XPANEL_ALLOW_DEV_OS", "1") };
        let dir = std::env::temp_dir().join(format!("xpanel-sock-test-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let sock = dir.join("agent.sock");
        let done = Arc::new(AtomicBool::new(false));
        let flag = done.clone();
        let router = axum::Router::new().route(
            "/slow",
            axum::routing::post(move || async move {
                tokio::time::sleep(std::time::Duration::from_millis(300)).await;
                flag.store(true, Ordering::SeqCst);
                "ok"
            }),
        );
        let (tx, rx) = tokio::sync::watch::channel(false);
        let (egid, euid) = unsafe { (libc::getegid(), libc::geteuid()) };
        let path = sock.clone();
        let server = tokio::spawn(async move {
            super::serve_unix_listener(&path, egid, [euid].into(), router, rx).await
        });
        while !sock.exists() {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        let mut client = tokio::net::UnixStream::connect(&sock).await.unwrap();
        client
            .write_all(b"POST /slow HTTP/1.1\r\nHost: agent\r\nContent-Length: 0\r\n\r\n")
            .await
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        drop(client);
        tokio::time::sleep(std::time::Duration::from_millis(600)).await;
        assert!(
            done.load(Ordering::SeqCst),
            "the handler was cut off with the connection"
        );
        tx.send(true).unwrap();
        let _ = server.await;
        let _ = fs::remove_dir_all(&dir);
    }
}
