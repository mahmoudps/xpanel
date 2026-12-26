//! WHM Repair Center: read-only package and configuration diagnostics, a preview of what one
//! repair would change, and the repair itself as a host job. A diagnostic that could not be
//! observed is `unavailable`, never `ok`. A preview or run names the diagnostics revision it
//! was shown, so a repair never acts on a host that changed since the operator looked.

use serde_json::{Value, json};
use xpanel_core::{ErrorCode, OsFamily, Result, StoredMessage, msgid};

use crate::crypto_util::sha256_hex;
use crate::dns_host::HostRun;
use crate::error::{xpanel_err, xpanel_err_detail};
use crate::executor::CommandResult;
use crate::host_jobs::{JobPlan, JobStep};
use crate::ports::now_iso_millis_utc;
use crate::reconciler::DriftReport;

const DPKG_AUDIT: [&str; 2] = ["/usr/bin/dpkg", "--audit"];
const APT_CHECK: [&str; 3] = ["/usr/bin/apt-get", "check", "-q"];
const APT_FIX_PREVIEW: [&str; 5] = ["/usr/bin/apt-get", "-s", "-q", "-f", "install"];
const DNF_CHECK: [&str; 3] = ["/usr/bin/dnf", "-q", "check"];
const RPMDB_VERIFY: [&str; 2] = ["/usr/bin/rpmdb", "--verifydb"];
const DNF_CACHE_CHECK: [&str; 5] = [
    "/usr/bin/dnf",
    "--noplugins",
    "--cacheonly",
    "-q",
    "makecache",
];
const DNF_CACHE_CLEAN: [&str; 5] = ["/usr/bin/dnf", "--noplugins", "-q", "clean", "metadata"];
const DNF_CACHE_REFRESH: [&str; 8] = [
    "/usr/bin/dnf",
    "--noplugins",
    "-q",
    "--refresh",
    "--setopt=*.skip_if_unavailable=False",
    "--setopt=timeout=30",
    "--setopt=retries=1",
    "makecache",
];
const DPKG_CONFIGURE: [&str; 5] = [
    "/usr/bin/dpkg",
    "--force-confdef",
    "--force-confold",
    "--configure",
    "-a",
];
const APT_FIX_BROKEN: [&str; 9] = [
    "/usr/bin/apt-get",
    "-f",
    "install",
    "-y",
    "-q",
    "-o",
    "Dpkg::Options::=--force-confdef",
    "-o",
    "Dpkg::Options::=--force-confold",
];
const REPAIR_ENV: &[(&str, &str)] = &[
    ("DEBIAN_FRONTEND", "noninteractive"),
    ("NEEDRESTART_MODE", "l"),
];
const CONFIGURATION_HREF: &str = "/whm/services/web";
const MAX_EVIDENCE_BYTES: usize = 8192;
const MAX_PACKAGES: usize = 2000;
const LOCKED: [&str; 4] = [
    "Could not get lock",
    "Unable to acquire the dpkg frontend lock",
    "Unable to lock the administration directory",
    "Another process has locked the database",
];

fn argv(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|p| (*p).to_owned()).collect()
}

fn family_name(family: OsFamily) -> &'static str {
    if family == OsFamily::Debian {
        "debian"
    } else {
        "rhel"
    }
}

/// Control, bidi and ANSI sequences removed; at most 8 KiB of UTF-8.
pub fn bounded_evidence(parts: &[&str]) -> String {
    let joined = parts
        .iter()
        .filter(|p| !p.is_empty())
        .copied()
        .collect::<Vec<_>>()
        .join("\n");
    let mut text = String::with_capacity(joined.len());
    let normalized = joined.replace("\r\n", "\n").replace('\r', "\n");
    let mut chars = normalized.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' && chars.peek() == Some(&'[') {
            chars.next();
            for n in chars.by_ref() {
                if ('@'..='~').contains(&n) {
                    break;
                }
            }
            continue;
        }
        let bidi = matches!(c, '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{feff}');
        if (c.is_control() && c != '\n' && c != '\t') || bidi {
            continue;
        }
        text.push(c);
    }
    let text = text.trim();
    if text.len() <= MAX_EVIDENCE_BYTES {
        return text.to_owned();
    }
    let mut end = MAX_EVIDENCE_BYTES - 16;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}\n[truncated]", &text[..end])
}

fn evidence(cmd: &[&str], out: &CommandResult) -> String {
    let exit = format!("(exit {})", out.code);
    bounded_evidence(&[
        &format!("$ {}", cmd.join(" ")),
        &out.stdout,
        &out.stderr,
        &exit,
    ])
}

fn locked(text: &str) -> bool {
    LOCKED.iter().any(|m| text.contains(m))
}

