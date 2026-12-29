//! An SSH fetch is reviewed against a fresh host inventory before entering the archive queue.
//! The client selects accounts, never a command, a path, a method or a worker count.

use super::{fetch_users, invalid, only_keys, server_move, target_username, unchanged};
use crate::transfer_preflight::gib;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use xpanel_core::validation::{
    assert_db_name_owned, is_cpanel_user, is_host_key_fingerprint, is_source_host,
    validate_domain_name, validate_username,
};
use xpanel_core::{ErrorCode, Result};
use xpanel_state::validate::panel_config_revision;

const RESERVE: u64 = 256 << 20;
/// What an account keeps in memory while nobody visits its sites: its own PHP service, and its part
/// of the web and name servers.
const ACCOUNT_MEMORY: u64 = 18 << 20;
/// The memory that stays free for the services here.
const MEMORY_RESERVE: u64 = 128 << 20;
/// What an account of unknown size is counted as. Its copy still stops before the disk is full.
const UNKNOWN_BYTES: u64 = 50 << 30;

/// Whether the agent can send an account of `panel` as it lies on the source disk, with no
/// backup packed there first: such an account needs no room on the source and can be synced.
pub(super) fn streams(panel: &Value) -> bool {
    ["plesk", "hestia", "cyberpanel", "aapanel", "linux"]
        .iter()
        .any(|p| *panel == *p)
}

pub(super) const PLAN_CHANGED: &str = "the transfer plan changed; review it again";

/// The host and the SSH port of a source, as the records keep them.
pub(super) fn address(body: &Value) -> Result<(String, u64)> {
    let host = body["host"]
        .as_str()
        .map(|h| h.trim().to_ascii_lowercase())
        .filter(|h| is_source_host(h))
        .ok_or_else(|| invalid("the source host must be a DNS name or an IPv4 address"))?;
    let port = body["port"]
        .as_u64()
        .filter(|p| (1..=65535).contains(p))
        .ok_or_else(|| invalid("the SSH port must be 1 to 65535"))?;
    Ok((host, port))
}

pub(crate) fn endpoint(body: &Value) -> Result<Value> {
    let (host, port) = address(body)?;
    let fingerprint = body["hostKeyFingerprint"]
        .as_str()
        .map(str::trim)
        .filter(|f| is_host_key_fingerprint(f))
        .ok_or_else(|| invalid("a confirmed SHA256 host key fingerprint is required"))?;
    Ok(json!({"host":host,"port":port,"hostKeyFingerprint":fingerprint}))
}

pub(crate) struct Selection {
    pub endpoint: Value,
    users: Vec<String>,
    pub target: Option<String>,
    sites: Option<Value>,
    /// How each account is imported once it was read; without it they wait for a review.
    import: Option<Value>,
}

impl Selection {
    pub fn parse(body: &Value) -> Result<Self> {
        only_keys(
            body,
            &[
                "host",
                "port",
                "hostKeyFingerprint",
                "cpanelUser",
                "cpanelUsers",
                "targetUsername",
                "sites",
                "reviewDigest",
                "importWith",
            ],
        )?;
        let users = fetch_users(body)?
            .iter()
            .map(|u| {
                u.as_str()
                    .filter(|s| is_cpanel_user(s))
                    .map(str::to_owned)
                    .ok_or_else(|| invalid(super::SOURCE_ACCOUNT_INVALID))
            })
            .collect::<Result<Vec<_>>>()?;
        let sites = body.get("sites").cloned();
        if let Some(sites) = &sites
            && !sites
                .as_object()
                .is_some_and(|s| !s.is_empty() && s.keys().all(|u| users.contains(u)))
        {
            return Err(invalid("choose one domain for each selected site"));
        }
        Ok(Self {
            endpoint: endpoint(body)?,
            users,
            target: target_username(body)?,
            sites,
            import: server_move::import_with(body)?,
        })
    }

    /// Takes out the accounts that need no move or cannot be moved, and names them. A fetch for a
    /// review takes every account it was asked for.
    fn leave_out(&mut self, rows: &[Value]) -> Vec<Value> {
        let mut skipped = Vec::new();
        if self.import.is_some() {
            self.users.retain(|user| {
                let row = rows.iter().find(|r| r["user"] == user.as_str());
                let standing = row.map_or(&Value::Null, |r| &r["standing"]);
                let state = standing["state"].as_str().unwrap_or_default();
                let left = matches!(state, "moved" | "moving" | "taken");
                if left {
                    skipped.push(
                        json!({ "user": user, "state": state, "reason": standing["reason"] }),
                    );
                }
                !left
            });
        }
        skipped
    }
}

/// The databases that come with an account of a server without a panel, and their size.
fn own_databases(row: &Value) -> (Vec<&Value>, Option<u64>) {
    let all = row["databases"].as_array().map_or(&[][..], Vec::as_slice);
    let size = all.iter().map(|db| db["bytes"].as_u64()).sum();
    (all.iter().map(|db| &db["name"]).collect(), size)
}

fn too_large(about: &str, limit: u64) -> String {
    let limit = gib(limit);
    format!(
        "{about} exceeds {limit}, the most an import takes: make it smaller on the source or leave it out"
    )
}

fn no_backup(about: &str) -> String {
    format!(
        "the source panel can make no backup of {about}: raise its backup limit there or lift its suspension, or upload a backup made elsewhere"
    )
}

