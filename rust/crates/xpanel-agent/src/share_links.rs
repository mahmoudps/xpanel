//! Share links: the token of a link opens one file of one account until the link ends. The file is
//! opened below the account's home without following a link, and must be the account's own and the one
//! the link was made for.

use std::fs::{File, Metadata};
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use axum::http::{HeaderValue, header};
use axum::response::Response;
use serde::Deserialize;
use xpanel_core::{AccountStatus, ErrorCode, Result, file_names};
use xpanel_lifecycle::safe_path::open_below;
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
    let (file, meta) = open(&account.account.home, &link.file, account.account.uid)?;
    if meta.ino() != link.inode {
        return Err(unavailable());
    }
    let name = link.file.rsplit('/').next().unwrap_or_default();
    let mut reply =
        crate::routes::stream_file(file, meta.len(), "application/octet-stream", "file")?;
    if let Ok(value) = HeaderValue::from_str(&attachment(&file_names::shown(name))) {
        reply
            .headers_mut()
            .insert(header::CONTENT_DISPOSITION, value);
    }
    Ok(reply)
}

/// The size of a file that can be shared, and the inode that ties a link to it.
pub(crate) fn shared_file(account: &AccountRecord, file: &str) -> Result<serde_json::Value> {
    let (_, meta) = open(&account.account.home, file, account.account.uid)?;
    Ok(serde_json::json!({ "sizeBytes": meta.len(), "inode": meta.ino() }))
}

/// `file` is a name as the panel spells it; the disk may hold bytes that are not text.
fn open(home: &str, file: &str, uid: u32) -> Result<(File, Metadata)> {
    let home = Path::new(home);
    let file = file_names::on_disk(file);
    let below = file.strip_prefix(home).map_err(|_| unavailable())?;
    open_below(home, below, uid).map_err(|_| unavailable())
}

/// The download header with the file's name: plain letters for old readers, the full name beside it.
pub(crate) fn attachment(name: &str) -> String {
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
    fn a_name_in_an_old_encoding_opens_its_own_file() {
        use std::os::unix::ffi::OsStrExt as _;
        let home = crate::test_dir::TestDir::new("xpanel-share");
        let raw = home.join(std::ffi::OsStr::from_bytes(b"\xd5\xe6\xd1\xc9.jpg"));
        std::fs::write(&raw, "old").unwrap();
        let uid = home.metadata().unwrap().uid();
        let asked = file_names::text(raw.as_os_str().as_bytes());
        let base = home.to_str().unwrap();
        let (_, meta) = open(base, &asked, uid).unwrap();
        assert_eq!(meta.ino(), raw.metadata().unwrap().ino());
        assert!(open(base, &format!("{base}/????.jpg"), uid).is_err());
    }

    #[test]
    fn the_download_carries_the_files_name() {
        assert_eq!(
            attachment("تقرير \"1\".pdf"),
            "attachment; filename=\"_______1_.pdf\"; filename*=UTF-8''%D8%AA%D9%82%D8%B1%D9%8A%D8%B1%20%221%22.pdf"
        );
    }
}
