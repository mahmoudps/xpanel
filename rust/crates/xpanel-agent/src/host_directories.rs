//! What one directory of the server holds, for root's path fields: `GET /host/directories?path=`.
//! The path is resolved without following a symbolic link anywhere on it, so the list is always of
//! the directory the path names. Nothing here changes the host.

use std::os::fd::AsFd;
use std::sync::Arc;

use axum::Router;
use nix::dir::{Dir, Type};
use nix::errno::Errno;
use nix::fcntl::{AT_FDCWD, AtFlags, OFlag, OpenHow, ResolveFlag, openat2};
use nix::sys::stat::{SFlag, fstatat};
use serde_json::{Value, json};
use xpanel_core::{ErrorCode, Result};

use crate::host_call::{self as call, HostCall, invalid, refused};
use crate::routes::AgentAppState;

/// A larger directory is listed this far, unsorted on disk; the field narrows as a name is typed.
const LISTED: usize = 1000;

pub(crate) fn routes() -> Router<Arc<AgentAppState>> {
    Router::new().route("/host/directories", call::get(list))
}

async fn list(op: HostCall) -> Result<Value> {
    let path = op.query.get("path").cloned().unwrap_or_default();
    tokio::task::spawn_blocking(move || read(&path))
        .await
        .map_err(|_| {
            refused(
                ErrorCode::ServiceUnavailable,
                "directory_unreadable",
                "the directory could not be read",
            )
        })?
}

/// An absolute path of plain names: no `.`, `..`, empty or overlong part.
fn valid(path: &str) -> bool {
    path == "/"
        || (path.len() <= 4096
            && path.strip_prefix('/').is_some_and(|rest| {
                rest.split('/').all(|part| {
                    !part.is_empty() && part != "." && part != ".." && part.len() <= 255
                })
            })
            && !path.contains('\0'))
}

fn read(path: &str) -> Result<Value> {
    if !valid(path) {
        return Err(invalid(
            "path_invalid",
            "enter an absolute path without . or ..",
        ));
    }
    let how = OpenHow::new()
        .flags(OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_CLOEXEC)
        .resolve(ResolveFlag::RESOLVE_NO_SYMLINKS);
    let fd = openat2(AT_FDCWD, path, how).map_err(|errno| match errno {
        // Missing, not a directory, or reached through a link: there is no directory to list here.
        Errno::ENOENT | Errno::ENOTDIR | Errno::ELOOP => refused(
            ErrorCode::NotFound,
            "directory_missing",
            "directory not found",
        ),
        _ => refused(
            ErrorCode::ServiceUnavailable,
            "directory_unreadable",
            "the directory could not be read",
        ),
    })?;
    let mut dir = Dir::from_fd(fd).map_err(|_| {
        refused(
            ErrorCode::ServiceUnavailable,
            "directory_unreadable",
            "the directory could not be read",
        )
    })?;
    let mut names = Vec::new();
    let mut truncated = false;
    for entry in dir.iter().flatten() {
        let Ok(name) = entry.file_name().to_str() else {
            continue;
        };
        if name == "." || name == ".." {
            continue;
        }
        if names.len() == LISTED {
            truncated = true;
            break;
        }
        names.push((name.to_owned(), entry.file_type()));
    }
    let mut entries = Vec::with_capacity(names.len());
    for (name, kind) in names {
        let kind = match kind {
            Some(Type::Directory) => "directory",
            Some(Type::Symlink) => "symlink",
            Some(Type::File) => "file",
            // Devices, sockets and pipes are never a path these fields take.
            Some(_) => continue,
            None => match fstatat(dir.as_fd(), name.as_str(), AtFlags::AT_SYMLINK_NOFOLLOW) {
                Ok(st) => match SFlag::from_bits_truncate(st.st_mode) & SFlag::S_IFMT {
                    SFlag::S_IFDIR => "directory",
                    SFlag::S_IFLNK => "symlink",
                    SFlag::S_IFREG => "file",
                    _ => continue,
                },
                Err(_) => continue,
            },
        };
        let full = if path == "/" {
            format!("/{name}")
        } else {
            format!("{path}/{name}")
        };
        entries.push((name, full, kind));
    }
    entries.sort();
    Ok(json!({
        "path": path,
        "entries": entries
            .into_iter()
            .map(|(name, path, kind)| json!({ "name": name, "path": path, "kind": kind }))
            .collect::<Vec<_>>(),
        "truncated": truncated,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_plain_absolute_paths_are_read() {
        for good in ["/", "/var", "/var/backups", "/srv/a b"] {
            assert!(valid(good), "{good}");
        }
        for bad in [
            "",
            "var",
            "/var/",
            "//var",
            "/var/../etc",
            "/./var",
            "/a\0b",
        ] {
            assert!(!valid(bad), "{bad:?}");
            assert_eq!(read(bad).unwrap_err().code, ErrorCode::Validation);
        }
        assert!(!valid(&format!("/{}", "a".repeat(256))));
    }

    #[test]
    fn a_directory_lists_its_entries_and_a_link_is_never_followed() {
        let temp = crate::test_dir::TestDir::new("host-directories");
        let base = temp.canonicalize().unwrap();
        std::fs::create_dir(base.join("sub")).unwrap();
        std::fs::write(base.join("note.txt"), "x").unwrap();
        std::os::unix::fs::symlink(base.join("sub"), base.join("link")).unwrap();
        let root = base.to_str().unwrap();

        let view = read(root).unwrap();
        assert_eq!(view["path"], root);
        assert_eq!(view["truncated"], false);
        let kinds: Vec<(String, String)> = view["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| {
                (
                    e["name"].as_str().unwrap().into(),
                    e["kind"].as_str().unwrap().into(),
                )
            })
            .collect();
        assert_eq!(
            kinds,
            [
                ("link".into(), "symlink".into()),
                ("note.txt".into(), "file".into()),
                ("sub".into(), "directory".into()),
            ]
        );
        assert_eq!(view["entries"][2]["path"], format!("{root}/sub"));

        for missing in ["link", "note.txt", "gone"] {
            let err = read(&format!("{root}/{missing}")).unwrap_err();
            assert_eq!(err.code, ErrorCode::NotFound, "{missing}");
        }
        assert_eq!(read(&format!("{root}/sub")).unwrap()["entries"], json!([]));
    }
}