fn deb_package(word: &str) -> bool {
    let (name, arch) = word.split_once(':').unwrap_or((word, ""));
    let b = name.as_bytes();
    (1..=128).contains(&b.len())
        && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit())
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || b"+.-".contains(c))
        && arch.len() <= 32
        && arch
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
        && (arch.is_empty() == !word.contains(':'))
}

/// `Ok(None)` when clean, `Ok(Some(..))` for a problem, `Err(reason)` when unobserved.
type Parsed<T> = std::result::Result<Option<T>, &'static str>;

/// dpkg --audit: per problem class an explanation paragraph, then ` <package> <description>`
/// lines. Returns the packages configuration would process, and whether only a reinstall helps.
pub fn parse_dpkg_audit(out: &CommandResult) -> Parsed<(Vec<String>, bool)> {
    if locked(&format!("{}\n{}", out.stdout, out.stderr)) {
        return Err("locked");
    }
    if out.code != 0 && out.code != 1 {
        return Err("command-failed");
    }
    if out.stdout.trim().is_empty() {
        return if out.code == 0 && out.stderr.trim().is_empty() {
            Ok(None)
        } else {
            Err("command-failed")
        };
    }
    let mut all = std::collections::BTreeSet::new();
    let mut configurable = std::collections::BTreeSet::new();
    let (mut header, mut section) = (String::new(), Vec::<String>::new());
    let (mut classified, mut any_configure, mut any_unclassified) = (false, false, false);
    let mut close = |header: &mut String, section: &mut Vec<String>| {
        if !section.is_empty() {
            let text = header.to_ascii_lowercase();
            let configure = [
                "not yet configured",
                "half configured",
                "awaiting processing of triggers",
                "have been triggered",
            ]
            .iter()
            .any(|m| text.contains(m));
            let reinstall =
                !configure && (text.contains("reinstall") || text.contains("half installed"));
            if configure {
                any_configure = true;
                configurable.extend(section.iter().cloned());
            } else if !reinstall {
                any_unclassified = true;
            }
            classified = true;
        }
        header.clear();
        section.clear();
    };
    for row in out.stdout.replace("\r\n", "\n").lines() {
        if row.trim().is_empty() {
            close(&mut header, &mut section);
            continue;
        }
        if let Some(rest) = row.strip_prefix(' ')
            && let Some(name) = rest.split(' ').next().filter(|n| deb_package(n))
        {
            all.insert(name.to_owned());
            section.push(name.to_owned());
            continue;
        }
        if row.starts_with(char::is_whitespace) {
            return Err("malformed");
        }
        if !section.is_empty() {
            close(&mut header, &mut section);
        }
        header.push(' ');
        header.push_str(&row.split_whitespace().collect::<Vec<_>>().join(" "));
    }
    close(&mut header, &mut section);
    if !classified || all.is_empty() || all.len() > MAX_PACKAGES {
        return Err("malformed");
    }
    let reinstall_only = !any_configure && !any_unclassified;
    let list = if any_unclassified && !any_configure {
        all
    } else {
        configurable
    };
    Ok(Some((list.into_iter().collect(), reinstall_only)))
}

/// apt-get check: exit 0 when clean, 100 with ` <pkg> : Depends: ...` lines when broken.
pub fn parse_apt_check(out: &CommandResult) -> Parsed<Vec<String>> {
    let all = format!("{}\n{}", out.stdout, out.stderr);
    if all.contains("dpkg was interrupted") {
        return Err("blocked-by-dpkg");
    }
    if locked(&all) {
        return Err("locked");
    }
    let packages: std::collections::BTreeSet<String> = out
        .stdout
        .lines()
        .filter_map(|l| {
            let (name, rest) = l.strip_prefix(' ')?.split_once(" : ")?;
            let kind = rest.split_once(": ")?.0;
            (deb_package(name) && kind.starts_with(|c: char| c.is_ascii_uppercase()))
                .then(|| name.to_owned())
        })
        .collect();
    let error_line = out.stderr.lines().any(|l| l.starts_with("E: "));
    match out.code {
        0 if !error_line
            && packages.is_empty()
            && !all.to_ascii_lowercase().contains("unmet dependencies") =>
        {
            Ok(None)
        }
        0 => Err("malformed"),
        100 if packages.len() <= MAX_PACKAGES
            && (!packages.is_empty()
                || out
                    .stderr
                    .lines()
                    .any(|l| l.starts_with("E: Unmet dependencies"))) =>
        {
            Ok(Some(packages.into_iter().collect()))
        }
        _ => Err("command-failed"),
    }
}

