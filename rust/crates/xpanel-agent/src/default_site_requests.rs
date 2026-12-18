//! The last requests the nginx default server answered: host names no account has bound.
//!
//! Only the log's tail is read, so a large log costs a bounded read; only the four table columns
//! leave the agent (the URL, agent and referrer never do).

use std::fs::OpenOptions;
use std::io::{Read, Seek, SeekFrom};
use std::net::IpAddr;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use serde_json::{Value, json};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

pub const TAIL_BYTES: u64 = 256 * 1024;
pub const LIMIT: usize = 100;
const HOST_MAX: usize = 1024;

fn row(line: &str) -> Option<Value> {
    let raw: Value = serde_json::from_str(line).ok()?;
    let at = OffsetDateTime::parse(raw.get("time")?.as_str()?, &Rfc3339).ok()?;
    let host = raw.get("host")?.as_str()?;
    if host.is_empty() || host.len() > HOST_MAX || host.chars().any(char::is_control) {
        return None;
    }
    let address: IpAddr = raw.get("ip")?.as_str()?.parse().ok()?;
    let status = raw
        .get("status")?
        .as_u64()
        .filter(|s| (100..=599).contains(s))?;
    Some(json!({
        "at": xpanel_state::format_iso_utc(at),
        "host": host,
        "address": address.to_string(),
        "status": status,
    }))
}

/// Reads the last `TAIL_BYTES` of `path` without following a link; `None` when it cannot be read.
fn tail(path: &Path) -> Option<(Vec<u8>, bool)> {
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() {
        return None;
    }
    let start = meta.len().saturating_sub(TAIL_BYTES);
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut bytes = Vec::new();
    file.take(TAIL_BYTES).read_to_end(&mut bytes).ok()?;
    Some((bytes, start > 0))
}

/// The observation the xWHM default-site page reads: `read`, `partial` when some lines did not
/// parse, or `unavailable` when the log could not be read.
pub fn observe(path: &Path, observed_at: &str) -> Value {
    let Some((bytes, cut)) = tail(path) else {
        return json!({
            "state": "unavailable", "observedAt": observed_at, "source": "nginx-default-access-log",
            "items": [], "limit": LIMIT, "truncated": false, "malformedRecords": 0,
            "reason": "default_log_unavailable",
        });
    };
    let text = String::from_utf8_lossy(&bytes);
    let mut lines: Vec<&str> = text.split('\n').collect();
    // A cut first line is not a record; the last piece is empty or a line nginx is still writing.
    if cut && !lines.is_empty() {
        lines.remove(0);
    }
    let partial_last = lines.pop().is_some_and(|l| !l.is_empty());
    let mut malformed = u64::from(partial_last);
    let mut items: Vec<Value> = Vec::new();
    for line in lines.iter().filter(|l| !l.is_empty()) {
        match row(line) {
            Some(r) => items.push(r),
            None => malformed += 1,
        }
    }
    items.sort_by(|a, b| b["at"].as_str().cmp(&a["at"].as_str()));
    let truncated = cut || items.len() > LIMIT;
    items.truncate(LIMIT);
    json!({
        "state": if malformed > 0 { "partial" } else { "read" },
        "observedAt": observed_at,
        "source": "nginx-default-access-log",
        "items": items,
        "limit": LIMIT,
        "truncated": truncated,
        "malformedRecords": malformed,
    })
}

#[cfg(test)]
mod tests {
    use super::{LIMIT, TAIL_BYTES, observe};
    use std::fs;
    use std::path::PathBuf;

    fn scratch() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("xpanel-dsr-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn line(sec: u32, host: &str) -> String {
        format!(
            "{{\"time\":\"2026-12-17T10:{:02}:{:02}+02:00\",\"host\":\"{host}\",\"ip\":\"203.0.113.9\",\"method\":\"GET\",\"uri\":\"/x?secret=1\",\"status\":404,\"agent\":\"a\"}}\n",
            sec / 60,
            sec % 60
        )
    }

    #[test]
    fn reads_only_the_tail_newest_first_with_the_four_columns() {
        let dir = scratch();
        let path = dir.join("default.access.log");
        let mut log = "x".repeat(TAIL_BYTES as usize * 3);
        log.push('\n');
        for i in 0..150 {
            log.push_str(&line(i, &format!("h{i}.example.test")));
        }
        fs::write(&path, log).unwrap();
        let out = observe(&path, "2026-12-17T10:00:00.000Z");
        assert_eq!(out["state"], "read", "{out}");
        assert_eq!(out["truncated"], true);
        let items = out["items"].as_array().unwrap();
        assert_eq!(items.len(), LIMIT);
        assert_eq!(
            items[0],
            serde_json::json!({ "at": "2026-12-17T08:02:29.000Z", "host": "h149.example.test", "address": "203.0.113.9", "status": 404 })
        );
        assert!(!out.to_string().contains("secret"));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn bad_lines_make_it_partial_and_a_missing_or_linked_log_is_unavailable() {
        let dir = scratch();
        let path = dir.join("default.access.log");
        fs::write(
            &path,
            format!("{}not json\n{{\"time\":\"2026", line(1, "a.test")),
        )
        .unwrap();
        let out = observe(&path, "t");
        assert_eq!(out["state"], "partial");
        assert_eq!(out["malformedRecords"], 2);
        assert_eq!(out["items"].as_array().unwrap().len(), 1);
        assert_eq!(out["truncated"], false);

        let link = dir.join("link.log");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        for p in [link, dir.join("missing.log")] {
            let out = observe(&p, "t");
            assert_eq!(out["state"], "unavailable");
            assert_eq!(out["reason"], "default_log_unavailable");
        }
        fs::remove_dir_all(dir).unwrap();
    }
}
