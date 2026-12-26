//! A site's disk limit: an XFS project quota on its document root. XFS mounted with `prjquota` is
//! the only filesystem it runs on; on any other the page says so and a new limit is refused.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use xpanel_core::{DomainKind, ErrorCode, Limit, Result};

use crate::crypto_util::sha256_hex;
use crate::error::xpanel_err;
use crate::executor::LinuxHostExecutor;
use crate::ports::{AccountRecord, DomainRecord};

const XFS_QUOTA: &str = "/usr/sbin/xfs_quota";
/// Project ids from here to `FIRST_ID + 2^28` are the panel's; an administrator's own projects
/// stay below and are never touched.
const FIRST_ID: u32 = 1_000_000_000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SiteQuota {
    user: String,
    path: String,
    project_id: u32,
    /// `None` for a site without a limit.
    limit_mb: Option<u64>,
}

fn project_id(domain_id: &str) -> u32 {
    let hash = sha256_hex(domain_id.as_bytes());
    FIRST_ID + u32::from_str_radix(&hash[..7], 16).unwrap_or_default()
}

/// Every document root once, parents before the sites inside them. Two sites that serve one
/// folder share the limit of the one that has it. A wildcard's own folder counts with its site.
pub fn desired(accounts: &[AccountRecord], domains: &[DomainRecord]) -> Vec<SiteQuota> {
    let users: BTreeMap<&str, &str> = accounts
        .iter()
        .map(|a| (a.account.id.as_str(), a.account.username.as_str()))
        .collect();
    let mut sites: Vec<SiteQuota> = domains
        .iter()
        .filter(|d| d.kind != DomainKind::Alias)
        .flat_map(|d| d.doc_roots().map(move |root| (d, root)))
        .filter_map(|(d, root)| {
            Some(SiteQuota {
                user: (*users.get(d.account_id.as_str())?).to_owned(),
                path: root.clone(),
                project_id: project_id(&d.id),
                limit_mb: match d.path_quota_mb {
                    Some(Limit::Bounded(mb)) => Some(mb),
                    _ => None,
                },
            })
        })
        .collect();
    sites.sort_by(|a, b| (&a.path, b.limit_mb).cmp(&(&b.path, a.limit_mb)));
    sites.dedup_by(|a, b| a.path == b.path);
    sites
}

/// The projects of `xfs_quota report -p -n -N -b`: id to used and hard-limit KiB.
fn parse_report(text: &str) -> BTreeMap<u32, (u64, u64)> {
    text.lines()
        .filter_map(|line| {
            let mut cols = line.split_whitespace();
            let id = cols.next()?.strip_prefix('#')?.parse().ok()?;
            let used = cols.next()?.parse().ok()?;
            let _soft = cols.next()?;
            Some((id, (used, cols.next()?.parse().ok()?)))
        })
        .collect()
}

#[derive(Debug, PartialEq)]
enum Step {
    /// Runs as the account: it changes only files the account owns, wherever its folder leads.
    Project {
        user: String,
        set: bool,
        path: String,
        id: u32,
    },
    Limit {
        id: u32,
        mb: u64,
    },
}

/// What brings one mount from what it reports to what is saved. `project_of` is the project a
/// document root has now.
fn steps(
    sites: &[&SiteQuota],
    report: &BTreeMap<u32, (u64, u64)>,
    project_of: &BTreeMap<&str, u32>,
) -> Vec<Step> {
    let limited: BTreeSet<u32> = sites
        .iter()
        .filter(|s| s.limit_mb.is_some())
        .map(|s| s.project_id)
        .collect();
    let project = |s: &SiteQuota, set| Step::Project {
        user: s.user.clone(),
        set,
        path: s.path.clone(),
        id: s.project_id,
    };
    let mut out = Vec::new();
    for (&id, &(_, hard)) in report {
        if (FIRST_ID..FIRST_ID + (1 << 28)).contains(&id) && hard > 0 && !limited.contains(&id) {
            out.push(Step::Limit { id, mb: 0 });
            out.extend(
                sites
                    .iter()
                    .filter(|s| s.project_id == id)
                    .map(|s| project(s, false)),
            );
        }
    }
    // Clearing or setting a folder also covers the sites inside it, so those follow it.
    let mut changed: Vec<&str> = out
        .iter()
        .filter_map(|s| match s {
            Step::Project { path, .. } => sites.iter().find(|x| &x.path == path),
            Step::Limit { .. } => None,
        })
        .map(|s| s.path.as_str())
        .collect();
    for site in sites {
        let Some(mb) = site.limit_mb else {
            continue;
        };
        let inside = changed.iter().any(|p| {
            site.path
                .strip_prefix(p)
                .is_some_and(|r| r.starts_with('/'))
        });
        if inside || project_of.get(site.path.as_str()) != Some(&site.project_id) {
            out.push(project(site, true));
            changed.push(&site.path);
        }
        if report.get(&site.project_id).map(|r| r.1) != Some(mb * 1024) {
            out.push(Step::Limit {
                id: site.project_id,
                mb,
            });
        }
    }
    out
}

