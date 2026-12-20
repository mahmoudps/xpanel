//! Every source becomes the same inspected archive. A plain Linux site contributes only its
//! web root and explicitly selected SQL dumps, never the owner's shell files or credentials.

use super::*;

pub(super) enum Method<'a> {
    Full,
    Tar,
    Rsync,
    Site {
        uid: u32,
        domain: &'a str,
        databases: Vec<&'a str>,
    },
    /// The source panel's own account backup; `account` is its name there.
    Panel {
        panel: &'a str,
        account: &'a str,
    },
}

/// The panels whose own backup tool is run. cPanel and plain servers have their own methods.
pub(super) const BACKUP_PANELS: [&str; 4] = ["directadmin", "plesk", "hestia", "cyberpanel"];

/// Plesk and CyberPanel name an account by its domain; the others have logins.
pub(super) fn named_by_domain(panel: &str) -> bool {
    matches!(panel, "plesk" | "cyberpanel")
}

/// Whether `name` can be an account of `panel`.
pub(super) fn is_panel_account(panel: &str, name: &str) -> bool {
    if named_by_domain(panel) {
        return xpanel_os::validate::is_domain_name(name);
    }
    (1..=32).contains(&name.len())
        && name.starts_with(|c: char| c.is_ascii_alphanumeric())
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.'))
}

impl<'a> Method<'a> {
    pub(super) fn parse(user: &str, body: &'a Value, sync: bool) -> Result<Self> {
        match body["method"].as_str() {
            Some("site") => {
                let site = &body["site"];
                let uid = site["uid"]
                    .as_u64()
                    .filter(|n| (1000..65534).contains(n))
                    .ok_or_else(|| invalid("the source site owner is invalid"))?
                    as u32;
                xpanel_core::validation::validate_username(user)?;
                let domain = site["domain"]
                    .as_str()
                    .filter(|d| xpanel_os::validate::is_domain_name(d))
                    .ok_or_else(|| invalid("the source site domain is invalid"))?;
                let dbs = site["databases"]
                    .as_array()
                    .filter(|dbs| dbs.len() <= 100)
                    .ok_or_else(|| invalid("the source database selection is invalid"))?;
                let mut databases = Vec::new();
                for db in dbs {
                    let name = db
                        .as_str()
                        .filter(|name| {
                            xpanel_core::validation::assert_db_name_owned(user, name).is_ok()
                                && !databases.contains(name)
                        })
                        .ok_or_else(|| invalid("the source database selection is invalid"))?;
                    databases.push(name);
                }
                Ok(Self::Site {
                    uid,
                    domain,
                    databases,
                })
            }
            Some("panel") if sync => Err(invalid(
                "this panel only makes whole account backups; transfer the account again to a new import",
            )),
            Some("panel") => {
                let panel = body["panel"]
                    .as_str()
                    .filter(|p| BACKUP_PANELS.contains(p))
                    .ok_or_else(|| invalid("the source panel is invalid"))?;
                let account = body["sourceAccount"]
                    .as_str()
                    .filter(|a| is_panel_account(panel, a))
                    .ok_or_else(|| invalid("the source account is invalid"))?;
                Ok(Self::Panel { panel, account })
            }
            // A final sync always sends the delta, even after a full archive or rsync.
            None | Some("pkgacct" | "rsync" | "tar") if sync => Ok(Self::Tar),
            Some("pkgacct") => Ok(Self::Full),
            Some("rsync") => Ok(Self::Rsync),
            Some("tar") => Ok(Self::Tar),
            _ => Err(invalid("the transfer method is invalid")),
        }
    }

    pub(super) fn package_command<'c>(&self, user: &'c str, dir: &'c str) -> Vec<&'c str> {
        let mut cmd = vec![NICE, "-n", "19", IONICE, "-c", "3", PKGACCT, "--skipbwdata"];
        if !matches!(self, Self::Full) {
            cmd.push("--skiphomedir");
        }
        cmd.extend([user, dir]);
        cmd
    }
}

// Input reaches the remote shell only as individually checked words. Recheck the named
// account's numeric owner and directory before dumping any of its selected databases.
pub(super) const SITE_EXPORT: &str = r#"
set -eu
umask 077
export PATH=/usr/sbin:/usr/bin:/sbin:/bin LC_ALL=C
user=$1 uid=$2 domain=$3 dir=$4
shift 4
home="/home/$user"
site="$home/public_html"
[ "$(id -u -- "$user")" = "$uid" ]
[ -d "$site" ] && [ ! -L "$home" ] && [ ! -L "$site" ] || exit 1
[ "$(stat -c %u -- "$home")" = "$uid" ]
[ "$(stat -c %u -- "$site")" = "$uid" ]
cd "$dir"
top="cpmove-$user"
mkdir -p "$top/cp" "$top/mysql"
printf 'DNS=%s\n' "$domain" > "$top/cp/$user"
dump=/usr/bin/mariadb-dump
if [ ! -x "$dump" ]; then dump=/usr/bin/mysqldump; fi
for db in "$@"; do
    "$dump" --protocol=socket --single-transaction --quick --hex-blob --skip-lock-tables "$db" > "$top/mysql/$db.sql"
    test -s "$top/mysql/$db.sql"