/// Why the account in `row` cannot be moved as it is, whatever the others do.
fn cannot_come(source: &Value, row: &Value, choice: Option<&Value>, limit: u64) -> Option<String> {
    let user = row["user"].as_str().unwrap_or_default();
    let plain = source["panel"] == "linux";
    if plain && row["sourceAccount"].is_null() && choice.is_none() {
        return Some(
            "no web server of the source serves this folder: fetch it alone and choose its domain"
                .to_owned(),
        );
    }
    // These two panels keep users without any domain, as their administrator may be one.
    let named = row["domain"].is_string() || row["domains"][0].is_string();
    if !named && matches!(source["panel"].as_str(), Some("hestia" | "directadmin")) {
        return Some(format!(
            "{user} has no domain at the source, and an account here needs one: nothing of it is moved. Give it a domain there to bring its files, databases and tasks along"
        ));
    }
    let databases = if plain && choice.is_none() {
        own_databases(row).1
    } else {
        Some(0)
    };
    let bytes = row["diskBytes"].as_u64().zip(databases);
    if bytes.is_some_and(|(files, databases)| files.saturating_add(databases) > limit) {
        return Some(too_large(user, limit));
    }
    let own_backup = !plain && source["panel"] != "cpanel" && !streams(&source["panel"]);
    (own_backup && row["exportable"] != true).then(|| no_backup(user))
}

/// A plain site contributes only explicitly selected schemas from the live inventory.
fn site_selection(row: &Value, user: &str, choice: &Value) -> Result<(Value, Option<u64>)> {
    only_keys(choice, &["domain", "databases"])?;
    validate_username(user)?;
    let domain = validate_domain_name(choice["domain"].as_str().unwrap_or_default())?;
    let databases = choice["databases"]
        .as_array()
        .filter(|dbs| dbs.len() <= 100)
        .ok_or_else(|| invalid("the source database selection is invalid"))?;
    let mut names = BTreeSet::new();
    let mut total = Some(0u64);
    for db in databases {
        let name = db
            .as_str()
            .filter(|s| names.insert(*s) && assert_db_name_owned(user, s).is_ok())
            .ok_or_else(|| invalid("the source database selection is invalid"))?;
        let found = row["databases"]
            .as_array()
            .and_then(|dbs| dbs.iter().find(|d| d["name"] == name))
            .ok_or_else(|| invalid("the source database selection is invalid"))?;
        total = total
            .zip(found["bytes"].as_u64())
            .map(|(a, b)| a.saturating_add(b));
    }
    let uid = row["uid"]
        .as_u64()
        .filter(|n| (1000..65534).contains(n))
        .ok_or_else(|| invalid("the source site owner is invalid"))?;
    Ok((json!({"uid":uid,"domain":domain,"databases":names}), total))
}

pub(crate) struct Review {
    pub view: Value,
    pub queue: Value,
    pub workers: usize,
    /// What each blocking check found and what to do about it.
    checks: Vec<String>,
}

impl Review {
    pub fn confirm(&self, digest: &Value) -> Result<()> {
        if self.view["digest"] != *digest {
            return Err(unchanged(ErrorCode::Conflict, PLAN_CHANGED));
        }
        if !self.checks.is_empty() {
            let checks = self.checks.join("; ");
            return Err(unchanged(
                ErrorCode::PreconditionFailed,
                format!("these transfer checks do not allow the fetch yet: {checks}"),
            ));
        }
        Ok(())
    }
}

