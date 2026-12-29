//! Review source-only data and stage selected originals for the confined account Trash helper.
//! The caller selects from the inspected archive. No caller path is ever removed on the host.

use super::*;

const LIMIT: usize = 1000;
const CGI: &str = "public_html/cgi-bin";
const PHP: &str = "; cPanel-generated php ini directives, do not edit";
const BEGIN: &str = "# php -- BEGIN cPanel-generated handler, do not edit";
const END: &str = "# php -- END cPanel-generated handler, do not edit";

/// Keep unrelated rules byte for byte, including line endings. A partial or nested marker
/// is ambiguous and must leave the entire file alone.
fn without_handlers(bytes: &[u8]) -> Option<Vec<u8>> {
    let mut inside = false;
    let mut changed = false;
    let mut kept = Vec::new();
    for line in bytes.split_inclusive(|c| *c == b'\n') {
        match line.trim_ascii() {
            marker if marker == BEGIN.as_bytes() => {
                if inside {
                    return None;
                }
                inside = true;
            }
            marker if marker == END.as_bytes() => {
                if !inside {
                    return None;
                }
                inside = false;
                changed = true;
            }
            _ if !inside => kept.extend_from_slice(line),
            _ => {}
        }
    }
    (changed && !inside).then_some(kept)
}

fn source_folder(rel: &str) -> Option<&str> {
    let base = rel.split('/').next()?;
    // `.cphorde` stays: the mailboxes get their contacts from it once the home is here.
    matches!(base, ".cpanel" | ".softaculous" | ".cagefs" | ".trash").then_some(base)
}

impl ReadState {
    pub(super) fn clean(&mut self, kind: &str, target: &str, reason: &str) -> Option<&mut Value> {
        if let Some(i) = self
            .cleanup_index
            .get(&(kind.to_owned(), target.to_owned()))
        {
            return self.cleanup.get_mut(*i);
        }
        if self.cleanup.len() == LIMIT {
            self.warn_once(
                "cleanup-limit",
                "cleanup-limit",
                "the cleanup review limit was reached; other source items will be kept",
                None,
            );
            return None;
        }
        self.cleanup_index
            .insert((kind.to_owned(), target.to_owned()), self.cleanup.len());
        self.cleanup
            .push(json!({"kind":kind,"target":target,"reason":reason,"selected":true}));
        self.cleanup.last_mut()
    }

    pub(super) fn clean_record(&mut self, target: &str, reason: &str, zone: &str, index: usize) {
        if let Some(item) = self.clean("dns-record", target, reason) {
            if item["records"].is_null() {
                item["records"] = json!([]);
            }
            if let Some(records) = item["records"].as_array_mut() {
                records.push(json!({"zone":zone,"index":index}));
            }
        }
    }

    /// Keep the main site's addresses and normal mail hosts. The DNS importer rebinds those
    /// to the destination. Only a name server actually pointing at the old IP is redundant.
    pub(super) fn panel_records(&mut self, zones: &[Value]) {
        let ips = source_ips(self);
        for z in zones {
            let zone = z["zone"].as_str().unwrap_or_default();
            let records = z["records"].as_array().map_or(&[][..], Vec::as_slice);
            let host = |r: &Value| {
                let name = r["name"]
                    .as_str()
                    .unwrap_or_default()
                    .trim_end_matches('.')
                    .to_ascii_lowercase();
                if name == "@" || name == zone {
                    zone.to_owned()
                } else if name.ends_with(&format!(".{zone}")) {
                    name
                } else {
                    format!("{name}.{zone}")
                }
            };
            let nameservers: BTreeSet<_> = records
                .iter()
                .filter(|r| r["type"] == "NS")
                .filter_map(|r| r["content"].as_str())
                .map(|v| v.trim_end_matches('.').to_ascii_lowercase())
                .collect();
            let obsolete: BTreeSet<_> = records
                .iter()
                .filter(|r| {
                    r["type"] == "A"
                        && r["content"]
                            .as_str()
                            .is_some_and(|c| ips.iter().any(|ip| ip == c))
                })
                .map(&host)
                .filter(|h| h != zone && nameservers.contains(h))
                .collect();
            for (index, r) in records.iter().enumerate() {
                let name = host(r);
                let label = name.strip_suffix(&format!(".{zone}")).unwrap_or_default();
                let kind = r["type"].as_str().unwrap_or_default();
                let target = r["content"]
                    .as_str()
                    .unwrap_or_default()
                    .trim_end_matches('.')
                    .to_ascii_lowercase();
                let reason = match (label, kind) {
                    (
                        "cpanel" | "whm" | "webmail" | "webdisk" | "cpcalendars" | "cpcontacts"
                        | "autodiscover" | "autoconfig",
                        "A" | "AAAA" | "CNAME",
                    ) => "cPanel service address",
                    ("_cpanel-dcv" | "_cpanel-dcv-test-record", "TXT") => {
                        "cPanel domain validation"
                    }
                    (_, "A") if obsolete.contains(&name) => "old name server address",
                    (_, "NS") if obsolete.contains(&target) => "name server on the source address",
                    _ => continue,
                };
                let label = if kind == "NS" {
                    format!("{name} NS {target}")
                } else {
                    format!("{name} {kind}")
                };
                self.clean_record(&label, reason, zone, index);
            }
        }
    }