/// The path as one word of an `xfs_quota` command.
fn plain(path: &str) -> bool {
    path.starts_with('/')
        && path
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"/._+-".contains(&b))
}

async fn report(exec: &LinuxHostExecutor, mount: &str) -> Option<BTreeMap<u32, (u64, u64)>> {
    let argv = [XFS_QUOTA, "-x", "-c", "report -p -n -N -b", mount].map(str::to_owned);
    let res = exec.run_command(&argv).await.ok()?;
    res.ok.then(|| parse_report(&res.stdout))
}

/// The project id of a folder, from `lsattr -pd`.
async fn folder_project(exec: &LinuxHostExecutor, path: &str) -> Option<u32> {
    let argv = ["/usr/bin/lsattr", "-pd", "--", path].map(str::to_owned);
    let res = exec.run_command(&argv).await.ok()?;
    res.stdout.split_whitespace().next()?.parse().ok()
}

/// Brings the host's project quotas to the saved limits. One site that cannot be limited never
/// stops another account's change: it is logged, and its page shows what the host enforces.
pub async fn apply(exec: &LinuxHostExecutor, sites: &[SiteQuota]) {
    if !Path::new(XFS_QUOTA).exists() {
        return;
    }
    let find = "/usr/bin/findmnt --noheadings --raw --types xfs --options prjquota --output TARGET";
    let argv: Vec<String> = find.split(' ').map(str::to_owned).collect();
    let Ok(found) = exec.run_command(&argv).await else {
        return;
    };
    let mounts: Vec<&str> = found.stdout.lines().filter(|m| plain(m)).collect();
    for mount in &mounts {
        let mine: Vec<&SiteQuota> = sites
            .iter()
            .filter(|s| plain(&s.path) && mount_of(&mounts, &s.path) == Some(mount))
            .collect();
        let Some(report) = report(exec, mount).await else {
            tracing::warn!(mount, "project quotas could not be read");
            continue;
        };
        let mut project_of = BTreeMap::new();
        for site in mine.iter().filter(|s| s.limit_mb.is_some()) {
            if let Some(id) = folder_project(exec, &site.path).await {
                project_of.insert(site.path.as_str(), id);
            }
        }
        for step in steps(&mine, &report, &project_of) {
            let (user, command) = match &step {
                Step::Project {
                    user,
                    set,
                    path,
                    id,
                } => (
                    Some(user.as_str()),
                    format!("project -{} -p {path} {id}", if *set { 's' } else { 'C' }),
                ),
                Step::Limit { id, mb } => (None, format!("limit -p bhard={mb}m {id}")),
            };
            let argv = [XFS_QUOTA, "-x", "-c", &command, mount].map(str::to_owned);
            match exec.run_command_as(&argv, user).await {
                Ok(res) if res.ok => {}
                Ok(res) => tracing::warn!(command, error = res.stderr.trim(), "site disk limit"),
                Err(e) => tracing::warn!(command, error = e.message, "site disk limit"),
            }
        }
    }
}

fn mount_of<'a>(mounts: &'a [&'a str], path: &str) -> Option<&'a &'a str> {
    mounts
        .iter()
        .filter(|m| **m == "/" || path == **m || path.starts_with(&format!("{m}/")))
        .max_by_key(|m| m.len())
}

