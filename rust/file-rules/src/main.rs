//! `xpanel-file-rules` reads the files of websites with the administrator's own YARA rules. It
//! runs as the account whose files it reads, takes one request as JSON on its input, says what
//! it found as JSON on its output, and ends.
//!
//! `check` reads the rules alone and names them, or says what is wrong with them.
//! `scan` looks into folders: the files that changed at or after `since`, those in `also`, and
//! every file after `from`, the place where a look before this one stopped.

use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{self, Read};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use yara_x::{Compiler, MetaValue, Rules, Scanner};

/// A larger file is passed over: what an intruder leaves in a website is small.
const MOST_BYTES: u64 = 16 << 20;
/// The time one file may take; rules can be slow by accident.
const FILE_TIME: Duration = Duration::from_secs(5);
const MOST_FOUND: usize = 2000;
/// The rules named for one file.
const MOST_NAMES: usize = 5;
const MOST_ERROR_BYTES: usize = 4000;

/// A file by its folder in the request and its path there; the files are read in this order.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
struct Place {
    folder: usize,
    path: PathBuf,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Request {
    rules: String,
    #[serde(default)]
    folders: Vec<PathBuf>,
    #[serde(default)]
    since: i64,
    #[serde(default)]
    from: Option<Place>,
    #[serde(default)]
    also: BTreeSet<PathBuf>,
    #[serde(default)]
    seconds: u64,
}

#[derive(Serialize)]
struct Checked {
    names: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Found {
    /// The place of its folder in the request.
    folder: usize,
    path: String,
    /// The rules that match, with what their `description` says of the first.
    rules: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<String>,
    /// The line of the first match.
    line: usize,
    sha256: String,
    bytes: u64,
    mode: u32,
    changed_at: i64,
}

#[derive(Default, Serialize)]
struct Answer {
    /// Files read with the rules.
    read: u64,
    /// Files that were too large, too slow or not readable.
    skipped: u64,
    /// The last file that was read, when the look stopped before the end.
    next: Option<Place>,
    found: Vec<Found>,
}

fn compile(source: &str) -> Result<Rules, String> {
    let mut compiler = Compiler::new();
    // The rules are one text: nothing else of the server is read for them.
    compiler.enable_includes(false);
    match compiler.add_source(source) {
        Ok(_) => Ok(compiler.build()),
        Err(e) => {
            let mut text = e.to_string();
            let end = (0..=MOST_ERROR_BYTES.min(text.len()))
                .rev()
                .find(|at| text.is_char_boundary(*at));
            text.truncate(end.unwrap_or(0));
            Err(text)
        }
    }
}

fn check(request: &Request) -> Checked {
    match compile(&request.rules) {
        Ok(rules) => Checked {
            names: rules.iter().map(|r| r.identifier().to_owned()).collect(),
            error: None,
        },
        Err(error) => Checked {
            names: Vec::new(),
            error: Some(error),
        },
    }
}

struct Scan<'r> {
    scanner: Scanner<'r>,
    request: &'r Request,
    until: Instant,
    user: u32,
    reached: Option<Place>,
    answer: Answer,
}

impl Scan<'_> {
    fn is_over(&self) -> bool {
        Instant::now() >= self.until || self.answer.found.len() >= MOST_FOUND
    }

    /// Reads a folder and those in it, never through a link and in the order of the names. False
    /// when it stopped before the end.
    fn folder(&mut self, at: usize, root: &Path) -> bool {
        let mut open = vec![(root.to_owned(), true)];
        while let Some((path, is_folder)) = open.pop() {
            if self.is_over() {
                return false;
            }
            if !is_folder {
                self.file(at, root, &path);
                continue;
            }
            let Ok(entries) = fs::read_dir(&path) else {
                self.answer.skipped += u64::from(path != root);
                continue;
            };
            let mut entries: Vec<_> = entries
                .flatten()
                .filter_map(|e| Some((e.path(), e.file_type().ok()?)))
                .filter(|(_, kind)| kind.is_dir() || kind.is_file())
                .map(|(path, kind)| (path, kind.is_dir()))
                .collect();
            entries.sort_unstable_by(|a, b| b.cmp(a));
            open.append(&mut entries);
        }
        true
    }