done
tar --create --gzip --file="$top.tar.gz" -- "$top"
"#;

/// Runs the source panel's own backup of one account and moves the archive to the private export
/// folder. The archive's reader tells its packing from its bytes, so one name serves all.
///
/// HestiaCP has one backup folder and drops its oldest archive at the package's limit: an account
/// at that limit is refused, and the record of the moved archive is removed again. CyberPanel
/// writes below the site's home, which its owner controls, so the file is checked after the move.
pub(super) const PANEL_EXPORT: &str = r#"
set -eu
umask 077
export PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin LC_ALL=C
panel=$1 account=$2 dir=$3 out=$4
made=$dir/export
mkdir "$made"
: > "$dir/start"
one() {
    [ "$#" -eq 1 ] || { echo "the panel made $# archives" >&2; exit 1; }
    mv -- "$1" "$out"
}
newer() { find "$1" -maxdepth 1 -type f -name "$2" -newer "$dir/start"; }
case "$panel" in
directadmin)
    /usr/local/directadmin/directadmin admin-backup "--destination=$made" "--user=$account" >&2
    one "$made"/*
    ;;
plesk)
    /usr/sbin/plesk bin pleskbackup --domains-name "$account" "--output-file=$made/export.tar" >&2
    one "$made"/*
    ;;
cyberpanel)
    /usr/bin/cyberpanel createBackup --domainName "$account" >&2
    one $(newer "/home/$account/backup" "backup-$account-*.tar.gz")
    ;;
hestia)
    export HESTIA=/usr/local/hestia
    kept() { find /backup -maxdepth 1 -type f -name "$account.[0-9]*.tar" | wc -l; }
    limit=$(sed -n "s/^BACKUPS='\([0-9]*\)'.*/\1/p" "$HESTIA/data/users/$account/user.conf")
    records=$(grep -c "^BACKUP='" "$HESTIA/data/users/$account/backup.conf" || :)
    grep -q "^BACKUP_SYSTEM='local'" "$HESTIA/conf/hestia.conf"
    if [ "$(kept)" -ge "$limit" ] || [ "${records:-0}" -ge "$limit" ]; then
        echo "the account is at its backup limit" >&2
        exit 1
    fi
    "$HESTIA/bin/v-backup-user" "$account" no >&2
    archive=$(newer /backup "$account.[0-9]*.tar")
    one $archive
    "$HESTIA/bin/v-delete-user-backup" "$account" "${archive##*/}" >&2
    ;;
*) exit 1 ;;
esac
[ -f "$out" ] && [ ! -L "$out" ] && [ -s "$out" ]
"#;

// Receive in a per-job service, never in the account's live home. The private temporary
// tree vanishes with the service. Only its tar stream enters the import reader.
const RECEIVE: &str = r#"
set -eu
export PATH=/usr/sbin:/usr/bin:/sbin:/bin LC_ALL=C
dir=$(mktemp -d /var/tmp/transfer.XXXXXXXX)
transport="/usr/bin/ssh -F /dev/null -i $CREDENTIALS_DIRECTORY/key -o BatchMode=yes -o IdentitiesOnly=yes -o StrictHostKeyChecking=yes -o UpdateHostKeys=no -o GlobalKnownHostsFile=/dev/null -o UserKnownHostsFile=$CREDENTIALS_DIRECTORY/hosts -o ConnectTimeout=20 -p $1"
/usr/bin/rsync --recursive --times --links --safe-links --one-file-system --perms --chmod=Du+rwx,Fu+r --no-owner --no-group --no-devices --no-specials --protect-args --timeout=300 --rsync-path="/usr/bin/nice -n 19 /usr/bin/ionice -c 3 /usr/bin/rsync" -e "$transport" -- "root@$2:$3/" "$dir/" </dev/null >/dev/null
exec /usr/bin/tar --create --gzip --one-file-system --numeric-owner --directory="$dir" "--transform=s,^\\.,cpmove-$4/homedir,rh" -- .
"#;