    pub(super) fn panel_home(
        &mut self,
        e: &HomeEntry<'_>,
        body: &mut impl Read,
        sink: Option<&mut Sink>,
    ) -> Result<Option<Vec<u8>>> {
        let rel = e.rel;
        if let Some(base) = source_folder(rel) {
            self.clean("file", base, "source panel directory");
            return Ok(None);
        }
        if e.kind == Kind::Dir && rel == CGI {
            self.cgi_dir = true;
        }
        if rel.starts_with("public_html/cgi-bin/") {
            self.cgi_used = true;
        }
        let name = rel.rsplit('/').next().unwrap_or(rel);
        if e.kind != Kind::File || e.size > HTACCESS_CAP || !matches!(name, ".htaccess" | "php.ini")
        {
            return Ok(None);
        }
        let raw = read_capped(body, HTACCESS_CAP)?.unwrap_or_default();
        if name == ".htaccess" {
            if let Some(kept) = without_handlers(&raw) {
                self.clean("htaccess-block", rel, "cPanel PHP handler");
                // An in-place read takes the review's default: every item selected.
                if self.recorder.is_some() {
                    return Ok(Some(kept));
                }
                if let Some(sink) = sink
                    && sink.cleanup.blocks.contains(rel)
                {
                    sink.save_original(&format!("files/{rel}"), &raw)?;
                    return Ok(Some(kept));
                }
            }
        // cPanel writes the same settings to the `.user.ini` beside it, which PHP reads here.
        } else if raw
            .split(|b| *b == b'\n')
            .any(|line| line.trim_ascii() == PHP.as_bytes())
        {
            self.clean("file", rel, "cPanel MultiPHP settings");
        }
        Ok(Some(raw))
    }
}

#[derive(Default, Clone)]
pub(super) struct Selection {
    files: BTreeSet<String>,
    blocks: BTreeSet<String>,
    dns: BTreeSet<String>,
    pub(super) delta: bool,
}

impl Selection {
    pub(super) fn parse(items: &[Value], delta: bool) -> Result<Self> {
        let mut out = Self {
            delta,
            ..Self::default()
        };
        for item in items {
            let Some(target) = item["target"].as_str() else {
                return Err(invalid("invalid cleanup selection"));
            };
            let set = match item["kind"].as_str() {
                Some("file") => &mut out.files,
                Some("htaccess-block") => &mut out.blocks,
                Some("dns-record") if !delta => &mut out.dns,
                _ => return Err(invalid("invalid cleanup selection")),
            };
            if target.is_empty() || has_control(target) || !set.insert(target.to_owned()) {
                return Err(invalid("invalid cleanup selection"));
            }
        }
        Ok(out)
    }

    pub(super) fn empty(&self) -> bool {
        self.files.is_empty() && self.blocks.is_empty() && self.dns.is_empty()
    }