pub(crate) fn review(mut selection: Selection, inventory: &Value) -> Result<Review> {
    let bad = || {
        unchanged(
            ErrorCode::PreconditionFailed,
            "the source inventory is incomplete",
        )
    };
    let source = &inventory["source"];
    let rows = inventory["accounts"].as_array().ok_or_else(bad)?;
    let mut skipped = selection.leave_out(rows);
    let tools = source["tools"].as_array().ok_or_else(bad)?;
    let has = |tool: &str| tools.iter().any(|name| name == tool);
    let plain = source["panel"] == "linux";
    let own_backup = ["directadmin", "plesk", "hestia", "cyberpanel", "aapanel"]
        .iter()
        .any(|p| source["panel"] == *p);
    if !plain && !own_backup && source["panel"] != "cpanel" {
        return Err(unchanged(
            ErrorCode::PreconditionFailed,
            "use an account archive or a linked server for this panel",
        ));
    }
    // The code of each blocking check with the accounts it is about.
    let mut blocking: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    let mut warnings = BTreeSet::new();
    let mut domains = BTreeSet::new();
    let mut entries = Vec::new();
    let mut total = 0u64;
    let mut largest = 0u64;
    let limit = source["importLimit"]
        .as_u64()
        .filter(|n| *n > 0)
        .ok_or_else(bad)?;
    let free = source["freeBytes"].as_u64().unwrap_or_default();
    if free < RESERVE {
        blocking.entry("sourceSpace").or_default();
    }
    let mut needed_tools = vec!["tar", "gzip", "sha256sum", "nice", "ionice"];
    needed_tools.extend(match (plain, own_backup) {
        (true, _) if selection.sites.is_some() => &["runuser"][..],
        (true, _) => &[],
        (_, true) => &["account-backup"],
        _ => &["pkgacct", "whmapi1"],
    });
    needed_tools.retain(|t| !has(t));
    if let Some(tool) = needed_tools.iter_mut().find(|t| **t == "account-backup") {
        *tool = match source["panel"].as_str() {
            Some("hestia") => "v-backup-user",
            Some(panel) => panel,
            None => return Err(bad()),
        };
    }
    if !needed_tools.is_empty() {
        blocking.insert("tools", needed_tools);
    }
    let mut largest_export = 0;
    let mut largest_packed = 0;
    for user in &selection.users {
        let row = rows
            .iter()
            .find(|r| r["user"] == user.as_str())
            .ok_or_else(|| {
                unchanged(
                    ErrorCode::PreconditionFailed,
                    "a selected account is absent from the source",
                )
            })?;
        let mut job = selection.endpoint.clone();
        job["cpanelUser"] = json!(user);
        let mut bytes = row["diskBytes"].as_u64().filter(|n| plain || *n > 0);
        let mut domain = row["domain"].clone();
        let mut export_bytes = 0;
        let mut databases = Value::Null;
        let choice = selection.sites.as_ref().and_then(|s| s.get(user.as_str()));
        // A move of a whole server leaves out the account that cannot come and takes the others.
        if selection.import.is_some()
            && let Some(reason) = cannot_come(source, row, choice, limit)
        {
            skipped.push(json!({ "user": user, "state": "refused", "reason": reason }));
            continue;
        }
        // A folder no web server is seen to serve has no domain there: the operator gives it.
        if choice.is_some() != (plain && row["sourceAccount"].is_null()) {
            return Err(invalid("choose one domain for each selected site"));
        }
        let method = if let Some(choice) = choice {
            let (site, db_bytes) = site_selection(row, user, choice)?;
            if !domains.insert(site["domain"].to_string()) {
                return Err(invalid("choose a different domain for each site"));
            }
            if site["databases"] != json!([]) && !has("mariadb-dump") && !has("mysqldump") {
                blocking.entry("dump").or_default();
            }
            if source["databasesRead"] != true {
                warnings.insert("databases");
            }
            if bytes.is_none() && db_bytes.is_some_and(|size| size > limit) {
                // An unreadable site directory cannot hide an oversized dump.
                blocking.entry("limit").or_default().push(user);
            }
            if let Some(size) = db_bytes {
                export_bytes = size.saturating_mul(2);
            } else {
                // Plain SQL dumps occupy the source before compression. The
                // destination archive cap cannot bound that temporary data.
                blocking.entry("databaseSize").or_default().push(user);
            }
            bytes = bytes.zip(db_bytes).map(|(a, b)| a.saturating_add(b));
            domain = site["domain"].clone();
            databases = site["databases"].clone();
            job["site"] = site;
            "site"
        } else if plain {
            job["panel"] = source["panel"].clone();
            job["sourceAccount"] = row["sourceAccount"].clone();
            let (names, db_bytes) = own_databases(row);
            if !names.is_empty() && !has("mariadb-dump") && !has("mysqldump") {
                blocking.entry("dump").or_default();
            }
            if source["databasesRead"] != true {
                blocking.entry("databaseList").or_default();
            }
            // Only the packed dumps are staged on the source.
            export_bytes = db_bytes.unwrap_or_default();
            bytes = bytes.zip(db_bytes).map(|(a, b)| a.saturating_add(b));
            databases = json!(names);
            "panelStream"
        } else if own_backup {
            job["panel"] = source["panel"].clone();
            job["sourceAccount"] = row["sourceAccount"].clone();
            // The backups of these panels leave much of an account behind (`BACKUP_PANELS` of the
            // agent names what), so the server sends it as it lies there: only the settings and
            // the database dumps are staged on the source.
            if streams(&source["panel"]) {
                "panelStream"
            } else {
                if row["exportable"] != true {
                    blocking.entry("panelBackup").or_default().push(user);
                }
                // The panel gathers the account first and packs it afterwards.
                export_bytes = bytes.unwrap_or_default().saturating_mul(2);
                "panel"
            }
        } else {
            "tar"
        };
        if bytes.is_none() {
            warnings.insert("size");
        }
        if bytes.is_some_and(|size| size > limit) {
            blocking.entry("limit").or_default().push(user);
        }
        if row["suspended"] == true {
            warnings.insert("suspended");
        }
        if method == "tar" {
            warnings.insert("metadata");
            // The settings and dumps are not measured: at most the account, twice while packed.
            largest_packed = largest_packed.max(bytes.unwrap_or_default().saturating_mul(2));
        }
        // A missing measurement stays null in the review.
        let size = bytes.unwrap_or(limit.min(UNKNOWN_BYTES));
        total = total.saturating_add(size);
        largest = largest.max(bytes.unwrap_or_default());
        largest_export = largest_export.max(export_bytes);
        job["method"] = json!(method);
        let entry = json!({"user": user, "domain": domain, "diskBytes": bytes, "method":method, "databases": databases, "suspended": row["suspended"], "sourceAccount": row["sourceAccount"]});
        entries.push((entry, job));
    }
    if largest_export > free.saturating_sub(RESERVE) {
        blocking.entry("sourceSpace").or_default();
    }
    // Never run two unknown exports together.
    let workers = if entries.len() > 1
        && source["workers"] == 2
        && !warnings.contains("size")
        && largest_export.max(largest_packed).saturating_mul(2) <= free.saturating_sub(RESERVE)
    {
        2
    } else {
        1
    };
    // Every archive waits here for its import and goes when the account is in place, so archives
    // and homes hold each account once. The account being restored is here again as the copy its
    // home is unpacked from and, on the same disk, as the home itself; what an unknown size is
    // counted as has room for that.
    let own_disk = source.get("homeFreeBytes");
    let accounts_once = total.saturating_add(total / 10).saturating_add(RESERVE);
    let restored_at_once = if selection.import.is_some() {
        workers
    } else {
        1
    };
    let copies = restored_at_once as u64 * if own_disk.is_some() { 1 } else { 2 };
    let required = accounts_once.saturating_add(largest.saturating_mul(copies));
    if own_disk.is_some_and(|free| free.as_u64().is_none_or(|n| n < accounts_once)) {
        blocking.entry("homeSpace").or_default();
    }
    if source["stagingFreeBytes"]
        .as_u64()
        .is_none_or(|n| n < required)
    {
        blocking.entry("stagingSpace").or_default();
    }
    // An account that is only fetched runs nothing here yet.
    let memory = entries.len() as u64 * ACCOUNT_MEMORY + MEMORY_RESERVE;
    let memory_free = &source["memoryFreeBytes"];
    if selection.import.is_some() && memory_free.as_u64().is_some_and(|n| n < memory) {
        blocking.entry("memory").or_default();
    }
    let checks = blocking
        .iter()
        .map(|(code, about)| {
            let about = about.join(", ");
            let space = |needed: u64, free: &Value| {
                let free = free
                    .as_u64()
                    .map_or_else(|| "an unknown amount".to_owned(), gib);
                (gib(needed), free)
            };
            match *code {
                "sourceSpace" => {
                    let needed = largest_export.saturating_add(RESERVE);
                    let (needed, free) = space(needed, &source["freeBytes"]);
                    format!("the source needs {needed} of free space for its export and has {free}: free some there, or upload a backup made elsewhere")
                }
                "stagingSpace" => {
                    let (needed, free) = space(required, &source["stagingFreeBytes"]);
                    format!("this server needs {needed} of free space for the archives and has {free}: free some or choose fewer accounts")
                }
                "homeSpace" => {
                    let (needed, free) = space(accounts_once, &source["homeFreeBytes"]);
                    format!("the disk of the home folders here needs {needed} of free space and has {free}: free some or choose fewer accounts")
                }
                "memory" => {
                    let (needed, free) = (memory >> 20, memory_free.as_u64().unwrap_or(0) >> 20);
                    format!("the PHP services of the chosen accounts need {needed} MiB of free memory here and this server has {free} MiB: add memory or choose fewer accounts")
                }
                "limit" => too_large(&about, limit),
                "panelBackup" => no_backup(&about),
                "tools" => format!("the source lacks {about}: install what is missing there"),
                "databaseList" => "the database server of the source refused the list of its databases: let root sign in to it there without a password".to_owned(),
                "dump" => "the source has no tool that dumps databases: install mariadb-dump there or leave the databases out".to_owned(),
                _ => format!("the size of a selected database of {about} is not known: check it on the source or leave that database out"),
            }
        })
        .collect();
    let blocking: Vec<&str> = blocking.into_keys().collect();
    entries.sort_by(|(a, _), (b, _)| {
        let order = |v: &Value| v["diskBytes"].as_u64().unwrap_or(u64::MAX);
        order(a)
            .cmp(&order(b))
            .then_with(|| a["user"].as_str().cmp(&b["user"].as_str()))
    });
    let (accounts, sources): (Vec<_>, Vec<_>) = entries.into_iter().unzip();
    let domains: Vec<_> = accounts.iter().map(|a| a["domain"].clone()).collect();
    let queue = json!({"sources":sources,"domains":domains,"parallelism":workers,"targetUsername":selection.target,"importWith":selection.import});
    // Sizes and free space vary between probes, as a site in use writes all the time, and with them
    // the order and the number at once. The checks above measure them each time, and what a check
    // finds is part of the approval.
    let chosen: BTreeMap<_, _> = accounts
        .iter()
        .zip(&sources)
        .map(|(a, job)| {
            let name = a["user"].as_str().unwrap_or_default();
            (
                name,
                json!([a["domain"], a["databases"], a["suspended"], job]),
            )
        })
        .collect();
    let digest = panel_config_revision(
        "ssh-transfer-plan",
        &json!({
            "panel":source["panel"],"os":source["os"],"accounts":chosen,"targetUsername":selection.target,
            "blocking":blocking,"warnings":warnings,"importLimit":limit,"importWith":selection.import
        }),
    );
    let view = json!({"source": source, "accounts":accounts, "targetUsername":selection.target, "parallelism":workers,
        "skipped":skipped,"stagingRequiredBytes":required,"blocking":blocking,"warnings":warnings,"digest":digest,"stateChanged":false});
    Ok(Review {
        view,
        queue,
        workers,
        checks,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request() -> Value {
        json!({"host":"source.example.test","port":22,"hostKeyFingerprint":format!("SHA256:{}", "a".repeat(43)), "cpanelUsers":["dave","bob"]})
    }

    fn inventory() -> Value {
        json!({"source":{"panel":"cpanel","os":"Linux","freeBytes":10_000_000_000u64, "stagingFreeBytes":20_000_000_000u64,
            "importLimit":50_000_000_000u64, "workers":2, "tools":["pkgacct","whmapi1","tar","gzip","nice","ionice","sha256sum"]},
            "accounts":[{"user":"bob","domain":"bob.test","diskBytes":1000},{"user":"dave","domain":"dave.test","diskBytes":2000}]})
    }

    #[test]
    fn two_known_cpanel_accounts_run_together_while_the_source_has_the_space() {
        let mut inventory = inventory();
        let plan = |i: &Value| review(Selection::parse(&request()).unwrap(), i).unwrap();
        let small = plan(&inventory);
        assert_eq!(small.workers, 2);
        assert_eq!(small.view["accounts"][0]["user"], "bob");
        assert_eq!(small.queue["sources"][0]["method"], "tar");
        inventory["accounts"][1]["diskBytes"] = json!(3_000_000_000u64);
        assert_eq!(plan(&inventory).workers, 1);
    }

    #[test]
    fn a_site_that_writes_after_its_review_is_fetched_until_a_check_finds_something() {
        let mut inventory = inventory();
        let plan = |i: &Value| review(Selection::parse(&request()).unwrap(), i).unwrap();
        let reviewed = plan(&inventory).view["digest"].clone();
        // The larger account is now the smaller one, which also turns their order.
        inventory["accounts"][0]["diskBytes"] = json!(3_000_000_000u64);
        let grown = plan(&inventory);
        assert_eq!(grown.view["accounts"][0]["user"], "dave");
        assert!(grown.confirm(&reviewed).is_ok());
        let refused = |inventory: &Value| {
            let changed = plan(inventory).confirm(&reviewed).unwrap_err();
            assert_eq!(changed.status(), 409);
        };
        let mut other = inventory.clone();
        other["accounts"][0]["domain"] = json!("other.test");
        refused(&other);
        inventory["source"]["stagingFreeBytes"] = json!(3_000_000_000u64);
        assert_eq!(plan(&inventory).view["blocking"], json!(["stagingSpace"]));
        refused(&inventory);
    }

    #[test]
    fn every_unknown_account_counts_towards_staging_and_keeps_its_size_unknown() {
        let mut inventory = inventory();
        let plan = |i: &Value| review(Selection::parse(&request()).unwrap(), i).unwrap();
        let limit = 1u64 << 30;
        inventory["source"]["importLimit"] = json!(limit);
        inventory["accounts"][1]["diskBytes"] = Value::Null;
        let required = limit + 1000 + (limit + 1000) / 10 + 2 * 1000 + RESERVE;
        inventory["source"]["stagingFreeBytes"] = json!(required - 1);
        let short = plan(&inventory);
        assert_eq!(short.view["stagingRequiredBytes"], required);
        assert_eq!(short.view["blocking"], json!(["stagingSpace"]));
        assert!(short.confirm(&short.view["digest"]).is_err());
        inventory["source"]["stagingFreeBytes"] = json!(required);
        let fits = plan(&inventory);
        assert_eq!(fits.view["accounts"][1]["diskBytes"], Value::Null);
        assert_eq!(fits.view["accounts"][1]["method"], "tar");
        assert_eq!(fits.workers, 1);
        assert!(fits.confirm(&fits.view["digest"]).is_ok());
        inventory["accounts"][0]["diskBytes"] = json!(0);
        let both = plan(&inventory);
        assert_eq!(
            both.view["stagingRequiredBytes"],
            limit * 2 + limit * 2 / 10 + RESERVE
        );
        assert_eq!(both.view["blocking"], json!(["stagingSpace"]));
        assert_eq!(both.view["accounts"][0]["diskBytes"], Value::Null);
        inventory["accounts"][0]["diskBytes"] = json!(1000);
        inventory["source"]["importLimit"] = json!(limit / 2);
        let changed = plan(&inventory);
        assert_eq!(changed.view["blocking"], json!([]));
        assert!(changed.confirm(&fits.view["digest"]).is_err());
    }

    #[test]
    fn a_batch_needs_the_room_its_archives_homes_and_the_running_restore_hold_together() {
        let mut inventory = inventory();
        let gb = 1_000_000_000u64;
        inventory["accounts"][0]["diskBytes"] = json!(gb);
        inventory["accounts"][1]["diskBytes"] = json!(4 * gb);
        let mut plan = |archives: u64, homes: Option<Value>| {
            inventory["source"]["stagingFreeBytes"] = json!(archives);
            if let Some(homes) = homes {
                inventory["source"]["homeFreeBytes"] = homes;
            }
            let plan = review(Selection::parse(&request()).unwrap(), &inventory).unwrap();
            plan.view["blocking"].clone()
        };
        let once = 5 * gb + gb / 2 + RESERVE;
        // One disk: the larger account is there as its archive, its unpacked copy and its home.
        assert_eq!(plan(once + 8 * gb, None), json!([]));
        assert_eq!(plan(once + 8 * gb - 1, None), json!(["stagingSpace"]));
        // Homes on a disk of their own are measured there.
        assert_eq!(plan(once + 4 * gb, Some(json!(once))), json!([]));
        assert_eq!(
            plan(once + 4 * gb - 1, Some(json!(once - 1))),
            json!(["homeSpace", "stagingSpace"])
        );
        assert_eq!(plan(once + 4 * gb, Some(Value::Null)), json!(["homeSpace"]));
    }

    #[test]
    fn a_move_needs_the_memory_its_accounts_keep_and_a_fetch_alone_needs_none() {
        let mut inventory = inventory();
        let mut request = request();
        let mut plan = |request: &Value, free: u64| {
            inventory["source"]["memoryFreeBytes"] = json!(free);
            let plan = review(Selection::parse(request).unwrap(), &inventory).unwrap();
            plan.view["blocking"].clone()
        };
        let needed = 2 * ACCOUNT_MEMORY + MEMORY_RESERVE;
        assert_eq!(plan(&request, 0), json!([]));
        request["importWith"] = json!({ "planFromSource": true });
        assert_eq!(plan(&request, needed), json!([]));
        assert_eq!(plan(&request, needed - 1), json!(["memory"]));
    }

    #[test]
    fn a_refused_fetch_names_each_check_with_its_numbers_in_both_languages() {
        use xpanel_core::i18n::{Locale, translator};
        let told = |request: &Value, inventory: &Value| {
            let plan = review(Selection::parse(request).unwrap(), inventory).unwrap();
            let refused = plan.confirm(&plan.view["digest"]).unwrap_err();
            assert_eq!(refused.status(), 412);
            let arabic = translator(Locale::Ar)
                .translation(&refused.message)
                .unwrap();
            for word in [" the ", " free", "install", " make "] {
                assert!(!arabic.contains(word), "{arabic}");
            }
            refused.message
        };

        // An account of unknown size on a small server is counted as 50 GiB.
        let mut one = request();
        one["cpanelUsers"] = json!(["bob"]);
        let mut unknown = inventory();
        unknown["accounts"][0]["diskBytes"] = Value::Null;
        unknown["source"]["importLimit"] = json!(1u64 << 40);
        assert_eq!(
            told(&one, &unknown),
            "these transfer checks do not allow the fetch yet: this server needs 55.2 GiB of free \
             space for the archives and has 18.6 GiB: free some or choose fewer accounts"
        );

        let mut full = inventory();
        full["source"]["memoryFreeBytes"] = json!(100u64 << 20);
        let mut move_one = one.clone();
        move_one["importWith"] = json!({ "planFromSource": true });
        assert!(told(&move_one, &full).contains(
            "need 146 MiB of free memory here and this server has 100 MiB: add memory or choose"
        ));

        let mut many = inventory();
        many["source"]["tools"] = json!(["tar", "gzip", "nice", "ionice", "whmapi1"]);
        many["source"]["freeBytes"] = Value::Null;
        many["source"]["homeFreeBytes"] = json!(0);
        many["source"]["importLimit"] = json!(1500);
        let all = told(&request(), &many);
        for part in [
            "the disk of the home folders here needs 0.3 GiB of free space and has 0.0 GiB: ",
            "dave exceeds 0.0 GiB, the most an import takes: ",
            "the source needs 0.2 GiB of free space for its export and has an unknown amount: ",
            "the source lacks sha256sum, pkgacct: ",
        ] {
            assert!(all.contains(part), "{all}");
        }

        let mut panel = inventory();
        panel["source"]["panel"] = json!("hestia");
        panel["accounts"][0]["sourceAccount"] = json!("bob");
        assert!(told(&one, &panel).contains("the source lacks v-backup-user: "));
        panel["source"]["panel"] = json!("directadmin");
        assert!(told(&one, &panel).contains("the source panel can make no backup of bob: "));

        let mut plain = inventory();
        plain["source"]["panel"] = json!("linux");
        plain["accounts"][0]["uid"] = json!(1002);
        plain["accounts"][0]["databases"] = json!([{"name":"bob_shop","bytes":null}]);
        one["sites"] = json!({"bob":{"domain":"shop.example.test","databases":["bob_shop"]}});
        let site = told(&one, &plain);
        assert!(
            site.contains("the size of a selected database of bob is not known: "),
            "{site}"
        );
        assert!(
            site.contains("the source has no tool that dumps databases: "),
            "{site}"
        );
    }

    #[test]
    fn only_a_selected_database_without_a_size_blocks_a_plain_site() {
        let mut request = request();
        request["cpanelUsers"] = json!(["bob"]);
        let mut inventory = inventory();
        inventory["source"]["panel"] = json!("linux");
        inventory["source"]["databasesRead"] = json!(true);
        inventory["source"]["tools"] = json!([
            "tar",
            "gzip",
            "nice",
            "ionice",
            "sha256sum",
            "runuser",
            "mysqldump"
        ]);
        inventory["source"]["stagingFreeBytes"] = json!(100_000_000_000u64);
        inventory["accounts"][0] = json!({"user":"bob","uid":1002,"diskBytes":0,
            "databases":[{"name":"bob_shop","bytes":null},{"name":"bob_empty","bytes":0}]});
        let plan = |names: Value| {
            let mut body = request.clone();
            body["sites"] = json!({"bob":{"domain":"shop.example.test","databases":names}});
            review(Selection::parse(&body).unwrap(), &inventory).unwrap()
        };
        let missing = plan(json!(["bob_shop"]));
        assert_eq!(missing.view["blocking"], json!(["databaseSize"]));
        assert!(missing.confirm(&missing.view["digest"]).is_err());
        for choice in [json!([]), json!(["bob_empty"])] {
            let valid = plan(choice);
            assert_eq!(valid.view["accounts"][0]["diskBytes"], 0);
            assert_eq!(valid.view["stagingRequiredBytes"], RESERVE);
            assert_eq!(valid.view["warnings"], json!([]));
            assert!(valid.confirm(&valid.view["digest"]).is_ok());
        }
        inventory["accounts"][0]["diskBytes"] = Value::Null;
        inventory["accounts"][0]["databases"][0]["bytes"] = json!(101);
        inventory["source"]["importLimit"] = json!(100);
        request["sites"] = json!({"bob":{"domain":"shop.example.test","databases":["bob_shop"]}});
        let oversized = review(Selection::parse(&request).unwrap(), &inventory).unwrap();
        assert_eq!(oversized.view["blocking"], json!(["limit"]));
    }

    #[test]
    fn another_panel_exports_through_its_own_backup() {
        let mut request = request();
        let mut inventory = inventory();
        request["cpanelUsers"] = json!(["shop"]);
        inventory["source"]["panel"] = json!("directadmin");
        inventory["source"]["tools"] = json!([
            "tar",
            "gzip",
            "nice",
            "ionice",
            "sha256sum",
            "account-backup"
        ]);
        inventory["accounts"] = json!([{"user":"shop","sourceAccount":"shop","domain":"shop.example.test",
            "plan":"default","diskBytes":5_000_000u64,"suspended":false,"exportable":true}]);
        let plan = |inv: &Value| review(Selection::parse(&request).unwrap(), inv).unwrap();
        let ready = plan(&inventory);
        assert_eq!(ready.view["blocking"], json!([]));
        let job = &ready.queue["sources"][0];
        assert_eq!(job["method"], "panel");
        assert_eq!(job["panel"], "directadmin");
        assert_eq!(job["sourceAccount"], "shop");
        inventory["accounts"][0]["exportable"] = json!(false);
        assert_eq!(plan(&inventory).view["blocking"], json!(["panelBackup"]));
        inventory["source"]["tools"] = json!(["tar", "gzip", "nice", "ionice", "sha256sum"]);
        assert_eq!(
            plan(&inventory).view["blocking"],
            json!(["panelBackup", "tools"])
        );
    }

    #[test]
    fn an_account_is_streamed_with_any_room_where_the_panel_allows() {
        let mut request = request();
        let mut inventory = inventory();
        request["cpanelUsers"] = json!(["shop"]);
        inventory["source"]["tools"] = json!([
            "tar",
            "gzip",
            "nice",
            "ionice",
            "sha256sum",
            "account-backup"
        ]);
        inventory["accounts"] = json!([{"user":"shop","sourceAccount":"shop.example.test","domain":"shop.example.test",
            "plan":"default","diskBytes":50_000_000u64,"suspended":false,"exportable":true}]);
        let method = |inv: &Value| {
            let plan = review(Selection::parse(&request).unwrap(), inv).unwrap();
            (
                plan.queue["sources"][0]["method"].clone(),
                plan.view["blocking"].clone(),
            )
        };
        // Their own backups leave much of an account behind, and aaPanel has none of a whole
        // site: with all the room a backup could ask for, or without room for twice the account,
        // and whether or not the panel could pack it.
        for panel in ["cyberpanel", "hestia", "aapanel", "plesk"] {
            inventory["source"]["panel"] = json!(panel);
            for (free, exportable) in [
                (10_000_000_000, true),
                (10_000_000_000, false),
                (RESERVE + 99_000_000, true),
            ] {
                inventory["source"]["freeBytes"] = json!(free);
                inventory["accounts"][0]["exportable"] = json!(exportable);
                assert_eq!(method(&inventory), (json!("panelStream"), json!([])));
            }
        }
        inventory["source"]["panel"] = json!("directadmin");
        inventory["source"]["freeBytes"] = json!(10_000_000_000u64);
        assert_eq!(method(&inventory), (json!("panel"), json!([])));
        inventory["source"]["freeBytes"] = json!(RESERVE + 99_000_000);
        assert_eq!(method(&inventory), (json!("panel"), json!(["sourceSpace"])));
    }

    #[test]
    fn a_move_leaves_out_the_account_that_cannot_come_and_takes_the_others() {
        let mut request = request();
        let mut inventory = inventory();
        inventory["accounts"][1]["diskBytes"] = json!(60_000_000_000u64);
        let plan = |body: &Value, i: &Value| review(Selection::parse(body).unwrap(), i).unwrap();
        // A fetch that a person reviews names what blocks it.
        let blocking = json!(["limit", "stagingSpace"]);
        assert_eq!(plan(&request, &inventory).view["blocking"], blocking);
        request["importWith"] = json!({ "planFromSource": true });
        let left = |plan: &Review| {
            let view = &plan.view;
            assert_eq!(view["blocking"], json!([]));
            assert_eq!(view["accounts"][0]["user"], "bob");
            assert_eq!(plan.queue["sources"].as_array().unwrap().len(), 1);
            assert_eq!(view["skipped"][0]["user"], "dave");
            assert_eq!(view["skipped"][0]["state"], "refused");
            view["skipped"][0]["reason"].as_str().unwrap().to_owned()
        };
        assert!(left(&plan(&request, &inventory)).starts_with("dave exceeds "));

        inventory["accounts"][1]["diskBytes"] = json!(2000);
        inventory["source"]["panel"] = json!("directadmin");
        inventory["source"]["tools"] = json!([
            "tar",
            "gzip",
            "nice",
            "ionice",
            "sha256sum",
            "account-backup"
        ]);
        inventory["accounts"][0]["exportable"] = json!(true);
        inventory["accounts"][1]["exportable"] = json!(false);
        assert!(left(&plan(&request, &inventory)).contains("no backup of dave"));

        // A user without a domain can have no account here, one with only a further domain can.
        inventory["source"]["panel"] = json!("hestia");
        inventory["accounts"][1]["domain"] = Value::Null;
        assert!(left(&plan(&request, &inventory)).starts_with("dave has no domain"));
        inventory["accounts"][1]["domains"] = json!(["dave.test"]);
        assert_eq!(plan(&request, &inventory).view["skipped"], json!([]));
        inventory["accounts"][1]["domain"] = json!("dave.test");

        inventory["source"]["panel"] = json!("linux");
        inventory["source"]["databasesRead"] = json!(true);
        inventory["accounts"][0]["sourceAccount"] = json!("bob.test");
        assert!(left(&plan(&request, &inventory)).contains("choose its domain"));
    }

    #[test]
    fn a_suspended_hestia_account_is_streamed_and_named() {
        let mut request = request();
        let mut inventory = inventory();
        request["cpanelUsers"] = json!(["bob"]);
        inventory["source"]["panel"] = json!("hestia");
        inventory["source"]["tools"] = json!([
            "tar",
            "gzip",
            "nice",
            "ionice",
            "sha256sum",
            "account-backup"
        ]);
        inventory["accounts"] = json!([{"user":"bob","sourceAccount":"bob","domain":"bob.example.test",
            "plan":"default","diskBytes":5_000_000u64,"suspended":true,"exportable":true}]);
        let plan = review(Selection::parse(&request).unwrap(), &inventory).unwrap();
        assert_eq!(plan.queue["sources"][0]["method"], "panelStream");
        assert_eq!(plan.view["blocking"], json!([]));
        assert_eq!(plan.view["warnings"], json!(["suspended"]));
        assert_eq!(plan.view["accounts"][0]["suspended"], true);
    }

    #[test]
    fn missing_checks_and_unknown_panels_cannot_start() {
        let mut inventory = inventory();
        inventory["source"]["tools"] = json!(["tar"]);
        inventory["source"]["freeBytes"] = Value::Null;
        inventory["source"]["stagingFreeBytes"] = json!(1);
        let plan = review(Selection::parse(&request()).unwrap(), &inventory).unwrap();
        assert_eq!(
            plan.view["blocking"],
            json!(["sourceSpace", "stagingSpace", "tools"])
        );
        assert!(plan.confirm(&plan.view["digest"]).is_err());
        inventory["source"]["panel"] = json!("xpanel");
        assert!(review(Selection::parse(&request()).unwrap(), &inventory).is_err());
        let mut bad = request();
        bad["method"] = json!("tar");
        assert!(Selection::parse(&bad).is_err());
    }

    #[test]
    fn a_site_the_source_serves_comes_with_its_own_databases_and_no_domain_is_asked() {
        let mut request = request();
        let mut inventory = inventory();
        inventory["source"]["panel"] = json!("linux");
        inventory["source"]["databasesRead"] = json!(true);
        inventory["source"]["tools"] =
            json!(["tar", "gzip", "nice", "ionice", "sha256sum", "mysqldump"]);
        inventory["accounts"] = json!([
            {"user":"shop","sourceAccount":"shop.example.test","domain":"shop.example.test","diskBytes":1000,
             "databases":[{"name":"shop_live","bytes":500}],"suspended":false,"exportable":true},
            {"user":"bob","uid":1002,"diskBytes":10,"databases":[]}]);
        request["cpanelUsers"] = json!(["shop"]);
        let plan = |body: &Value, i: &Value| review(Selection::parse(body).unwrap(), i);
        let shop = plan(&request, &inventory).unwrap();
        assert_eq!(shop.view["blocking"], json!([]));
        assert_eq!(shop.view["accounts"][0]["diskBytes"], 1500);
        assert_eq!(shop.view["accounts"][0]["databases"], json!(["shop_live"]));
        let job = &shop.queue["sources"][0];
        assert_eq!(job["method"], "panelStream");
        assert_eq!(job["panel"], "linux");
        assert_eq!(job["sourceAccount"], "shop.example.test");
        inventory["source"]["databasesRead"] = json!(false);
        assert_eq!(
            plan(&request, &inventory).unwrap().view["blocking"],
            json!(["databaseList"])
        );
        // Beside it a folder no web server is seen to serve, which needs its domain.
        request["cpanelUsers"] = json!(["shop", "bob"]);
        assert!(plan(&request, &inventory).is_err());
        let site = json!({"domain":"bob.example.test","databases":[]});
        request["sites"] = json!({"bob": site});
        assert!(plan(&request, &inventory).is_ok());
        request["sites"] = json!({"bob": site, "shop": site});
        assert!(plan(&request, &inventory).is_err());
    }

    #[test]
    fn plain_sites_require_a_domain_and_explicit_owned_database_selection() {
        let mut request = request();
        request["cpanelUsers"] = json!(["bob"]);
        let mut inventory = inventory();
        inventory["source"]["panel"] = json!("linux");
        inventory["source"]["databasesRead"] = json!(true);
        inventory["source"]["tools"] = json!([
            "tar",
            "gzip",
            "nice",
            "ionice",
            "sha256sum",
            "runuser",
            "mariadb-dump"
        ]);
        inventory["accounts"][0] = json!({"user":"bob","uid":1002,"diskBytes":1000,"databases":[{"name":"bob_shop","bytes":500},{"name":"bob_blog","bytes":20}]});
        let plan = |body: &Value| review(Selection::parse(body).unwrap(), &inventory);
        assert!(plan(&request).is_err());
        request["sites"] = json!({"bob":{"domain":"shop.example.test","databases":["bob_shop"]}});
        let accepted = plan(&request).unwrap();
        assert!(accepted.confirm(&accepted.view["digest"]).is_ok());
        assert_eq!(
            accepted.queue["sources"][0]["site"],
            json!({"uid":1002,"domain":"shop.example.test","databases":["bob_shop"]})
        );
        assert_eq!(accepted.view["accounts"][0]["diskBytes"], 1500);
        for bad in [
            json!(["dave_blog"]),
            json!(["bob_missing"]),
            json!(["bob_shop", "bob_shop"]),
        ] {
            request["sites"]["bob"]["databases"] = bad;
            assert!(plan(&request).is_err());
        }
    }
}