/// `apt-get -s -f install`: one `Inst|Remv|Purg|Conf <pkg> ...` line per simulated operation.
pub fn parse_apt_simulation(
    out: &CommandResult,
) -> std::result::Result<[Vec<String>; 3], &'static str> {
    let all = format!("{}\n{}", out.stdout, out.stderr);
    if all.contains("dpkg was interrupted") {
        return Err("blocked-by-dpkg");
    }
    if locked(&all) {
        return Err("locked");
    }
    if out.code != 0 {
        return Err(if all.contains("Unable to correct") {
            "unresolvable"
        } else {
            "command-failed"
        });
    }
    if out.stderr.lines().any(|l| l.starts_with("E: ")) {
        return Err("malformed");
    }
    let mut sets: [std::collections::BTreeSet<String>; 3] = Default::default();
    for row in out.stdout.lines() {
        let Some((op, rest)) = row.split_once(' ') else {
            continue;
        };
        let slot = match op {
            "Inst" => 0,
            "Remv" | "Purg" => 1,
            "Conf" => 2,
            _ => continue,
        };
        let name = rest
            .split(' ')
            .next()
            .filter(|n| deb_package(n))
            .ok_or("malformed")?;
        sets[slot].insert(name.to_owned());
    }
    if sets.iter().map(|s| s.len()).sum::<usize>() > MAX_PACKAGES {
        return Err("malformed");
    }
    let summary = out.stdout.lines().find_map(|l| {
        let (_, rest) = l.split_once(" newly installed, ")?;
        let rest = rest.strip_suffix(" not upgraded.")?;
        let (head, _) = rest.split_once(" to remove and ")?;
        head.rsplit(", ").next()?.parse::<usize>().ok()
    });
    if summary.is_some_and(|n| n != sets[1].len()) {
        return Err("malformed");
    }
    Ok(sets.map(|s| s.into_iter().collect()))
}

pub fn removal_fingerprint(packages: &[String]) -> String {
    let mut sorted: Vec<&String> = packages.iter().collect();
    sorted.sort();
    sorted.dedup();
    let joined: Vec<&str> = sorted.iter().map(|s| s.as_str()).collect();
    sha256_hex(format!("xpanel-repair-removals:v1\n{}", joined.join("\n")).as_bytes())
}

fn unavailable_reason(reason: &str) -> &'static str {
    match reason {
        "locked" => "package_database_locked",
        "blocked-by-dpkg" => "blocked_by_dpkg",
        _ => "diagnostic_unavailable",
    }
}

fn diagnostic(
    id: &str,
    area: &str,
    state: &str,
    cause: &str,
    evidence: String,
    repair: Value,
) -> Value {
    json!({ "id": id, "area": area, "state": state, "cause": cause, "evidence": evidence, "repair": repair })
}

fn job(id: &str, reason: Option<&str>) -> Value {
    let mut r = json!({ "id": id, "available": reason.is_none(), "kind": "job" });
    if let Some(reason) = reason {
        r["reason"] = json!(reason);
    }
    r
}

const LOCK_CAUSE: &str = msgid(
    "Another process holds the package database lock. Wait for it to finish, then run diagnostics again.",
);

async fn diagnose_dpkg<R: HostRun>(run: &R) -> Value {
    let out = run.run(argv(&DPKG_AUDIT)).await;
    let ev = evidence(&DPKG_AUDIT, &out);
    let d = |state, cause, repair| {
        diagnostic(
            "dpkg-interrupted",
            "packages",
            state,
            cause,
            ev.clone(),
            repair,
        )
    };
    match parse_dpkg_audit(&out) {
        Ok(None) => d(
            "ok",
            msgid("No interrupted or partially installed packages were reported."),
            job("dpkg-configure", Some("no_problem")),
        ),
        Err(reason) => d(
            "unavailable",
            if reason == "locked" {
                LOCK_CAUSE
            } else {
                msgid(
                    "The package database audit could not be completed or verified, so its state is unknown.",
                )
            },
            job("dpkg-configure", Some(unavailable_reason(reason))),
        ),
        Ok(Some((_, true))) => d(
            "problem",
            msgid(
                "Some packages are half installed or need reinstallation. Completing package configuration cannot repair this state.",
            ),
            job("dpkg-configure", Some("reinstall_required")),
        ),
        Ok(Some(_)) => d(
            "problem",
            msgid(
                "Package configuration was interrupted. Some packages are unpacked or only partly configured, and other package operations are blocked until configuration completes.",
            ),
            job("dpkg-configure", None),
        ),
    }
}