    /// The selected file or folder that `path` is or lies in.
    pub(super) fn item_of<'a>(&self, path: &'a str) -> Option<&'a str> {
        let mut current = path;
        loop {
            if self.files.contains(current) {
                return Some(current);
            }
            current = current.rsplit_once('/')?.0;
        }
    }
}

/// Item `id` of an account's trash, below its home.
pub(super) fn trash_item(id: &str) -> String {
    format!(".trash/{id}.item")
}

/// Whether item `id` lies in the trash of the account at `home`: a person may have emptied the
/// trash or taken the item back.
pub(super) fn in_trash(home: &Path, id: &str) -> bool {
    let found = |path: String| home.join(path).symlink_metadata();
    found(trash_item(id)).is_ok_and(|m| m.is_dir())
        && found(format!(".trash/{id}.meta")).is_ok_and(|m| m.is_file())
}

impl Sink {
    fn ensure_trash(&mut self) -> Result<&str> {
        if self.trash.is_none() {
            let name = format!(".xpanel-import-{}", uuid::Uuid::new_v4().simple());
            let mut h = tar::Header::new_gnu();
            h.set_mode(0o700);
            h.set_size(0);
            h.set_mtime(0);
            h.set_entry_type(EntryType::Directory);
            self.home
                .append_data(&mut h, format!("{name}/"), std::io::empty())
                .map_err(io_err)?;
            self.trash = Some(name);
        }
        Ok(self.trash.as_deref().expect("created trash folder"))
    }

    fn save_original(&mut self, rel: &str, bytes: &[u8]) -> Result<()> {
        let path = format!("{}/{rel}", self.ensure_trash()?);
        let mut h = tar::Header::new_gnu();
        h.set_mode(0o600);
        h.set_size(bytes.len() as u64);
        h.set_mtime(0);
        h.set_entry_type(EntryType::Regular);
        self.home
            .append_data(&mut h, names::on_disk(&path), bytes)
            .map_err(io_err)
    }

    /// Never restore a foreign panel's files directly over xPanel Trash metadata.
    pub(super) fn destination(&mut self, s: &ReadState, rel: &str) -> Result<String> {
        if self.cleanup.item_of(rel).is_some_and(|item| {
            !self.cleanup.delta
                || source_folder(rel).is_some()
                || s.cleanup_index
                    .contains_key(&("file".to_owned(), item.to_owned()))
                || rel == CGI
        }) {
            return Ok(format!("{}/files/{rel}", self.ensure_trash()?));
        }
        if rel == ".trash" || rel.starts_with(".trash/") {
            return Ok(format!("{}{}", self.old_trash, &rel[".trash".len()..]));
        }
        Ok(maildir_on_disk(rel))
    }

    /// Match every selected target against the same archive before extracting any files.
    /// A sync can contain only a subset of the original files and never applies DNS changes.
    pub(super) fn finish_cleanup(&mut self, plan: &Value) -> Result<()> {
        if self.cleanup.empty() || self.cleanup.delta {
            return Ok(());
        }
        let mut remaining = self.cleanup.clone();
        let mut dns = Vec::new();
        for row in plan["cleanup"].as_array().into_iter().flatten() {
            let target = row["target"].as_str().unwrap_or_default();
            match row["kind"].as_str() {
                Some("file") => {
                    remaining.files.remove(target);
                }
                Some("htaccess-block") => {
                    remaining.blocks.remove(target);
                }
                Some("dns-record") if remaining.dns.remove(target) => {
                    for key in row["records"].as_array().into_iter().flatten() {
                        let record = plan["dnsZones"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .find(|z| z["zone"] == key["zone"])
                            .and_then(|z| z["records"].get(key["index"].as_u64()? as usize))
                            .ok_or_else(|| invalid("invalid cleanup selection"))?;
                        dns.push(json!({"zone":key["zone"],"record":record}));
                    }
                }
                _ => {}
            }
        }
        if !remaining.empty() {
            return Err(invalid("invalid cleanup selection"));
        }
        if !dns.is_empty() {
            self.save_original(
                "dns.json",
                &serde_json::to_vec_pretty(&dns)
                    .map_err(|_| invalid("invalid cleanup selection"))?,
            )?;
        }
        Ok(())
    }
}
