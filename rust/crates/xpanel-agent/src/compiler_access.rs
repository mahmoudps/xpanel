//! Compiler Access: when restricted, the C and C++ compilers, assemblers and linkers are
//! `0750 root:xpanel-compilers`, so only root and the granted accounts run them. Package updates
//! reinstall them as `0755 root:root`, so one idempotent script runs from every reconcile and from
//! the package manager (`docs/decisions/2026-11-06-compiler-access.md`).

use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::Path;

use serde_json::{Value, json};
use xpanel_core::{Account, AccountStatus, OsFamily, Result, ShellAccess};
use xpanel_state::SecCompilerAccessPolicy;
use xpanel_state::types::SecRecord;

use crate::dns_host::HostRun;
use crate::executor::HostAction;
use crate::reconciler::RenderedConfigFile;
use crate::state_store::read_json_if_exists;

const GROUP: &str = "xpanel-compilers";
const SCRIPT: &str = "/usr/local/sbin/xpanel-compiler-access";
/// dpkg runs its hook after every dpkg run; the dnf plugin after matching packages change.
const DPKG_HOOK: &str = "/etc/dpkg/dpkg.cfg.d/xpanel-compiler-access";
const DNF_HOOK: &str = "/etc/dnf/plugins/post-transaction-actions.d/xpanel-compiler-access.action";
/// Removing the dnf plugin leaves its action directory while our action is in it, so the
/// plugin's own configuration file is what proves the plugin is installed.
const DNF_PLUGIN: &str = "/etc/dnf/plugins/post-transaction-actions.conf";
/// The commands whose effective permissions the view reports.
const COMMANDS: [&str; 6] = ["gcc", "cc", "c++", "g++", "as", "ld"];

pub fn read(root: &Path) -> Result<Option<SecCompilerAccessPolicy>> {
    let rel = xpanel_state::paths::server_file("compiler-access.json");
    Ok(
        read_json_if_exists::<SecRecord<SecCompilerAccessPolicy>>(&root.join(rel))?
            .map(|saved| saved.policy),
    )
}

/// The granted accounts in the compiler group, sorted by name, and the granted ones a jailed
/// shell keeps out.
fn members<'a>(
    policy: &SecCompilerAccessPolicy,
    accounts: &'a [Account],
) -> (Vec<&'a str>, Vec<&'a str>) {
    let mut granted: Vec<&Account> = accounts
        .iter()
        .filter(|a| a.status != AccountStatus::Terminating && policy.account_ids.contains(&a.id))
        .collect();
    granted.sort_by(|a, b| a.username.cmp(&b.username));
    let (jailed, open): (Vec<&Account>, Vec<&Account>) = granted
        .into_iter()
        .partition(|a| a.shell == ShellAccess::Jailed);
    let names = |list: Vec<&'a Account>| list.into_iter().map(|a| a.username.as_str()).collect();
    (names(open), names(jailed))
}

/// Debian installs the drivers as `<triplet>-gcc-<N>` behind symlinks, EL as plain names and
/// `<triplet>-redhat-linux-*` hard links.
fn binary_globs() -> String {
    let mut globs: Vec<String> = [
        "gcc",
        "gcc-[0-9]*",
        "cc",
        "c++",
        "g++",
        "g++-[0-9]*",
        "as",
        "ld",
        "ld.bfd",
        "ld.gold",
    ]
    .map(|name| format!("/usr/bin/{name}"))
    .to_vec();
    for triplet in ["linux-gnu", "redhat-linux"] {
        for name in [
            "gcc",
            "gcc-[0-9]*",
            "g++",
            "g++-[0-9]*",
            "c++",
            "as",
            "ld",
            "ld.bfd",
            "ld.gold",
        ] {
            globs.push(format!("/usr/bin/*-{triplet}-{name}"));
        }
    }
    globs.join(" ")
}