async fn diagnose_apt<R: HostRun>(run: &R) -> Value {
    let out = run.run(argv(&APT_CHECK)).await;
    let ev = evidence(&APT_CHECK, &out);
    let d = |state, cause, repair| {
        diagnostic(
            "apt-broken-dependencies",
            "packages",
            state,
            cause,
            ev.clone(),
            repair,
        )
    };
    match parse_apt_check(&out) {
        Ok(None) => d(
            "ok",
            msgid("APT reported no broken package dependencies."),
            job("apt-fix-broken", Some("no_problem")),
        ),
        Ok(Some(_)) => d(
            "problem",
            msgid(
                "Installed packages have unmet dependencies. Package installs and updates will fail until they are corrected.",
            ),
            job("apt-fix-broken", None),
        ),
        Err(reason) => d(
            "unavailable",
            match reason {
                "blocked-by-dpkg" => msgid(
                    "The dependency check is blocked because package configuration was interrupted. Repair the interrupted configuration first.",
                ),
                "locked" => LOCK_CAUSE,
                _ => msgid(
                    "The dependency check could not be completed or verified, so dependency state is unknown.",
                ),
            },
            job("apt-fix-broken", Some(unavailable_reason(reason))),
        ),
    }
}

/// The low-level RPM database check. A rebuild needs the installed-header recovery the review
/// required, which this agent does not carry, so it is never offered.
async fn diagnose_rpmdb<R: HostRun>(run: &R) -> Value {
    let out = run.run(argv(&RPMDB_VERIFY)).await;
    let all = format!("{}\n{}", out.stdout, out.stderr).to_ascii_lowercase();
    let healthy = out.ok && out.stdout.trim().is_empty() && out.stderr.trim().is_empty();
    let corrupt = !out.ok
        && out.code > 0
        && [
            "database disk image is malformed",
            "db_runrecovery",
            "database corruption",
        ]
        .iter()
        .any(|m| all.contains(m));
    let (state, cause, reason) = if healthy {
        (
            "ok",
            msgid("The RPM database low-level integrity check passed."),
            "no_problem",
        )
    } else if corrupt {
        (
            "problem",
            msgid(
                "The RPM database is damaged. Package operations may fail until it is rebuilt on the server.",
            ),
            "rpm_recovery_unavailable",
        )
    } else {
        (
            "unavailable",
            msgid(
                "The RPM database check could not be completed or verified, so its state is unknown.",
            ),
            "diagnostic_unavailable",
        )
    };
    diagnostic(
        "rpm-database-integrity",
        "packages",
        state,
        cause,
        evidence(&RPMDB_VERIFY, &out),
        job("rpmdb-rebuild", Some(reason)),
    )
}

async fn diagnose_dnf<R: HostRun>(run: &R) -> Value {
    let out = run.run(argv(&DNF_CHECK)).await;
    let text = format!("{}\n{}", out.stdout, out.stderr);
    let counted = text
        .lines()
        .any(|l| l.starts_with("Error: Check discovered "));
    let (state, cause, reason) = match out.code {
        0 if out.stdout.trim().is_empty()
            && !out.stderr.lines().any(|l| l.starts_with("Error:")) =>
        {
            (
                "ok",
                msgid("DNF reported no problems in the local package database."),
                "no_problem",
            )
        }
        1 if counted || !out.stdout.trim().is_empty() => (
            "problem",
            msgid(
                "DNF found problems in the local package database, such as missing dependencies or duplicate packages.",
            ),
            "rhel_repair_not_reviewed",
        ),
        _ => (
            "unavailable",
            msgid(
                "The DNF package check could not be completed or verified, so package database state is unknown.",
            ),
            "diagnostic_unavailable",
        ),
    };
    diagnostic(
        "dnf-package-problems",
        "packages",
        state,
        cause,
        evidence(&DNF_CHECK, &out),
        job("dnf-repair", Some(reason)),
    )
}

async fn diagnose_dnf_cache<R: HostRun>(run: &R) -> Value {
    let out = run.run(argv(&DNF_CACHE_CHECK)).await;
    let text = format!("{}\n{}", out.stdout, out.stderr);
    let clean = out.ok
        && out.stderr.trim().is_empty()
        && (out.stdout.trim().is_empty() || out.stdout.trim() == "Metadata cache created.");
    let missing = !out.ok && out.code == 1 && text.contains("Cache-only enabled but no cache for ");
    let (state, cause, repair) = if clean {
        (
            "ok",
            msgid("The DNF metadata cache is present."),
            job("dnf-cache-refresh", Some("no_problem")),
        )
    } else if missing {
        (
            "problem",
            msgid(
                "The DNF metadata cache is missing, so package operations must download repository metadata first.",
            ),
            job("dnf-cache-refresh", None),
        )
    } else {
        (
            "unavailable",
            msgid("The DNF metadata cache could not be checked, so its state is unknown."),
            job("dnf-cache-refresh", Some("diagnostic_unavailable")),
        )
    };
    diagnostic(
        "dnf-metadata-cache",
        "packages",
        state,
        cause,
        evidence(&DNF_CACHE_CHECK, &out),
        repair,
    )
}