/// Whether the host can limit this site, and the limit and use it reports now.
pub async fn view(
    exec: &LinuxHostExecutor,
    domains: &[DomainRecord],
    domain_id: &str,
) -> Result<Value> {
    let site = domains
        .iter()
        .find(|d| d.id == domain_id)
        .ok_or_else(|| xpanel_err(ErrorCode::NotFound, "domain not found"))?;
    let argv = [
        "/usr/bin/findmnt",
        "--noheadings",
        "--raw",
        "--output",
        "TARGET,FSTYPE,OPTIONS",
        "--target",
        &site.doc_root,
    ]
    .map(str::to_owned);
    let found = exec.run_command(&argv).await?;
    let cols: Vec<&str> = found.stdout.split_whitespace().collect();
    let unsupported = |reason| json!({ "state": "unsupported", "reason": reason });
    let [mount, fstype, options] = cols[..] else {
        return Ok(json!({ "state": "unavailable" }));
    };
    if fstype != "xfs" {
        return Ok(unsupported("filesystem"));
    }
    if !options.split(',').any(|o| o == "prjquota") {
        return Ok(unsupported("mount_option"));
    }
    if !Path::new(XFS_QUOTA).exists() {
        return Ok(unsupported("tool"));
    }
    let Some(report) = report(exec, mount).await else {
        return Ok(json!({ "state": "unavailable" }));
    };
    let held = report
        .get(&project_id(domain_id))
        .filter(|(_, hard)| *hard > 0);
    Ok(json!({
        "state": "ready",
        "limitMb": held.map(|(_, hard)| hard / 1024),
        "usedBytes": held.map(|(used, _)| used * 1024),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn site(path: &str, id: u32, limit_mb: Option<u64>) -> SiteQuota {
        SiteQuota {
            user: "alice".into(),
            path: path.into(),
            project_id: FIRST_ID + id,
            limit_mb,
        }
    }

    fn set(path: &str, id: u32) -> Step {
        Step::Project {
            user: "alice".into(),
            set: true,
            path: path.into(),
            id: FIRST_ID + id,
        }
    }

    #[test]
    fn a_settled_host_needs_no_step() {
        let (a, b) = (
            site("/home/alice/a", 1, Some(100)),
            site("/home/alice/b", 2, None),
        );
        let report = parse_report(
            "#0   5200 0 0 00 [--------]\n#1000000001 2048 0 102400 00 [--------]\n#42 1 0 77 00 [-]\n",
        );
        assert_eq!(report[&(FIRST_ID + 1)], (2048, 102_400));
        let now = BTreeMap::from([("/home/alice/a", FIRST_ID + 1)]);
        assert_eq!(steps(&[&a, &b], &report, &now), []);
    }

    #[test]
    fn limits_are_set_changed_and_cleared() {
        let (a, sub, b) = (
            site("/home/alice/a", 1, Some(100)),
            site("/home/alice/a/sub", 2, Some(10)),
            site("/home/alice/b", 3, None),
        );
        // `b` lost its limit, 9 belongs to a deleted site, 42 is the administrator's.
        let report = BTreeMap::from([
            (42, (0, 77)),
            (FIRST_ID + 2, (0, 10 * 1024)),
            (FIRST_ID + 3, (0, 1024)),
            (FIRST_ID + 9, (0, 1024)),
        ]);
        let now = BTreeMap::from([("/home/alice/a/sub", FIRST_ID + 2)]);
        let limit = |id, mb| Step::Limit {
            id: FIRST_ID + id,
            mb,
        };
        let mut cleared = set("/home/alice/b", 3);
        if let Step::Project { set, .. } = &mut cleared {
            *set = false;
        }
        assert_eq!(
            steps(&[&a, &sub, &b], &report, &now),
            [
                limit(3, 0),
                cleared,
                limit(9, 0),
                set("/home/alice/a", 1),
                limit(1, 100),
                // The walk of `a` gave this folder the project of `a`.
                set("/home/alice/a/sub", 2),
            ]
        );
    }

    #[test]
    fn a_wildcards_folder_counts_with_its_site() {
        let acc = crate::staging::tests::account();
        let mut d =
            crate::staging::tests::domain("d1", "a.example", "primary", "/home/alice/public_html");
        d.path_quota_mb = Some(Limit::Bounded(100));
        d.wildcard_doc_root = Some("/home/alice/wild".to_owned());
        let sites = desired(&[acc], &[d]);
        let paths: Vec<&str> = sites.iter().map(|s| s.path.as_str()).collect();
        assert_eq!(paths, ["/home/alice/public_html", "/home/alice/wild"]);
        assert_eq!(sites[0].project_id, sites[1].project_id);
        assert_eq!(sites[1].limit_mb, Some(100));
    }

    #[test]
    fn a_path_belongs_to_its_closest_mount() {
        let mounts = ["/", "/home"];
        assert_eq!(mount_of(&mounts, "/home/alice/a"), Some(&"/home"));
        assert_eq!(mount_of(&mounts, "/home2/bob"), Some(&"/"));
        assert!(plain("/home/a_b/x.test") && !plain("/home/a b") && !plain("/home/a;b"));
    }
}
