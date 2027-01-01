//! Empties single pages out of nginx's page cache, by the site's own word that they changed.
//!
//! nginx names each cached file by a digest, and keeps one more for each form of a page (`Vary`), so
//! a page's files are found by the address written in them. nginx takes a missing file for a page it
//! never cached.

use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::Read;
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::oneshot;
use xpanel_core::{ErrorCode, Result, XpanelError};
use xpanel_os::web::XP_NGINX_CACHE_DIR;

use crate::error::xpanel_err_detail;
use crate::ports::AccountRecord;
use crate::routes::AgentAppState;
use crate::state_store::FileDesiredStateStore;

const MAX_PATHS: usize = 200;
/// The address stands behind a header of some hundred bytes.
const HEAD_BYTES: u64 = 8192;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    /// A name of one of the account's sites; every site of the account when absent.
    pub host: Option<String>,
    /// The pages, each with whatever its address asks for after `?` and with the pages that
    /// continue its list (`/news/page/2/`). All of them when absent.
    pub paths: Option<Vec<String>>,
}

/// An address as a browser may write it in more than one way: `%d8` and `%D8`.
fn plain(path: &str) -> Vec<u8> {
    let mut left = path.as_bytes();
    let mut out = Vec::with_capacity(left.len());
    while let [first, rest @ ..] = left {
        let sign = (*first == b'%').then(|| rest.get(..2)).flatten();
        match sign.and_then(|two| hex::decode(two).ok()) {
            Some(byte) => {
                out.extend(byte);
                left = &rest[2..];
            }
            None => {
                out.push(*first);
                left = rest;
            }
        }
    }
    out
}

struct Wanted {
    hosts: BTreeSet<String>,
    paths: Option<Vec<Vec<u8>>>,
}

impl Wanted {
    /// `key` is nginx's: `<epoch>:<scheme>://<host><address>`, without the epoch until the account's
    /// first purge.
    fn has(&self, key: &str) -> bool {
        self.has_address(key)
            || key.split_once(':').is_some_and(|(epoch, rest)| {
                epoch.bytes().all(|b| b.is_ascii_alphanumeric()) && self.has_address(rest)
            })
    }

    fn has_address(&self, key: &str) -> bool {
        let Some(address) = ["https://", "http://"].iter().find_map(|scheme| {
            let rest = key.strip_prefix(scheme)?;
            let host = &rest[..rest.find('/')?];
            self.hosts.contains(host).then(|| &rest[host.len()..])
        }) else {
            return false;
        };
        let Some(paths) = &self.paths else {
            return true;
        };
        let address = plain(address.split('?').next().unwrap_or_default());
        paths.iter().any(|path| {
            address.strip_prefix(path.as_slice()).is_some_and(|rest| {
                rest.is_empty()
                    || (path.ends_with(b"/")
                        && rest.strip_prefix(b"page/").is_some_and(|page| {
                            let page = page.strip_suffix(b"/").unwrap_or(page);
                            !page.is_empty() && page.iter().all(u8::is_ascii_digit)
                        }))
            })
        })
    }
}

fn key(file: &Path) -> Option<String> {
    let mut head = Vec::new();
    File::open(file)
        .ok()?
        .take(HEAD_BYTES)
        .read_to_end(&mut head)
        .ok()?;
    const MARK: &[u8] = b"\nKEY: ";
    let at = head.windows(MARK.len()).position(|w| w == MARK)? + MARK.len();
    let key = head[at..].split(|b| *b == b'\n').next()?;
    Some(String::from_utf8_lossy(key).into_owned())
}

/// One look through the cache for everything asked for; how many files each asked for lost.
fn empty(cache: &Path, wanted: &[Wanted]) -> Vec<usize> {
    let mut open = vec![cache.to_path_buf()];
    let mut emptied = vec![0; wanted.len()];
    while let Some(folder) = open.pop() {
        // Files come and go while nginx works.
        for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
            let path = entry.path();
            match entry.file_type() {
                Ok(kind) if kind.is_dir() => open.push(path),
                Ok(kind) if kind.is_file() => {
                    let Some(key) = key(&path) else { continue };
                    let hit: Vec<usize> =
                        (0..wanted.len()).filter(|i| wanted[*i].has(&key)).collect();
                    if !hit.is_empty() && fs::remove_file(&path).is_ok() {
                        hit.into_iter().for_each(|i| emptied[i] += 1);
                    }
                }
                _ => {}
            }
        }
    }
    emptied
}

/// Every name the account's sites answer to.
fn sites(store: &FileDesiredStateStore, account_id: &str) -> Result<BTreeSet<String>> {
    let domains = store.list_domains(Some(account_id))?;
    let declared: BTreeSet<_> = domains.into_iter().map(|d| d.name).collect();
    Ok(declared
        .iter()
        .flat_map(|name| xpanel_os::web::domain_names(name, &declared))
        .collect())
}

/// `POST /accounts/{u}/page-cache/purge`.
pub async fn purge(state: &AgentAppState, acc: &AccountRecord, asked: Request) -> Result<Value> {
    let refuse = |code, message: &str| -> XpanelError {
        xpanel_err_detail(code, message, &[("stateChanged", json!(false))])
    };
    let own = sites(&state.store, &acc.account.id)?;
    let hosts = match asked.host {
        None => own,
        Some(host) if own.contains(&host) => BTreeSet::from([host]),
        Some(_) => {
            return Err(refuse(
                ErrorCode::NotFound,
                "the domain is not an active site of this account",
            ));
        }
    };
    let paths = asked.paths.unwrap_or_default();
    if paths.len() > MAX_PATHS || !paths.iter().all(|p| p.starts_with('/') && p.len() <= 2048) {
        return Err(refuse(
            ErrorCode::Validation,
            "name up to 200 pages by their addresses, each starting with /",
        ));
    }
    let wanted = Wanted {
        hosts,
        paths: (!paths.is_empty()).then(|| paths.iter().map(|p| plain(p)).collect()),
    };
    let emptied = in_one_look(wanted, |all| empty(Path::new(XP_NGINX_CACHE_DIR), all)).await;
    let emptied = emptied.ok_or_else(|| {
        refuse(
            ErrorCode::ServiceUnavailable,
            "the page cache could not be read",
        )
    })?;
    Ok(json!({ "emptied": emptied }))
}