fn configuration_repair(reason: Option<&str>) -> Value {
    let mut r = json!({ "id": "configuration-generations", "available": reason.is_none(), "kind": "existing-workflow", "href": CONFIGURATION_HREF });
    if let Some(reason) = reason {
        r["reason"] = json!(reason);
    }
    r
}

fn diagnose_drift(report: Option<&DriftReport>) -> Value {
    let d = |state, cause, ev: String, repair| {
        diagnostic(
            "configuration-drift",
            "configuration",
            state,
            cause,
            ev,
            repair,
        )
    };
    let Some(report) = report else {
        return d(
            "unavailable",
            msgid("Configuration drift could not be read."),
            String::new(),
            configuration_repair(Some("diagnostic_unavailable")),
        );
    };
    let mut parts = vec![format!(
        "generation {}",
        report
            .generation_id
            .map_or("null".to_owned(), |g| g.to_string())
    )];
    parts.extend(
        report
            .items
            .iter()
            .take(50)
            .map(|i| format!("{} {}", i.reason, i.path)),
    );
    if report.items.len() > 50 {
        parts.push(format!("... {} more", report.items.len() - 50));
    }
    let ev = bounded_evidence(&parts.iter().map(String::as_str).collect::<Vec<_>>());
    if report.manifest_missing {
        d(
            "problem",
            msgid(
                "The active generation file manifest is missing, so managed files cannot be compared. Review configuration generations.",
            ),
            ev,
            configuration_repair(None),
        )
    } else if report.generation_id.is_none() {
        d(
            "unavailable",
            msgid("No configuration generation is active, so there is nothing to compare."),
            ev,
            configuration_repair(Some("diagnostic_unavailable")),
        )
    } else if report.has_drift {
        d(
            "problem",
            msgid(
                "Managed configuration files differ from the active generation. Review configuration generations to reapply or restore a reviewed generation.",
            ),
            ev,
            configuration_repair(None),
        )
    } else {
        d(
            "ok",
            msgid("Managed configuration files match the active generation."),
            ev,
            configuration_repair(Some("no_problem")),
        )
    }
}

pub fn report_revision(family: OsFamily, diagnostics: &[Value]) -> String {
    sha256_hex(
        json!({ "family": family_name(family), "diagnostics": diagnostics })
            .to_string()
            .as_bytes(),
    )
}

/// Read-only. Commands run one at a time.
pub async fn diagnostics<R: HostRun>(
    run: &R,
    family: OsFamily,
    drift: Option<&DriftReport>,
) -> Value {
    let mut out = if family == OsFamily::Debian {
        vec![diagnose_dpkg(run).await, diagnose_apt(run).await]
    } else {
        vec![
            diagnose_rpmdb(run).await,
            diagnose_dnf(run).await,
            diagnose_dnf_cache(run).await,
        ]
    };
    out.push(diagnose_drift(drift));
    json!({
        "observedAt": now_iso_millis_utc(),
        "family": family_name(family),
        "revision": report_revision(family, &out),
        "diagnostics": out,
    })
}

fn empty_preview(repair_id: &str, source: &str, reason: &str, evidence: String) -> Value {
    json!({
        "repairId": repair_id, "source": source, "state": "unavailable", "reason": reason,
        "install": [], "remove": [], "configure": [],
        "counts": { "install": 0, "remove": 0, "configure": 0 },
        "removalFingerprint": removal_fingerprint(&[]), "evidence": evidence,
    })
}

fn ready_preview(
    repair_id: &str,
    source: &str,
    lists: [Vec<String>; 3],
    evidence: String,
) -> Value {
    let [install, remove, configure] = lists;
    json!({
        "repairId": repair_id, "source": source, "state": "ready",
        "revision": sha256_hex(json!([repair_id, install, remove, configure]).to_string().as_bytes()),
        "counts": { "install": install.len(), "remove": remove.len(), "configure": configure.len() },
        "removalFingerprint": removal_fingerprint(&remove),
        "install": install, "remove": remove, "configure": configure, "evidence": evidence,
    })
}