    fn file(&mut self, at: usize, root: &Path, path: &Path) {
        let place = path.strip_prefix(root).ok().and_then(Path::to_str);
        let place = place.map(|name| Place {
            folder: at,
            path: name.into(),
        });
        let is_after = place > self.request.from && self.request.from.is_some();
        if place.is_some() {
            self.reached = place;
        }
        let Ok(about) = fs::symlink_metadata(path) else {
            return;
        };
        let wanted =
            is_after || about.ctime() >= self.request.since || self.request.also.contains(path);
        if !wanted || !about.is_file() || about.uid() != self.user || about.len() == 0 {
            return;
        }
        let mut bytes = Vec::new();
        let read = about.len() <= MOST_BYTES
            && File::open(path)
                .and_then(|file| file.take(MOST_BYTES).read_to_end(&mut bytes))
                .is_ok();
        let Some(name) = path.strip_prefix(root).ok().and_then(Path::to_str) else {
            self.answer.skipped += 1;
            return;
        };
        let results = match self.scanner.scan(&bytes) {
            Ok(results) if read => results,
            _ => {
                self.answer.skipped += 1;
                return;
            }
        };
        self.answer.read += 1;
        let mut matching = results.matching_rules().peekable();
        let Some(first) = matching.peek() else {
            return;
        };
        let description = first.metadata().find_map(|(key, value)| match value {
            MetaValue::String(text) if key == "description" => {
                Some(text.chars().take(200).collect())
            }
            _ => None,
        });
        let matched = first
            .patterns()
            .find_map(|p| p.matches().next().map(|m| m.range().start));
        let before = &bytes[..matched.unwrap_or(0)];
        let line = 1 + before.iter().filter(|b| **b == b'\n').count();
        self.answer.found.push(Found {
            folder: at,
            path: name.to_owned(),
            rules: matching
                .take(MOST_NAMES)
                .map(|r| r.identifier().to_owned())
                .collect(),
            description,
            line,
            sha256: hex(&Sha256::digest(&bytes)),
            bytes: about.len(),
            mode: about.mode() & 0o7777,
            changed_at: about.ctime(),
        });
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn scan(request: &Request) -> Result<Answer, String> {
    let rules = compile(&request.rules)?;
    let mut scanner = Scanner::new(&rules);
    scanner.set_timeout(FILE_TIME).max_matches_per_pattern(1000);
    let mut scan = Scan {
        scanner,
        request,
        until: Instant::now() + Duration::from_secs(request.seconds),
        user: nix::unistd::geteuid().as_raw(),
        reached: None,
        answer: Answer::default(),
    };
    let mut whole = true;
    for (at, folder) in request.folders.iter().enumerate() {
        whole = whole && scan.folder(at, folder);
    }
    if !whole {
        // What was still to be read stays so when this look did not even come to it.
        let start = Place {
            folder: 0,
            path: PathBuf::new(),
        };
        let next = scan.reached.max(request.from.clone());
        scan.answer.next = next.or(Some(start));
    }
    Ok(scan.answer)
}

fn run(way: Option<&str>) -> Result<String, String> {
    let mut text = String::new();
    let mut take = || {
        io::stdin()
            .read_to_string(&mut text)
            .map_err(|e| e.to_string())?;
        serde_json::from_str::<Request>(&text).map_err(|e| e.to_string())
    };
    let answer = match way {
        Some("check") => serde_json::to_string(&check(&take()?)),
        Some("scan") => serde_json::to_string(&scan(&take()?)?),
        _ => return Err("usage: xpanel-file-rules check | scan".to_owned()),
    };
    answer.map_err(|e| e.to_string())
}

fn main() -> std::process::ExitCode {
    match run(std::env::args().nth(1).as_deref()) {
        Ok(answer) => {
            println!("{answer}");
            std::process::ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("xpanel-file-rules: {e}");
            std::process::ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RULES: &str = r#"
rule harmless_marker {
    meta: description = "Written for this test"
    strings: $a = "XPANEL-HARMLESS-TEST-MARKER"
    condition: $a and filesize < 1KB
}
rule never { condition: false }
"#;

    fn request(folder: &Path) -> Request {
        Request {
            rules: RULES.to_owned(),
            folders: vec![folder.to_owned()],
            since: 0,
            from: None,
            also: BTreeSet::new(),
            seconds: 30,
        }
    }

    #[test]
    fn rules_are_named_or_their_fault_is_told() {
        let mut ask = request(Path::new("/none"));
        assert_eq!(check(&ask).names, ["harmless_marker", "never"]);
        ask.rules = "rule broken {\n condition: $a }".to_owned();
        let said = check(&ask);
        assert!(said.names.is_empty());
        assert!(said.error.unwrap().contains("line:2"));
        ask.rules = "include \"/etc/hostname\"".to_owned();
        assert!(check(&ask).error.is_some(), "no other file is read");
    }

    #[test]
    fn a_scan_reads_what_changed_and_what_it_is_told_and_follows_no_link() {
        let root = std::env::temp_dir().join(format!("xp-rules-{}", std::process::id()));
        fs::create_dir_all(root.join("a/b")).unwrap();
        fs::write(
            root.join("a/b/marked.txt"),
            "x\nXPANEL-HARMLESS-TEST-MARKER",
        )
        .unwrap();
        fs::write(root.join("a/plain.txt"), "nothing").unwrap();
        std::os::unix::fs::symlink(root.join("a"), root.join("link")).unwrap();
        let mut ask = request(&root);
        let got = scan(&ask).unwrap();
        assert_eq!((got.read, got.skipped, got.next), (2, 0, None));
        assert_eq!(got.found.len(), 1);
        let found = &got.found[0];
        assert_eq!((found.path.as_str(), found.folder), ("a/b/marked.txt", 0));
        assert_eq!(found.rules, ["harmless_marker"]);
        assert_eq!(found.line, 2);
        assert_eq!(found.description.as_deref(), Some("Written for this test"));
        ask.since = i64::MAX;
        assert_eq!(scan(&ask).unwrap().read, 0);
        ask.also.insert(root.join("a/b/marked.txt"));
        assert_eq!(scan(&ask).unwrap().found.len(), 1);
        ask.also.clear();
        // It goes on after the place where one before it stopped.
        for (path, read) in [("", 2), ("a/b/marked.txt", 1), ("a/plain.txt", 0)] {
            ask.from = Some(Place {
                folder: 0,
                path: path.into(),
            });
            assert_eq!(scan(&ask).unwrap().read, read, "{path}");
        }
        ask.seconds = 0;
        assert_eq!(
            scan(&ask).unwrap().next,
            ask.from,
            "it says where it stopped"
        );
        fs::remove_dir_all(&root).unwrap();
    }
}