/// Only regular files change, so a symlink never redirects a chmod, and opening the compilers
/// gives back only files this script restricted.
fn script(restricted: bool, members: &[&str]) -> String {
    let each = |test: String, change: &str| {
        format!(
            "for f in {}; do\n  [ -f \"$f\" ] && [ ! -L \"$f\" ] || continue\n  {test} continue\n  {change} || status=1\ndone\n",
            binary_globs()
        )
    };
    let body = if restricted {
        format!(
            "getent group {GROUP} >/dev/null 2>&1 || groupadd -r {GROUP} || status=1\n\
             [ \"${{1-}}\" = --hook ] || gpasswd -M '{}' {GROUP} >/dev/null || status=1\n{}",
            members.join(","),
            each(
                format!("[ \"$(stat -c %u:%G:%a \"$f\")\" = 0:{GROUP}:750 ] &&"),
                &format!("chown root:{GROUP} \"$f\" && chmod 0750 \"$f\""),
            )
        )
    } else {
        format!(
            "{}[ \"$status\" != 0 ] || ! getent group {GROUP} >/dev/null 2>&1 || groupdel {GROUP} >/dev/null 2>&1 || true\n",
            each(
                format!("[ \"$(stat -c %G \"$f\")\" = {GROUP} ] ||"),
                "chown root:root \"$f\" && chmod 0755 \"$f\"",
            )
        )
    };
    format!(
        "#!/bin/sh\n\
         # Managed by xPanel: Compiler Access, {}.\n\
         PATH=/usr/sbin:/usr/bin:/sbin:/bin\n\
         status=0\n\
         {body}\
         # A failing hook fails the whole package transaction, so the hook never reports an error.\n\
         [ \"${{1-}}\" = --hook ] && exit 0\n\
         exit \"$status\"\n",
        if restricted {
            "restricted to root and the granted accounts"
        } else {
            "open to every user"
        }
    )
}

fn root_file(path: &str, content: String, mode: u32) -> RenderedConfigFile {
    RenderedConfigFile {
        path: path.into(),
        content,
        mode,
        owner: "root".into(),
        group: "root".into(),
    }
}

/// The package manager runs our hook here: always for dpkg, on EL only with the dnf plugin.
fn hook_path(family: OsFamily, present: impl Fn(&str) -> bool) -> (&'static str, bool) {
    match family {
        OsFamily::Debian => (DPKG_HOOK, present("/etc/dpkg/dpkg.cfg.d")),
        OsFamily::Rhel => (DNF_HOOK, present(DNF_PLUGIN)),
    }
}

/// The script, its package hook while restricted, and the run that applies it. Nothing when the
/// policy was never saved: the distribution's permissions stay untouched.
pub fn compile(
    root: &Path,
    family: OsFamily,
    accounts: &[Account],
    files: &mut Vec<RenderedConfigFile>,
    post_actions: &mut Vec<HostAction>,
) -> Result<()> {
    let Some(policy) = read(root)? else {
        return Ok(());
    };
    let (members, _) = members(&policy, accounts);
    files.push(root_file(
        SCRIPT,
        script(policy.restricted, &members),
        0o700,
    ));
    let (hook, available) = hook_path(family, |p| Path::new(p).exists());
    if policy.restricted && available {
        let run = format!("{SCRIPT} --hook");
        let content = match family {
            OsFamily::Debian => format!(
                "# Managed by xPanel: re-applies Compiler Access after every dpkg run.\n\
                 post-invoke=\"if [ -x {SCRIPT} ]; then {run}; fi\"\n"
            ),
            OsFamily::Rhel => format!(
                "# Managed by xPanel: re-applies Compiler Access after compiler packages change.\n\
                 gcc*:in:{run}\nbinutils*:in:{run}\n"
            ),
        };
        files.push(root_file(hook, content, 0o644));
    }
    post_actions.push(HostAction::Exec {
        argv: vec![SCRIPT.to_owned()],
        run_as_user: None,
    });
    Ok(())
}

/// Owner, group and mode of one command, following its symlinks.
#[derive(Debug, Clone, Copy)]
struct Facts {
    uid: u32,
    gid: u32,
    mode: u32,
}

fn stat(path: &str) -> Option<Facts> {
    let meta = std::fs::metadata(path).ok()?;
    Some(Facts {
        uid: meta.uid(),
        gid: meta.gid(),
        mode: meta.permissions().mode() & 0o7777,
    })
}

/// The group, each compiler's effective permissions and the package hook, as the host has them.
pub async fn observe(
    host: &impl HostRun,
    family: OsFamily,
    policy: Option<&SecCompilerAccessPolicy>,
    accounts: &[Account],
) -> Value {
    let entry = host
        .run(vec!["/usr/bin/getent".into(), "group".into(), GROUP.into()])
        .await;
    let commands: Vec<(&str, Option<Facts>)> = COMMANDS
        .iter()
        .map(|name| (*name, stat(&format!("/usr/bin/{name}"))))
        .collect();
    describe(
        family,
        policy,
        accounts,
        entry.ok.then_some(entry.stdout.as_str()),
        &commands,
        |p| Path::new(p).exists(),
    )
}