/// Read-only preview: the apt simulation, the dpkg audit list configuration would process, or
/// the missing DNF cache.
pub async fn preview<R: HostRun>(run: &R, family: OsFamily, repair_id: &str) -> Result<Value> {
    let debian = family == OsFamily::Debian;
    Ok(match repair_id {
        "dpkg-configure" if debian => {
            let out = run.run(argv(&DPKG_AUDIT)).await;
            let ev = evidence(&DPKG_AUDIT, &out);
            match parse_dpkg_audit(&out) {
                Ok(Some((configure, false))) => {
                    ready_preview(repair_id, "dpkg-audit", [vec![], vec![], configure], ev)
                }
                Ok(Some(_)) => empty_preview(repair_id, "dpkg-audit", "reinstall_required", ev),
                Ok(None) => empty_preview(repair_id, "dpkg-audit", "no_problem", ev),
                Err(reason) => {
                    empty_preview(repair_id, "dpkg-audit", unavailable_reason(reason), ev)
                }
            }
        }
        "apt-fix-broken" if debian => {
            let out = run.run(argv(&APT_FIX_PREVIEW)).await;
            let ev = evidence(&APT_FIX_PREVIEW, &out);
            match parse_apt_simulation(&out) {
                Ok(lists) => ready_preview(repair_id, "apt-simulation", lists, ev),
                Err("unresolvable") => {
                    empty_preview(repair_id, "apt-simulation", "unresolvable", ev)
                }
                Err(reason) => {
                    empty_preview(repair_id, "apt-simulation", unavailable_reason(reason), ev)
                }
            }
        }
        "dnf-cache-refresh" if !debian => {
            let d = diagnose_dnf_cache(run).await;
            let ev = d["evidence"].as_str().unwrap_or_default().to_owned();
            if d["state"] == "problem" {
                ready_preview(repair_id, "dnf-cache-only", [vec![], vec![], vec![]], ev)
            } else {
                empty_preview(
                    repair_id,
                    "dnf-cache-only",
                    d["repair"]["reason"]
                        .as_str()
                        .unwrap_or("diagnostic_unavailable"),
                    ev,
                )
            }
        }
        "rpmdb-rebuild" if !debian => {
            let d = diagnose_rpmdb(run).await;
            let ev = d["evidence"].as_str().unwrap_or_default().to_owned();
            empty_preview(
                repair_id,
                "rpm-database",
                d["repair"]["reason"]
                    .as_str()
                    .unwrap_or("diagnostic_unavailable"),
                ev,
            )
        }
        "dpkg-configure" | "apt-fix-broken" => empty_preview(
            repair_id,
            if repair_id == "apt-fix-broken" {
                "apt-simulation"
            } else {
                "dpkg-audit"
            },
            "repair_unavailable_for_family",
            String::new(),
        ),
        "dnf-cache-refresh" | "rpmdb-rebuild" => empty_preview(
            repair_id,
            if repair_id == "rpmdb-rebuild" {
                "rpm-database"
            } else {
                "dnf-cache-only"
            },
            "repair_unavailable_for_family",
            String::new(),
        ),
        _ => return Err(xpanel_err(ErrorCode::Validation, "unsupported repair")),
    })
}

/// The `repairId` and `expectedRevision` of a preview or run body, checked against the live
/// diagnostics.
pub fn check_request(body: &Value, live_revision: &str) -> Result<String> {
    let repair_id = body
        .get("repairId")
        .and_then(Value::as_str)
        .filter(|id| {
            [
                "dpkg-configure",
                "apt-fix-broken",
                "dnf-cache-refresh",
                "rpmdb-rebuild",
            ]
            .contains(id)
        })
        .ok_or_else(|| xpanel_err(ErrorCode::Validation, "unsupported repair"))?;
    let expected = body
        .get("expectedRevision")
        .and_then(Value::as_str)
        .ok_or_else(|| xpanel_err(ErrorCode::Validation, "expectedRevision is required"))?;
    if expected != live_revision {
        return Err(xpanel_err_detail(
            ErrorCode::Conflict,
            "the host changed since the diagnostics were read; run diagnostics again",
            &[
                ("reason", json!("REVISION_MISMATCH")),
                ("revision", json!(live_revision)),
            ],
        ));
    }
    Ok(repair_id.to_owned())
}