pub(super) fn home_command(
    method: &Method<'_>,
    source: &Source,
    known_hosts: &Path,
    home: &str,
    user: &str,
    changed_since: Option<u64>,
) -> (Vec<String>, Option<&'static str>) {
    if matches!(method, Method::Rsync) {
        let argv = [
            "/usr/bin/systemd-run",
            "--quiet",
            "--wait",
            "--pipe",
            "--collect",
            "--property=DynamicUser=yes",
            "--property=PrivateTmp=yes",
            "--property=ProtectHome=yes",
            "--property=ProtectSystem=strict",
            "--property=PrivateDevices=yes",
            "--property=NoNewPrivileges=yes",
            "--property=RuntimeMaxSec=7200",
            "--property=UMask=0077",
            "--property=Nice=19",
            "--property=IOSchedulingClass=idle",
            &format!("--property=LoadCredential=key:{TRANSFER_SSH_KEY}"),
            &format!("--property=LoadCredential=hosts:{}", known_hosts.display()),
            "--",
            "/bin/sh",
            "-s",
            "--",
            &source.port.to_string(),
            &source.host,
            home,
            user,
        ]
        .map(str::to_owned)
        .to_vec();
        return (argv, Some(RECEIVE));
    }
    let mut remote = vec![NICE, "-n", "19", IONICE, "-c", "3"];
    let (parent, base, mapped) = if matches!(method, Method::Site { .. }) {
        remote.extend(["/usr/sbin/runuser", "-u", user, "--"]);
        (
            home,
            "public_html",
            format!("cpmove-{user}/homedir/public_html"),
        )
    } else {
        let (parent, base) = home.rsplit_once('/').unwrap_or_default();
        (parent, base, format!("cpmove-{user}/homedir"))
    };
    remote.extend([
        TAR,
        "--create",
        "--gzip",
        "--one-file-system",
        "--numeric-owner",
    ]);
    let newer = changed_since.map(|t| format!("--newer-mtime=@{t}"));
    remote.extend(newer.as_deref());
    let transform = format!("'--transform=s,^{base},{mapped},rh'");
    let directory = format!("--directory={parent}");
    remote.extend([directory.as_str(), transform.as_str(), "--", base]);
    (ssh_argv(source, known_hosts, &remote), None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_sites_only_take_named_databases_under_their_prefix() {
        let mut body = json!({"method":"site", "site":{"uid":1002,"domain":"bob.example.test","databases":["bob_shop"]}});
        assert!(Method::parse("bob", &body, false).is_ok());
        for bad in [
            json!(["dave_shop"]),
            json!(["bob_shop", "bob_shop"]),
            json!(["bob_a;id"]),
            json!(["mysql"]),
        ] {
            body["site"]["databases"] = bad;
            assert!(Method::parse("bob", &body, false).is_err());
        }
        body["site"]["databases"] = json!([]);
        body["site"]["domain"] = json!("bob.test;id");
        assert!(Method::parse("bob", &body, false).is_err());
        assert!(Method::parse("bob", &json!({}), false).is_err());
    }

    #[test]
    fn a_panel_backup_names_its_account_as_the_panel_does() {
        let body = |panel: &str, account: &str| json!({"method":"panel", "panel":panel, "sourceAccount":account});
        for (panel, account) in [
            ("hestia", "bob.smith"),
            ("directadmin", "bob"),
            ("plesk", "shop.example.test"),
            ("cyberpanel", "shop.example.test"),
        ] {
            assert!(Method::parse("bob", &body(panel, account), false).is_ok());
            assert!(Method::parse("bob", &body(panel, account), true).is_err());
            assert!(PANEL_EXPORT.contains(&format!("\n{panel})\n")));
        }
        for (panel, account) in [
            ("cpanel", "bob"),
            ("hestia", "--all"),
            ("directadmin", "bob;id"),
            ("plesk", "bob"),
            ("cyberpanel", "shop.example.test$(id)"),
        ] {
            assert!(Method::parse("bob", &body(panel, account), false).is_err());
        }
    }

    #[test]
    fn the_reviewed_method_controls_both_parts_and_sync_always_takes_a_delta() {
        let source = Source {
            host: "source.example.test".to_owned(),
            port: 2222,
        };
        assert!(
            !Method::Full
                .package_command("bob", "/root/path")
                .contains(&"--skiphomedir")
        );
        assert!(
            Method::Rsync
                .package_command("bob", "/root/path")
                .contains(&"--skiphomedir")
        );
        let known = Path::new("/root/pin");
        let (argv, script) = home_command(&Method::Rsync, &source, known, "/home/bob", "bob", None);
        assert!(argv.contains(&"--property=DynamicUser=yes".to_owned()));
        assert!(script.unwrap().contains("StrictHostKeyChecking=yes"));
        let body = json!({"method":"pkgacct"});
        let sync = Method::parse("bob", &body, true).unwrap();
        let (argv, script) = home_command(&sync, &source, known, "/home/bob", "bob", Some(145));
        assert!(script.is_none());
        assert!(argv.contains(&"--newer-mtime=@145".to_owned()));
        let site = Method::Site {
            uid: 1002,
            domain: "bob.example.test",
            databases: vec![],
        };
        let (argv, _) = home_command(&site, &source, known, "/home/bob", "bob", None);
        assert!(argv.ends_with(&["--".to_owned(), "public_html".to_owned()]));
        assert!(argv.join(" ").contains("/usr/sbin/runuser -u bob --"));
    }
}