fn describe(
    family: OsFamily,
    policy: Option<&SecCompilerAccessPolicy>,
    accounts: &[Account],
    group: Option<&str>,
    commands: &[(&str, Option<Facts>)],
    present: impl Fn(&str) -> bool,
) -> Value {
    let fields: Vec<&str> = group.unwrap_or_default().trim().split(':').collect();
    let (gid, mut in_group): (Option<u32>, Vec<&str>) = match fields[..] {
        [GROUP, _, gid, list] => (
            gid.parse().ok(),
            list.split(',').filter(|n| !n.is_empty()).collect(),
        ),
        _ => (None, Vec::new()),
    };
    in_group.sort_unstable();
    let restricted = |f: &Facts| f.uid == 0 && Some(f.gid) == gid && f.mode & 0o777 == 0o750;
    let (hook, available) = hook_path(family, &present);
    let installed = present(hook);
    let found: Vec<bool> = commands
        .iter()
        .filter_map(|(_, f)| f.as_ref().map(restricted))
        .collect();
    let (expected, excluded) = policy.map(|p| members(p, accounts)).unwrap_or_default();
    let application = match policy {
        None => "unmanaged",
        Some(p) if p.restricted => {
            if found.iter().all(|r| *r) && in_group == expected && installed == available {
                "applied"
            } else {
                "drift"
            }
        }
        Some(_) if found.iter().any(|r| *r) || installed => "drift",
        Some(_) => "applied",
    };
    json!({
        "application": application,
        "members": in_group,
        "excluded": excluded,
        "commands": commands.iter().map(|(name, f)| json!({
            "name": name,
            "present": f.is_some(),
            "restricted": f.as_ref().map(restricted),
        })).collect::<Vec<_>>(),
        "hook": { "available": available, "installed": installed },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn account(user: &str, shell: &str) -> Account {
        serde_json::from_value(json!({
            "id": user, "username": user, "uid": 20001, "gid": 20001, "home": format!("/home/{user}"),
            "primaryDomain": format!("{user}.test"), "planId": "p", "ownerId": null, "status": "active",
            "suspendReason": null, "contactEmail": "a@a.test", "ipv4": "192.0.2.1",
            "shell": shell, "createdAt": "2026-12-01T00:00:00Z"
        }))
        .unwrap()
    }

    fn policy(restricted: bool) -> SecCompilerAccessPolicy {
        SecCompilerAccessPolicy {
            restricted,
            account_ids: vec!["bob".into(), "alice".into(), "gone".into()],
        }
    }

    #[test]
    fn the_script_restricts_and_gives_back_and_parses() {
        let run = |text: &str| {
            let dir = crate::test_dir::TestDir::new("xpanel-compilers");
            let file = dir.join("s.sh");
            std::fs::write(&file, text).unwrap();
            std::process::Command::new("/bin/sh")
                .arg("-n")
                .arg(&file)
                .status()
                .unwrap()
                .success()
        };
        let closed = script(true, &["alice", "bob"]);
        assert!(run(&closed), "{closed}");
        assert!(closed.contains("gpasswd -M 'alice,bob' xpanel-compilers"));
        assert!(closed.contains("chmod 0750"));
        let open = script(false, &[]);
        assert!(run(&open), "{open}");
        assert!(open.contains("= xpanel-compilers ] || continue"));
        assert!(open.contains("chmod 0755") && !open.contains("groupadd"));
    }

    #[test]
    fn the_applied_state_needs_the_files_the_group_and_the_hook() {
        let accounts = [account("bob", "none"), account("alice", "jailed")];
        let held = Facts {
            uid: 0,
            gid: 990,
            mode: 0o750,
        };
        let stock = Facts {
            uid: 0,
            gid: 0,
            mode: 0o755,
        };
        let entry = Some("xpanel-compilers:x:990:bob\n");
        let view = |policy: Option<&SecCompilerAccessPolicy>, group, facts, hook: bool| {
            describe(
                OsFamily::Debian,
                policy,
                &accounts,
                group,
                &[("gcc", Some(facts)), ("cc", None)],
                |p| p == "/etc/dpkg/dpkg.cfg.d" || hook,
            )
        };
        let closed = policy(true);
        let on = view(Some(&closed), entry, held, true);
        assert_eq!(on["application"], "applied");
        assert_eq!(on["excluded"], json!(["alice"]));
        assert_eq!(
            view(Some(&closed), entry, stock, true)["application"],
            "drift"
        );
        assert_eq!(
            view(Some(&closed), entry, held, false)["application"],
            "drift"
        );
        assert_eq!(
            view(Some(&closed), None, held, true)["application"],
            "drift"
        );
        let open = policy(false);
        assert_eq!(
            view(Some(&open), None, stock, false)["application"],
            "applied"
        );
        assert_eq!(
            view(Some(&open), entry, held, false)["application"],
            "drift"
        );
        assert_eq!(view(None, None, stock, false)["application"], "unmanaged");
    }
}