/// The job plan of a ready preview. Removals run only when the operator accepted exactly the
/// removal list the preview showed; otherwise the repair is refused.
pub fn plan(preview: &Value, body: &Value) -> Result<JobPlan> {
    let repair_id = preview["repairId"].as_str().unwrap_or_default().to_owned();
    if preview["state"] != "ready" {
        return Err(xpanel_err_detail(
            ErrorCode::PreconditionFailed,
            "this repair is not available on the host now",
            &[("reason", preview["reason"].clone())],
        ));
    }
    if let Some(reviewed) = body.get("expectedPlanRevision")
        && (reviewed.as_str().is_none() || reviewed != &preview["revision"])
    {
        return Err(xpanel_err(
            ErrorCode::Conflict,
            "review the operation again",
        ));
    }
    let removes = preview["remove"].as_array().is_some_and(|r| !r.is_empty());
    if removes
        && (body.get("acceptRemovals") != Some(&json!(true))
            || body.get("expectedRemovals") != Some(&preview["removalFingerprint"]))
    {
        return Err(xpanel_err_detail(
            ErrorCode::PreconditionFailed,
            "the repair removes packages; accept exactly the removals shown in the preview",
            &[
                ("reason", json!("REMOVALS_NOT_ACCEPTED")),
                ("removalFingerprint", preview["removalFingerprint"].clone()),
            ],
        ));
    }
    let steps = match repair_id.as_str() {
        "dpkg-configure" => vec![
            JobStep::new(
                "dpkg-configure",
                StoredMessage::new("Complete interrupted package configuration", json!({})),
                argv(&DPKG_CONFIGURE),
                1800,
            )
            .with_env(REPAIR_ENV),
        ],
        "apt-fix-broken" => {
            let mut a = argv(&APT_FIX_BROKEN);
            if !removes {
                a.push("--no-remove".into());
            }
            vec![
                JobStep::new(
                    "apt-fix-broken",
                    StoredMessage::new("Correct broken package dependencies", json!({})),
                    a,
                    1800,
                )
                .with_env(REPAIR_ENV),
            ]
        }
        "dnf-cache-refresh" => vec![
            JobStep::new(
                "dnf-cache-clean",
                StoredMessage::new("Clean the DNF metadata cache", json!({})),
                argv(&DNF_CACHE_CLEAN),
                300,
            ),
            JobStep::new(
                "dnf-cache-refresh",
                StoredMessage::new("Download the repository metadata", json!({})),
                argv(&DNF_CACHE_REFRESH),
                1800,
            ),
        ],
        _ => return Err(xpanel_err(ErrorCode::Validation, "unsupported repair")),
    };
    Ok(JobPlan {
        kind: format!("repair.{repair_id}"),
        summary: StoredMessage::new(
            "{repair, select, dpkg-configure {Finish the interrupted package configuration} apt-fix-broken {Fix broken package dependencies} dnf-cache-refresh {Refresh the DNF metadata cache} other {Run the repair {repair}}}",
            json!({ "repair": repair_id }),
        ),
        account_id: None,
        detail: json!({ "repairId": repair_id, "counts": preview["counts"], "removalFingerprint": preview["removalFingerprint"] }),
        steps,
        on_failure: vec![],
        verify: None,
    })
}

