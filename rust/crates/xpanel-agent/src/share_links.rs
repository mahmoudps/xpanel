//! Share links: the token of a link opens one file of one account until the link ends. The file is
//! opened below the account's home without following a link, and must be the account's own and the one
//! the link was made for.

use std::fs::{File, Metadata};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;

use axum::http::{HeaderValue, header};
use axum::response::Response;
use nix::fcntl::{OFlag, OpenHow, ResolveFlag, openat2};
use serde::Deserialize;
use xpanel_core::{AccountStatus, ErrorCode, Result};
use xpanel_state::paths::server_file;

use crate::crypto_util::sha256_hex;
use crate::error::xpanel_err;
use crate::ports::AccountRecord;
use crate::state_store::{FileDesiredStateStore, read_json_if_exists};

const LINKS_FILE: &str = "file-sharing/links.json";

#[derive(Deserialize)]
struct Links {
    links: Vec<Link>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Link {
    token_hash: String,
    account_id: String,
    file: String,
    #[serde(default)]
    inode: u64,
    expires_at: String,
}

fn unavailable() -> xpanel_core::XpanelError {
    xpanel_err(ErrorCode::NotFound, "the shared file is not available")
}

/// The file a token opens. A link that ended, an account that is suspended or gone, and a file that
/// moved all answer alike.
pub(crate) fn download(store: &FileDesiredStateStore, token: &str) -> Result<Response> {
    let saved: Option<Links> =
        read_json_if_exists(&store.root_dir().join(server_file(LINKS_FILE)))?;
    let hash = sha256_hex(token.as_bytes());
    let now = xpanel_state::now_iso_utc();
    let link = saved
        .into_iter()
        .flat_map(|s| s.links)
        .find(|l| l.token_hash == hash)
        .filter(|l| {
            xpanel_state::parse_iso_utc(&l.expires_at, "expiresAt").is_ok_and(|end| end > now)
        })
        .ok_or_else(unavailable)?;
    let account = store
        .live()
        .get_account(&link.account_id)?
        .filter(|a| a.account.status == AccountStatus::Active)
        .ok_or_else(unavailable)?;
    let (file, meta) = open(&account, &link.file)?;
    if meta.ino() != link.inode {
        return Err(unavailable());
    }
    let name = link.file.rsplit('/').next().unwrap_or_default();
    let mut reply =
        crate::routes::stream_file(file, meta.len(), "application/octet-stream", "file")?;
    if let Ok(value) = HeaderValue::from_str(&attachment(name)) {
        reply
            .headers_mut()
            .insert(header::CONTENT_DISPOSITION, value);
    }
    Ok(reply)
}

/// The size of a file that can be shared, and the inode that ties a link to it.
pub(crate) fn shared_file(account: &AccountRecord, file: &str) -> Result<serde_json::Value> {
    let (_, meta) = open(account, file)?;
    Ok(serde_json::json!({ "sizeBytes": meta.len(), "inode": meta.ino() }))
}

fn open(account: &AccountRecord, file: &str) -> Result<(File, Metadata)> {
    let home = Path::new(&account.account.home);
    let below = Path::new(file)
        .strip_prefix(home)
        .map_err(|_| unavailable())?;
    open_below(home, below, account.account.uid).map_err(|_| unavailable())
}

/// Opens the regular file of `uid` at `file` below `home`, through no link and with no second name.
pub(crate) fn open_below(home: &Path, file: &Path, uid: u32) -> std::io::Result<(File, Metadata)> {
    let home = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(home)?;
    let how = OpenHow::new()
        .flags(OFlag::O_RDONLY | OFlag::O_NONBLOCK | OFlag::O_NOCTTY | OFlag::O_CLOEXEC)
        .resolve(
            ResolveFlag::RESOLVE_BENEATH
                | ResolveFlag::RESOLVE_NO_SYMLINKS
                | ResolveFlag::RESOLVE_NO_MAGICLINKS
                | ResolveFlag::RESOLVE_NO_XDEV,
        );
    let file = File::from(openat2(&home, file, how)?);
    let meta = file.metadata()?;
    if !meta.is_file() || meta.uid() != uid || meta.nlink() != 1 {
        return Err(std::io::ErrorKind::PermissionDenied.into());
    }
    Ok((file, meta))
}

/// The download header with the file's name: plain letters for old readers, the full name beside it.
fn attachment(name: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_');
    let ascii: String = name
        .chars()
        .map(|c| if plain(c) { c } else { '_' })
        .collect();
    let full: String = name
        .bytes()
        .map(|b| match char::from(b) {
            c if plain(c) => c.to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect();
    format!("attachment; filename=\"{ascii}\"; filename*=UTF-8''{full}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_link_opens_the_accounts_own_file_below_its_home_only() {
        let dir = crate::test_dir::TestDir::new("xpanel-share");
        let home = dir.join("home");
        std::fs::create_dir_all(home.join("docs")).unwrap();
        std::fs::write(home.join("docs/list.txt"), "ready").unwrap();
        std::fs::write(dir.join("other.txt"), "other").unwrap();
        std::os::unix::fs::symlink(dir.join("other.txt"), home.join("docs/link.txt")).unwrap();
        std::fs::hard_link(dir.join("other.txt"), home.join("docs/hard.txt")).unwrap();
        let uid = std::fs::metadata(&home).unwrap().uid();
        let open = |file: &str, uid| open_below(&home, Path::new(file), uid);

        assert_eq!(open("docs/list.txt", uid).unwrap().1.len(), 5);
        for refused in [
            "docs",
            "docs/none.txt",
            "docs/link.txt",
            "docs/hard.txt",
            "../other.txt",
        ] {
            let missing = open(refused, uid).unwrap_err().kind() == std::io::ErrorKind::NotFound;
            assert_eq!(missing, refused == "docs/none.txt", "{refused}");
        }
        assert!(open("docs/list.txt", uid + 1).is_err());
    }

    #[test]
    fn the_download_carries_the_files_name() {
        assert_eq!(
            attachment("تقرير \"1\".pdf"),
            "attachment; filename=\"_______1_.pdf\"; filename*=UTF-8''%D8%AA%D9%82%D8%B1%D9%8A%D8%B1%20%221%22.pdf"
        );
    }
}