/// Drops every page of an account whose sites were replaced. A page that stays renews itself in time.
pub async fn drop_all(store: &FileDesiredStateStore, account_id: &str) {
    let hosts = match sites(store, account_id) {
        Ok(hosts) if !hosts.is_empty() => hosts,
        _ => return,
    };
    let wanted = Wanted { hosts, paths: None };
    if in_one_look(wanted, |all| empty(Path::new(XP_NGINX_CACHE_DIR), all))
        .await
        .is_none()
    {
        tracing::warn!("the page cache of an account was not emptied");
    }
}

/// The longest pause between two looks through the cache.
const REST: Duration = Duration::from_secs(5);

/// Every look reads the files of all accounts, so one look serves all who asked before it began,
/// and the disk rests afterwards for as long as it took.
async fn in_one_look(
    wanted: Wanted,
    look: impl FnOnce(&[Wanted]) -> Vec<usize> + Send + 'static,
) -> Option<usize> {
    static WAITING: Mutex<Vec<(Wanted, oneshot::Sender<usize>)>> = Mutex::new(Vec::new());
    static ONE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let (tell, mut told) = oneshot::channel();
    WAITING
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push((wanted, tell));
    let one = tokio::select! {
        biased;
        emptied = &mut told => return emptied.ok(),
        one = ONE.lock() => one,
    };
    let all = std::mem::take(&mut *WAITING.lock().unwrap_or_else(|e| e.into_inner()));
    if !all.is_empty() {
        let (wanted, asking): (Vec<_>, Vec<_>) = all.into_iter().unzip();
        let began = Instant::now();
        let emptied = tokio::task::spawn_blocking(move || look(&wanted)).await;
        for (tell, emptied) in asking.into_iter().zip(emptied.unwrap_or_default()) {
            // Whoever asked may have gone.
            let _ = tell.send(emptied);
        }
        tokio::spawn(async move {
            tokio::time::sleep(began.elapsed().min(REST)).await;
            drop(one);
        });
    }
    told.await.ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wanted(paths: Option<&[&str]>) -> Wanted {
        Wanted {
            hosts: BTreeSet::from(["shop.example".to_owned()]),
            paths: paths.map(|all| all.iter().map(|p| plain(p)).collect()),
        }
    }

    #[test]
    fn a_page_is_known_by_its_address_in_every_form_a_browser_writes_it() {
        let some = wanted(Some(&["/", "/news/", "/%d8%a7/"]));
        for key in [
            "https://shop.example/",
            "e1:http://shop.example/?utm=1",
            "e1:https://shop.example/news/",
            "e1:https://shop.example/news/page/12/",
            "e1:https://shop.example/page/2",
            "e1:https://shop.example/%D8%A7/?a=b:c",
        ] {
            assert!(some.has(key), "{key}");
        }
        for key in [
            "e1:https://shop.example/news/one/",
            "e1:https://shop.example/news/page/x/",
            "e1:https://other.example/news/",
            "e1:https://other.example/x:https://shop.example/news/",
            "https://other.shop.example/",
            "e1:https://shop.example",
            "https:shop.example/news/",
            "http://sshop.example/news/",
            "",
        ] {
            assert!(!some.has(key), "{key}");
        }
        assert!(wanted(None).has("e1:https://shop.example/any/thing"));
        assert!(!wanted(None).has("e1:https://other.example/any/thing"));
    }

    #[test]
    fn only_the_files_of_the_pages_go() {
        let cache = std::env::temp_dir().join(format!("page-cache-{}", uuid::Uuid::new_v4()));
        let write = |name: &str, key: &str| {
            let path = cache.join("a/b1").join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            let mut bytes = vec![5, 0, 255, 0];
            bytes.extend(format!("x\nKEY: {key}\nHTTP/1.1 200 OK\r\n\r\nKEY: no").bytes());
            fs::write(path, bytes).unwrap();
        };
        write("one", "e1:https://shop.example/news/");
        write("one-gzip", "e1:https://shop.example/news/");
        write("two", "e1:https://shop.example/about/");
        write("three", "e1:https://other.example/news/");
        assert_eq!(
            empty(
                &cache,
                &[wanted(Some(&["/news/"])), wanted(Some(&["/no/"]))]
            ),
            [2, 0]
        );
        assert_eq!(empty(&cache, &[wanted(None)]), [1]);
        assert_eq!(fs::read_dir(cache.join("a/b1")).unwrap().count(), 1);
        fs::remove_dir_all(cache).unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn one_look_serves_all_who_asked_before_it_began() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static LOOKS: AtomicUsize = AtomicUsize::new(0);
        let ask = || {
            in_one_look(wanted(None), |all| {
                LOOKS.fetch_add(1, Ordering::SeqCst);
                vec![7; all.len()]
            })
        };
        let all = futures::future::join_all((0..20).map(|_| ask())).await;
        assert!(all.iter().all(|emptied| *emptied == Some(7)), "{all:?}");
        assert!(LOOKS.load(Ordering::SeqCst) <= 2);
    }
}