/// The diagnostic a repair targets, read again after the job: `Err` keeps the job failed.
pub async fn verify_after<R: HostRun>(
    run: &R,
    repair_id: &str,
) -> std::result::Result<Value, String> {
    let d = match repair_id {
        "dpkg-configure" => diagnose_dpkg(run).await,
        "apt-fix-broken" => diagnose_apt(run).await,
        _ => diagnose_dnf_cache(run).await,
    };
    if d["state"] == "ok" {
        Ok(json!({ "diagnostic": d["id"], "state": "ok" }))
    } else {
        Err(format!(
            "{} is still {} after the repair",
            d["id"].as_str().unwrap_or_default(),
            d["state"].as_str().unwrap_or_default()
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn res(code: i32, stdout: &str, stderr: &str) -> CommandResult {
        CommandResult {
            ok: code == 0,
            code,
            stdout: stdout.into(),
            stderr: stderr.into(),
        }
    }

    #[test]
    fn dpkg_audit_tells_configuration_from_reinstall() {
        assert_eq!(parse_dpkg_audit(&res(0, "", "")), Ok(None));
        let configure = "The following packages have been unpacked but not yet configured.\nThey must be configured using dpkg --configure or the configure\nmenu option in dselect for them to work:\n nginx    small, powerful web server\n libfoo1:amd64 library\n";
        assert_eq!(
            parse_dpkg_audit(&res(0, configure, "")),
            Ok(Some((vec!["libfoo1:amd64".into(), "nginx".into()], false)))
        );
        let reinstall = "The following packages are in a mess due to serious problems during\ninstallation.  They must be reinstalled for them (and any packages\nthat depend on them) to function properly:\n curl  tool\n";
        assert_eq!(
            parse_dpkg_audit(&res(0, reinstall, "")),
            Ok(Some((vec![], true)))
        );
        assert_eq!(
            parse_dpkg_audit(&res(2, "", "E: Could not get lock /var/lib/dpkg/lock")),
            Err("locked")
        );
    }

    #[test]
    fn apt_check_and_simulation_are_parsed_strictly() {
        assert_eq!(
            parse_apt_check(&res(0, "Reading package lists...\n", "")),
            Ok(None)
        );
        let broken = res(
            100,
            "The following packages have unmet dependencies:\n php8.3-fpm : Depends: php8.3-common but it is not installed\n",
            "E: Unmet dependencies. Try 'apt --fix-broken install'\n",
        );
        assert_eq!(
            parse_apt_check(&broken),
            Ok(Some(vec!["php8.3-fpm".into()]))
        );
        let sim = res(
            0,
            "Inst php8.3-common (8.3.1 Debian:12)\nRemv old-pkg [1.0]\nConf php8.3-common (8.3.1 Debian:12)\n1 upgraded, 1 newly installed, 1 to remove and 0 not upgraded.\n",
            "",
        );
        let lists = parse_apt_simulation(&sim).unwrap();
        assert_eq!(
            lists,
            [
                vec!["php8.3-common".to_owned()],
                vec!["old-pkg".to_owned()],
                vec!["php8.3-common".to_owned()]
            ]
        );
        let bad_count = res(
            0,
            "Remv a [1]\n0 upgraded, 0 newly installed, 2 to remove and 0 not upgraded.\n",
            "",
        );
        assert_eq!(parse_apt_simulation(&bad_count), Err("malformed"));
        assert_eq!(
            parse_apt_simulation(&res(100, "", "E: Unable to correct problems")),
            Err("unresolvable")
        );
    }

    #[test]
    fn reviewed_package_set_must_still_match_at_dispatch() {
        let preview = |name: &str| {
            ready_preview(
                "apt-fix-broken",
                "apt-simulation",
                [vec![name.into()], vec![], vec![]],
                String::new(),
            )
        };
        let original = preview("a");
        let body = json!({"expectedPlanRevision":original["revision"]});
        assert!(plan(&original, &body).is_ok());
        assert!(plan(&preview("b"), &body).is_err());
    }

    #[test]
    fn removals_need_the_exact_fingerprint() {
        let preview = ready_preview(
            "apt-fix-broken",
            "apt-simulation",
            [vec![], vec!["old-pkg".into()], vec![]],
            String::new(),
        );
        assert!(plan(&preview, &json!({})).is_err());
        let fp = preview["removalFingerprint"].clone();
        assert!(
            plan(
                &preview,
                &json!({ "acceptRemovals": true, "expectedRemovals": "x" })
            )
            .is_err()
        );
        let p = plan(
            &preview,
            &json!({ "acceptRemovals": true, "expectedRemovals": fp }),
        )
        .unwrap();
        assert_eq!(p.kind, "repair.apt-fix-broken");
        assert!(!p.steps[0].argv.contains(&"--no-remove".to_owned()));
        let keep = ready_preview(
            "apt-fix-broken",
            "apt-simulation",
            [vec!["a".into()], vec![], vec![]],
            String::new(),
        );
        assert!(
            plan(&keep, &json!({})).unwrap().steps[0]
                .argv
                .ends_with(&["--no-remove".to_owned()])
        );
        let conf = ready_preview(
            "dpkg-configure",
            "dpkg-audit",
            [vec![], vec![], vec!["nginx".into()]],
            String::new(),
        );
        assert_eq!(
            plan(&conf, &json!({})).unwrap().steps[0].argv,
            argv(&DPKG_CONFIGURE)
        );
    }

    #[test]
    fn requests_name_the_live_revision() {
        assert_eq!(
            check_request(
                &json!({ "repairId": "dpkg-configure", "expectedRevision": "r1" }),
                "r1"
            )
            .unwrap(),
            "dpkg-configure"
        );
        assert_eq!(
            check_request(
                &json!({ "repairId": "dpkg-configure", "expectedRevision": "r0" }),
                "r1"
            )
            .unwrap_err()
            .code,
            ErrorCode::Conflict
        );
        assert!(
            check_request(
                &json!({ "repairId": "rm-rf", "expectedRevision": "r1" }),
                "r1"
            )
            .is_err()
        );
    }

    #[test]
    fn drift_reports_problems_and_evidence_is_bounded() {
        let report = DriftReport {
            has_drift: true,
            manifest_missing: false,
            generation_id: Some(4),
            managed_files: 0,
            items: vec![],
            not_applied: None,
        };
        let d = diagnose_drift(Some(&report));
        assert_eq!(
            (d["state"].as_str(), d["repair"]["available"].as_bool()),
            (Some("problem"), Some(true))
        );
        assert_eq!(diagnose_drift(None)["state"], "unavailable");
        assert_eq!(bounded_evidence(&["a\u{1b}[31mred\u{202e}x"]), "aredx");
        assert!(bounded_evidence(&[&"x".repeat(9000)]).ends_with("[truncated]"));
    }
}
