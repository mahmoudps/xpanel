//! The files of a home in portions. Each comes over its own connection, so one that breaks costs
//! the portion on its way and not the home, and the time a home takes has no bound.

use std::collections::HashMap;
use std::time::Duration;

use xpanel_core::Result;

use crate::cpanel_import::home_list::Listed;

/// What one connection brings: minutes of work, and few enough of them for a home of millions of
/// small files.
const BYTES: u64 = 4 << 30;
const ENTRIES: usize = 50_000;

/// What a copy waits, in seconds, before it asks a source again that went away: a restart of the
/// server or a cut of the network of up to half an hour.
const WAITS: [u64; 7] = [5, 15, 60, 120, 300, 600, 600];

/// What tar packs in one connection.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Portion {
    /// The names, each ended by a NUL.
    pub(super) names: Vec<u8>,
    /// How many of them are no folder.
    pub(super) files: u64,
    entries: usize,
    bytes: u64,
}

impl Portion {
    fn put(&mut self, name: &[u8], folder: bool, bytes: u64) {
        self.names.extend_from_slice(name);
        self.names.push(0);
        self.files += u64::from(!folder);
        self.entries += 1;
        self.bytes += bytes;
    }

    fn is_full(&self) -> bool {
        self.bytes >= BYTES || self.entries >= ENTRIES
    }
}

#[derive(Default)]
pub(super) struct Portions {
    all: Vec<Portion>,
    /// The folder tar starts in, by its name in the archive and its own.
    base: Option<(Vec<u8>, Vec<u8>)>,
    /// One more name of a file: that file's, and its own.
    links: Vec<(Vec<u8>, Vec<u8>)>,
}

impl Portions {
    pub(super) fn add(&mut self, item: &Listed) {
        let (name, origin) = (item.name(), item.origin());
        let (archive, own) = self
            .base
            .get_or_insert_with(|| (name.to_vec(), origin.to_vec()));
        if let Some(file) = item.another_name_of() {
            let below = file.strip_prefix(archive.as_slice()).unwrap_or(file);
            let file = [own.as_slice(), below].concat();
            self.links.push((file, origin.to_vec()));
            return;
        }
        self.open().put(origin, item.is_dir(), item.size());
    }

    /// A device or a pipe, by its line of the list: it comes for the import to name it.
    pub(super) fn add_special(&mut self, line: &str) {
        if let Some(name) = Listed::special(line) {
            self.open().put(&name, false, 0);
        }
    }

    /// The portion that takes the next entry.
    fn open(&mut self) -> &mut Portion {
        if self.all.last().is_none_or(Portion::is_full) {
            self.all.push(Portion::default());
        }
        self.all.last_mut().expect("a portion")
    }

    /// Of `list` the entries that `wanted` names, which come in the order of the list.
    pub(super) fn of(list: &[Listed], wanted: &[u8]) -> Self {
        let mut wanted = wanted.split(|b| *b == 0).peekable();
        let mut portions = Self::default();
        for item in list {
            if wanted.next_if(|name| *name == item.origin()).is_some() {
                portions.add(item);
            }
        }
        portions
    }

    /// How many files there are.
    pub(super) fn files(&self) -> u64 {
        self.all.iter().map(|p| p.files).sum::<u64>() + self.links.len() as u64
    }

    /// The portions, a file's other names beside it: tar tells them only within one run, and would
    /// send the file once more.
    pub(super) fn finish(mut self) -> Vec<Portion> {
        let mut links: HashMap<Vec<u8>, Vec<Vec<u8>>> = HashMap::new();
        for (file, link) in std::mem::take(&mut self.links) {
            links.entry(file).or_default().push(link);
        }
        for portion in &mut self.all {
            if links.is_empty() {
                break;
            }
            let beside: Vec<Vec<u8>> = portion
                .names
                .split(|b| *b == 0)
                .filter_map(|name| links.remove(name))
                .flatten()
                .collect();
            beside.iter().for_each(|name| portion.put(name, false, 0));
        }
        // A sync that does not send the file itself.
        let mut alone: Vec<Vec<u8>> = links.into_values().flatten().collect();
        alone.sort();
        alone
            .iter()
            .for_each(|name| self.open().put(name, false, 0));
        self.all
    }
}

/// The tries a copy has left while its connection breaks.
pub(super) struct Tries(std::slice::Iter<'static, u64>);

impl Tries {
    pub(super) fn new() -> Self {
        Self(WAITS.iter())
    }

    /// Waits before the next try, or gives back `why` the last one failed when it was one too many.
    pub(super) async fn after(&mut self, why: xpanel_core::XpanelError) -> Result<()> {
        let Some(wait) = self.0.next() else {
            return Err(why);
        };
        tracing::warn!(wait, "the connection to the source of a copy broke: {why}");
        tokio::time::sleep(Duration::from_secs(*wait)).await;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn listed(line: &str) -> Listed {
        Listed::parse(line).unwrap().unwrap()
    }

    #[test]
    fn a_home_goes_in_portions_and_a_files_other_names_go_with_it() {
        let file = |name: &str, size: u64| {
            listed(&format!(
                "-rw-r--r-- 1/1 {size} 2026-12-01 00:00:00 \"cpmove-bob/homedir/{name}//./{name}\""
            ))
        };
        let list = [
            listed("drwx--x--x 1/1 0 2026-12-01 00:00:00 \"cpmove-bob/homedir//.\""),
            file("a", BYTES),
            file("b", 1),
            listed(
                "hrw-r--r-- 1/1 0 2026-12-01 00:00:00 \"cpmove-bob/homedir/c//./c\" link to \"cpmove-bob/homedir/a//./a\"",
            ),
        ];
        let sent = |portions: Portions| {
            let all: Vec<(String, u64)> = portions
                .finish()
                .into_iter()
                .map(|p| (String::from_utf8(p.names).unwrap(), p.files))
                .collect();
            all
        };
        let mut whole = Portions::default();
        list.iter().for_each(|item| whole.add(item));
        whole.add_special(r#"prw-r--r-- 1/1 0 2026-12-01 00:00:00 "cpmove-bob/homedir/p//./p""#);
        assert_eq!(whole.files(), 4);
        let first = (".\0./a\0./c\0".to_owned(), 2);
        assert_eq!(sent(whole), [first, ("./b\0./p\0".to_owned(), 2)]);
        // A sync that sends the other name alone sends it as a file.
        let some = Portions::of(&list, b".\0./b\0./c\0");
        assert_eq!(sent(some), [(".\0./b\0./c\0".to_owned(), 2)]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_broken_connection_is_made_again_for_half_an_hour() {
        let broken = || crate::error::xpanel_err(xpanel_core::ErrorCode::ServiceUnavailable, "cut");
        let began = tokio::time::Instant::now();
        let mut tries = Tries::new();
        let mut again = 0;
        let last = loop {
            match tries.after(broken()).await {
                Ok(()) => again += 1,
                Err(why) => break why,
            }
        };
        assert_eq!((again, last.message.as_str()), (WAITS.len(), "cut"));
        // The source keeps the packed settings that long.
        let waited = began.elapsed().as_secs();
        assert!((1500..u64::from(super::super::FOLDER_KEPT)).contains(&waited));
    }
}
