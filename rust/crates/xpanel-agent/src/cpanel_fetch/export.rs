//! Every source becomes the same inspected archive. A folder of a server without a panel that no
//! web server there serves contributes only its web root and explicitly selected SQL dumps, never
//! the owner's shell files or credentials.

use std::sync::LazyLock;

use super::*;
use crate::cpanel_import::home_list::LIST;

pub(crate) enum Method<'a> {
    Tar,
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
    /// The account as it lies on the source panel's disk, with no backup packed there first.
    PanelStream {
        panel: &'a str,
        account: &'a str,
    },
}

/// The panels whose own backup tool is run. cPanel and plain servers have their own methods.
/// CyberPanel's tool is not run: its backup has no place for a site's forwarders, FTP accounts,
/// cron jobs and suspension, for the mail of its child domains or for what its database users
/// are granted.
const BACKUP_PANELS: [&str; 3] = ["directadmin", "plesk", "hestia"];

/// The panels whose accounts [`PANEL_STREAM`] can send. DirectAdmin's come from its own backup
/// only: no stream was measured against a DirectAdmin server.
/// `linux` is a server without a panel.
pub(super) const STREAM_PANELS: [&str; 5] = ["plesk", "hestia", "cyberpanel", "aapanel", "linux"];

/// Whether accounts of `panel` are fetched as its backup or as its stream.
pub(super) fn is_panel(panel: &str) -> bool {
    BACKUP_PANELS.contains(&panel) || STREAM_PANELS.contains(&panel)
}

/// Plesk, CyberPanel and aaPanel name an account by its domain; the others have logins.
pub(super) fn named_by_domain(panel: &str) -> bool {
    matches!(panel, "plesk" | "cyberpanel" | "aapanel")
}

/// Whether `name` can be an account of `panel`. On a server without a panel it is a login, or the
/// main domain of a folder that is no user's.
pub(super) fn is_panel_account(panel: &str, name: &str) -> bool {
    let domain = xpanel_os::validate::is_domain_name(name);
    if named_by_domain(panel) || (panel == "linux" && domain) {
        return domain;
    }
    (1..=32).contains(&name.len())
        && name.starts_with(|c: char| c.is_ascii_alphanumeric())
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.'))
}

impl<'a> Method<'a> {
    /// Where the source keeps the export until it is copied, and the mode of its folder there.
    /// DirectAdmin writes parts of a backup as the account, which passes through no folder of
    /// root's, so its backup goes to the disk of the homes.
    pub(super) fn export_place(&self) -> (&'static str, &'static str) {
        match self {
            Method::Panel {
                panel: "directadmin",
                ..
            } => ("/home", "711"),
            _ => ("/root", "700"),
        }
    }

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
            Some(method @ ("panel" | "panelStream")) => {
                let panel = body["panel"]
                    .as_str()
                    .filter(|p| is_panel(p))
                    .ok_or_else(|| invalid("the source panel is invalid"))?;
                let account = body["sourceAccount"]
                    .as_str()
                    .filter(|a| is_panel_account(panel, a))
                    .ok_or_else(|| invalid("the source account is invalid"))?;
                // A backup has no "changed since": a sync takes the stream, whichever way the
                // account first came. So does a panel whose own backup is never run.
                if method == "panel" && !sync && BACKUP_PANELS.contains(&panel) {
                    Ok(Self::Panel { panel, account })
                } else if STREAM_PANELS.contains(&panel) {
                    Ok(Self::PanelStream { panel, account })
                } else if sync {
                    Err(invalid(
                        "this panel only makes whole account backups; transfer the account again to a new import",
                    ))
                } else {
                    Err(invalid(
                        "accounts of this panel are transferred from its own backup only",
                    ))
                }
            }
            // A final sync always sends the delta, whichever way the account came.
            _ if sync => Ok(Self::Tar),
            Some("tar") => Ok(Self::Tar),
            _ => Err(invalid("the transfer method is invalid")),
        }
    }
}

/// The settings and databases of an account. Its home follows as a stream read by root: pkgacct
/// leaves out the files the account itself cannot read.
pub(super) fn package_command<'c>(user: &'c str, dir: &'c str) -> [&'c str; 11] {
    [
        NICE,
        "-n",
        "19",
        IONICE,
        "-c",
        "3",
        PKGACCT,
        "--skipbwdata",
        "--skiphomedir",
        user,
        dir,
    ]
}

// Input reaches the remote shell only as individually checked words. Recheck the named
// account's numeric owner and directory before dumping any of its selected databases.
pub(super) static SITE_EXPORT: LazyLock<String> = LazyLock::new(|| {
    with_dumps(
        r#"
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
@DUMP_DATABASE@
for db in "$@"; do
    dump_database "$db" --protocol=socket > "$top/mysql/$db.sql"
    test -s "$top/mysql/$db.sql"
done
tar --create --gzip --file="$top.tar.gz" -- "$top"
"#,
    )
});

/// How a script of ours dumps one database, with the options of every dump.
const DUMP_DATABASE: &str = r#"
# Writes database $1 to the output; the rest is how the client signs in. What that login may not read
# would end the whole dump: then the events stay out, and mysqldump names each routine it leaves out.
dump_database() {
    db=$1 left=
    shift
    set -- "$dump" "$@" @DUMP_OPTIONS@
    only="--no-create-info --no-data --skip-triggers --force"
    "$@" $only --skip-routines "$db" > /dev/null || left=--skip-events
    if ! "$@" $only --skip-events "$db" > "$dir/routines"; then
        left="$left --skip-routines"
        cat "$dir/routines"
    fi
    "$@" $left "$db"
}
"#;

/// Lists the sites of an aaPanel server, describes the one its argument names, or prints the
/// folder that one lies in.
pub(super) fn aapanel() -> String {
    include_str!("aapanel.py").replace("@NAMED_FILE@", NAMED_FILE)
}

/// Reads a file that a site's configuration names.
const NAMED_FILE: &str = include_str!("named_file.py");

/// `script` with [`DUMP_DATABASE`] and the options of every dump where it names them.
fn with_dumps(script: &str) -> String {
    script
        .replace("\n@DUMP_DATABASE@\n", DUMP_DATABASE)
        .replace("@AAPANEL@", &aapanel())
        .replace("@NAMED_FILE@", NAMED_FILE)
        .replace("@DUMP_OPTIONS@", &xpanel_os::db::DUMP_OPTIONS.join(" "))
}

/// Runs the source panel's own backup of one account and moves the archive to the private export
/// folder. The archive's reader tells its packing from its bytes, so one name serves all.
///
/// HestiaCP has one backup folder and drops its oldest archive at the package's limit: an account
/// at that limit is refused, and the record of the moved archive is removed again.
pub(super) const PANEL_EXPORT: &str = r#"
set -eu
umask 077
export PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin LC_ALL=C
panel=$1 account=$2 dir=$3 out=$4
made=$(mktemp -d "$dir/XXXXXXXXXXXX")
: > "$dir/start"
one() {
    [ "$#" -eq 1 ] || { echo "the panel made $# archives" >&2; exit 1; }
    mv -- "$1" "$out"
}
newer() { find "$1" -maxdepth 1 -type f -name "$2" -newer "$dir/start"; }
case "$panel" in
directadmin)
    # The account passes through; nobody else knows the name, and no folder above lists it.
    chmod 711 "$made"
    failed=
    said=$(umask 022; /usr/local/directadmin/directadmin admin-backup "--destination=$made" "--user=$account" 2>&1) || failed=yes
    archive=$(find "$made" -type f \( -name "*.*.$account.tar.zst" -o -name "*.*.$account.tar.gz" \
        -o -name "*.*.$account.tar" \))
    # A backup it could not write ends with 0 too: only the archive tells, and what it said why.
    if [ -n "$failed" ] || [ -z "$archive" ]; then
        printf 'no archive was made: %s\n' "$(printf '%s\n' "$said" | tail -c 250)" >&2
        exit 1
    fi
    one $archive
    # What the server knows and this backup leaves out goes behind it as a tar of its own: the home,
    # what the web servers really serve, the PHP versions behind the numbers in the records.
    conf=$(/usr/local/directadmin/directadmin c 2>/dev/null) || conf=
    setting() { printf '%s\n' "$conf" | sed -n "s/^$1=//p" | head -n 1; }
    data=$(setting usersdir)
    data=${data:-./data/users}
    case $data in /*) ;; *) data=/usr/local/directadmin/${data#./} ;; esac
    data=$data/$account
    if [ -d "$data" ]; then
        known=$made/known/backup/server
        mkdir -p "$known"
        for f in httpd.conf nginx.conf openlitespeed.conf; do
            [ ! -f "$data/$f" ] || cp -- "$data/$f" "$known/"
        done
        awk -F: -v u="$account" '$1 == u' /etc/passwd > "$known/passwd"
        sed -n '/^php[0-9]_\(release\|mode\)=/p' /usr/local/directadmin/custombuild/options.conf \
            > "$known/options.conf" || :
        setting dkim_selector > "$known/dkim_selector"
        tar -C "$made/known" -cf "$made/known.tar" backup/server
        case $archive in
        *.zst) pack='zstd -qc' ;;
        *.gz) pack='gzip -c' ;;
        *) pack=cat ;;
        esac
        # DirectAdmin packs with a program of its own: without one here the backup goes alone.
        if command -v "${pack%% *}" >/dev/null; then
            $pack "$made/known.tar" > "$made/known.packed"
            cat "$made/known.packed" >> "$out"
        fi
    fi
    ;;
plesk)
    # Plesk's backup reads a site as its system user and leaves out what that user may not read.
    # The stream reads it as root and names what it leaves; the caller takes it when this fails.
    root=$(awk '$1 == "HTTPD_VHOSTS_D" { print $2; exit }' /etc/psa/psa.conf)
    root=${root:-/var/www/vhosts}/$account closed=
    if [ -d "$root" ]; then
        root=$(readlink -e -- "$root")
        owner=$(stat -c %U -- "$root")
        cd /
        closed=$(runuser -u "$owner" -- find "$root" -mindepth 1 -path "$root/logs" -prune -o \
            ! -type l \( ! -readable -o -type d ! -executable \) -print -quit 2>/dev/null) || :
    fi
    [ -z "$closed" ] || { echo "the site's user cannot read $closed" >&2; exit 1; }
    /usr/sbin/plesk bin pleskbackup --domains-name "$account" "--output-file=$made/export.tar" >&2
    one "$made"/*
    ;;
hestia)
    HESTIA=
    for base in $(sed -n "s/^export \(HESTIA\|VESTA\)=['\"]\{0,1\}\([^'\"]*\).*/\2/p" \
        /etc/profile.d/hestia.sh /etc/profile.d/vesta.sh 2>/dev/null || :) /usr/local/hestia /usr/local/vesta; do
        [ -n "$HESTIA" ] || [ ! -d "$base/data/users" ] || HESTIA=$base
    done
    export HESTIA
    settings=$HESTIA/conf/hestia.conf
    [ -f "$settings" ] || settings=$HESTIA/conf/vesta.conf
    backups=$(sed -n "s/^BACKUP='\([^']*\)'.*/\1/p" "$settings" | head -n 1)
    backups=${backups:-/backup}
    kept() { find "$backups" -maxdepth 1 -type f -name "$account.[0-9]*.tar" | wc -l; }
    limit=$(sed -n "s/^BACKUPS='\([0-9]*\)'.*/\1/p" "$HESTIA/data/users/$account/user.conf")
    records=$(grep -c "^BACKUP='" "$HESTIA/data/users/$account/backup.conf" || :)
    grep -q "^BACKUP_SYSTEM='local'" "$settings"
    if [ "$(kept)" -ge "$limit" ] || [ "${records:-0}" -ge "$limit" ]; then
        echo "the account is at its backup limit" >&2
        exit 1
    fi
    "$HESTIA/bin/v-backup-user" "$account" no >&2
    archive=$(newer "$backups" "$account.[0-9]*.tar")
    one $archive
    "$HESTIA/bin/v-delete-user-backup" "$account" "${archive##*/}" >&2
    ;;
*) exit 1 ;;
esac
[ -f "$out" ] && [ ! -L "$out" ] && [ -s "$out" ]
"#;

/// [`PANEL_STREAM`] for an account of a server without a panel, which `takes` what it lists.
pub(super) fn generic_stream(takes: &str) -> String {
    PANEL_STREAM.replacen("@GENERIC@\n", takes, 1)
}

/// The words that run [`PANEL_STREAM`]. `part` is what of the account it sends: `whole`,
/// `settings` for the records alone, `list` for the records and the names of the files, or
/// `named` for the whole with only the files whose names lie in `<dir>/names`.
pub(super) fn stream_command<'c>(
    panel: &'c str,
    account: &'c str,
    dir: &'c str,
    part: &'c str,
) -> [&'c str; 13] {
    [
        NICE,
        "-n",
        "19",
        IONICE,
        "-c",
        "3",
        "/bin/bash",
        "-s",
        "--",
        panel,
        account,
        dir,
        part,
    ]
}

/// Writes one account of a source panel to its output as a single gzip tar, with no backup
/// packed on the source first: the settings in the layout of that panel's own backup, a fresh
/// dump of each MariaDB or MySQL database, then the content folders as they lie on the disk.
/// Only the settings and the dumps are staged, in the private export folder, where `log` keeps
/// what the script and the panel's tools say.
///
/// Each panel's settings are taken the way its own backup takes them: HestiaCP's from the
/// account's records as `v-backup-user` copies them, Plesk's with `pleskbackup -c`, CyberPanel's
/// with its `prepareBackupMeta` (no status file, no backup record) and `createDatabaseBackup`.
/// `pleskbackup` keeps its working files in Plesk's own dump folders while it runs; CyberPanel
/// writes its description in `/tmp` first, and its dump options file when it has none yet.
///
/// A stream also carries what the server holds and the panel's backup leaves out. Every dump has
/// the database's routines and events. HestiaCP's has `hestia/grants.sql` and
/// `hestia/grants-auth.json`: every account granted one of the databases with all it is granted
/// and its stored password, as cPanel's `mysql.sql` and `mysql.sql-auth.json` hold them; and each
/// site's server files, whose PHP-FPM socket names the version behind a pool template.
/// CyberPanel's has `stream.json` (the site's suspension, its user's crontab, its FTP accounts,
/// mail forwardings and pipes, the mailboxes of its child domains, its DNS records with their
/// times, and `SHOW GRANTS` of every database account) and `child-vmail/<domain>`, the mail folders of those child domains; its
/// `meta.xml` comes without the owner's key to the old panel's API.
///
/// With `part` = `settings` (the in-place read) the output holds the settings alone: no dump
/// and no content folder. The name of each database a dump would have been made of goes to
/// `$dir/databases`, one a line; `$dir/members` and `$dir/vhost` (Plesk), `$dir/excluded`,
/// `$dir/childmail` and `$dir/certificates` (CyberPanel) are written as for a stream, and the
/// caller reads the content where it lies.
///
/// A sync runs it twice. `list` adds to those settings the file `listing`: one line a file, as
/// tar itself names what the whole stream would hold, with the options that pack it. `named` then
/// sends fresh settings and dumps, and of the content the names the caller put in `$dir/names`.
///
/// The body is one function, called with no input: the script itself arrives on the input.
pub(super) static PANEL_STREAM: LazyLock<String> = LazyLock::new(|| {
    with_dumps(
        r#"
main() {
set -euo pipefail
umask 077
export PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin LC_ALL=C
panel=$1 account=$2 dir=$3 part=$4
mkdir -p "$dir"
export TMPDIR=$dir
exec 3>&1 4>&2 >"$dir/log" 2>&1
fail() { echo "$*" >&2; exit 1; }
# A name the panel's records give becomes one path segment, a database name also a file name.
plain() { case $1 in ''|.*|-*|*/*|*[[:space:][:cntrl:]]*) fail "the panel records hold the name $1" ;; esac; }
named() { case $1 in ''|[-.]*|*[!A-Za-z0-9_.-]*) fail "database $1 cannot be dumped by name" ;; esac; }
# Whether root may read a file below a home: no link on the way that somebody else made.
roots_way() {
    local at=$1
    while [ "$at" != / ] && [ "$at" != . ]; do
        [ ! -L "$at" ] || [ "$(stat -c %u -- "$at")" = 0 ] || return 1
        at=$(dirname -- "$at")
    done
}
# A path as tar's --transform must read it: every character for itself.
rx() { printf '%s' "$1" | sed 's/[][\\.*^$,]/\\&/g'; }
# Whether the records are sent without a dump.
records=
case $part in settings|list) records=1 ;; esac
s=$dir/settings
mkdir "$s"
cd /
case "$panel" in
hestia)
    # HestiaCP names its folder in its profile; VestaCP keeps the same records in its own.
    HESTIA=
    for base in $(sed -n "s/^export \(HESTIA\|VESTA\)=['\"]\{0,1\}\([^'\"]*\).*/\2/p" \
        /etc/profile.d/hestia.sh /etc/profile.d/vesta.sh 2>/dev/null || :) /usr/local/hestia /usr/local/vesta; do
        [ -n "$HESTIA" ] || [ ! -d "$base/data/users" ] || HESTIA=$base
    done
    conf=$HESTIA/conf data=$HESTIA/data/users/$account
    root=$(awk -F: -v u="$account" '$1 == u { print $6 }' /etc/passwd)
    root=${root#/} root=${root%/}
    [ -f "$data/user.conf" ] && [ -n "$root" ] && [ -d "$root" ] && [ ! -L "$root" ] || fail "HestiaCP has no account $account"
    field() { printf '%s\n' "$1" | sed -n "s/^\(.* \)\?$2='\([^']*\)'.*/\2/p"; }
    lines() { [ ! -f "$1" ] || cat -- "$1"; }
    mkdir "$s/hestia" "$s/pam" "$s/cron"
    cp -- "$data/user.conf" "$s/hestia/"
    for f in passwd shadow group; do
        awk -F: -v u="$account" '$1 == u' "/etc/$f" > "$s/pam/$f"
    done
    [ -s "$s/pam/passwd" ] || fail "the system has no user $account"
    [ ! -f "$data/cron.conf" ] || cp -- "$data/cron.conf" "$s/cron/"
    # The public address of each of the server's own, where a router stands between.
    for f in "${conf%/conf}/data/ips/"*; do
        [ ! -f "$f" ] || field "$(tr '\n' ' ' < "$f")" NAT
    done > "$s/addresses"
    # Each domain's record line and the files HestiaCP keeps beside it, as v-backup-user copies them.
    for kind in web mail dns; do
        while IFS= read -r line; do
            [ -n "$line" ] || continue
            d=$(field "$line" DOMAIN)
            plain "$d"
            mkdir -p "$s/$kind/$d/hestia"
            printf '%s\n' "$line" > "$s/$kind/$d/hestia/$kind.conf"
            case $kind in
            web)
                set -- "$data/ssl/$d".*
                # What the web server really serves: the folder, the PHP socket, what the site's
                # template and its administrator added, and who may enter a folder.
                mkdir -p "$s/web/$d/conf"
                for f in "$root/conf/web/$d/"*; do
                    case ${f##*/} in
                    apache2.*|httpd.*|nginx.*|*passwd*)
                        if [ -f "$f" ] && roots_way "$f"; then cp -- "$f" "$s/web/$d/conf/"; fi
                        ;;
                    esac
                done
                ;;
            mail) set -- "$data/mail/$d".* "$data/mail/"*"@$d".* ;;
            dns) set -- "$data/dns/$d.conf" ;;
            esac
            for f; do [ ! -f "$f" ] || cp -- "$f" "$s/$kind/$d/hestia/"; done
        done < <(lines "$data/$kind.conf")
    done
    dump=/usr/bin/mariadb-dump client=/usr/bin/mariadb
    [ -f "$dump" ] || dump=mysqldump
    [ -f "$client" ] || client=mysql
@DUMP_DATABASE@
    sql() { "$client" "--defaults-file=$dir/login" -NBr "$@"; }
    : > "$dir/grants"
    : > "$dir/auth"
    while IFS= read -r line; do
        [ -n "$line" ] || continue
        db=$(field "$line" DB)
        # HestiaCP takes more characters in a name than a file and a query here may hold.
        case $db in
        ''|.*|-*|*[!A-Za-z0-9_.-]*) printf '%s\n' "$db" >> "$s/hestia/undumped"; continue ;;
        esac
        mkdir -p "$s/db/$db/hestia"
        printf '%s\n' "$line" > "$s/db/$db/hestia/db.conf"
        [ "$(field "$line" TYPE)" = mysql ] || continue
        # The login HestiaCP's own tools use for this database's server, in a private file.
        host=$(field "$line" HOST) server=
        while IFS= read -r l; do
            [ "$(field "$l" HOST)" != "$host" ] || server=$l
        done < "$conf/mysql.conf"
        [ -n "$server" ] || fail "HestiaCP has no login for the database server of $db"
        port=$(field "$server" PORT)
        printf "[client]\nhost='%s'\nuser='%s'\npassword='%s'\nport='%s'\n" "$host" \
            "$(field "$server" USER)" "$(field "$server" PASSWORD)" "${port:-3306}" > "$dir/login"
        if [ -n "$records" ]; then
            printf '%s\n' "$db" >> "$dir/databases"
        else
            dump_database "$db" "--defaults-file=$dir/login" \
                | gzip > "$s/db/$db/$db.mysql.sql.gz"
        fi
        # Every account with a grant on this database, one made beside the panel too, with all
        # it is granted and its stored password. The server keeps the name with `_` escaped.
        granted="FROM mysql.user u JOIN mysql.db d ON d.User = u.User AND d.Host = u.Host
            WHERE REPLACE(d.Db, CHAR(92), '') = '$db'"
        sql -e "SELECT DISTINCT CONCAT('SHOW GRANTS FOR ', QUOTE(u.User), '@', QUOTE(u.Host), ';') $granted" > "$dir/show"
        sql < "$dir/show" | sed 's/$/;/' >> "$dir/grants"
        sql -e "SELECT u.User, u.Host, u.plugin, u.authentication_string $granted" >> "$dir/auth"
    done < <(lines "$data/db.conf")
    sort -u "$dir/grants" > "$s/hestia/grants.sql"
    # Only a name, a host and a hash that need no escaping are written.
    sort -u "$dir/auth" | awk -F'\t' '
        $1 ~ /^[A-Za-z0-9_.-]+$/ && $2 ~ /^[A-Za-z0-9_.%:-]+$/ && $3 == "mysql_native_password" && $4 ~ /^[*][0-9A-Fa-f]+$/ {
            hosts[$1] = hosts[$1] (hosts[$1] == "" ? "" : ",") "\"" $2 "\":{\"auth_plugin\":\"" $3 "\",\"pass_hash\":\"" $4 "\"}"
        }
        END { printf "{"; for (u in hosts) { printf "%s\"%s\":{%s}", sep, u, hosts[u]; sep = "," }; print "}" }
    ' > "$s/hestia/grants-auth.json"
    # The home without HestiaCP's own server files, its scratch folder and the web logs.
    options=(--anchored --no-wildcards-match-slash "--exclude=$root/conf"
        "--exclude=$root/tmp" "--exclude=$root/web/*/logs/*"
        "--transform=s,^$(rx "$root")\(/\|\$\),home\1,rhS")
    members=("$root")
    ;;
plesk)
    psa() { awk -v k="$1" '$1 == k { print $2; exit }' /etc/psa/psa.conf; }
    sql() { /usr/sbin/plesk db -Ne "$1"; }
    vhosts=$(psa HTTPD_VHOSTS_D) boxes=$(psa PLESK_MAILNAMES_D)
    vhosts=${vhosts:-/var/www/vhosts} boxes=${boxes:-/var/qmail/mailnames}
    vhosts=${vhosts%/} boxes=$(readlink -m -- "$boxes")
    id=$(sql "SELECT id FROM domains WHERE name = '$account' AND webspace_id = 0")
    case $id in ''|*[!0-9]*) fail "Plesk has no subscription $account" ;; esac
    owner=$(sql "SELECT s.login FROM hosting h JOIN sys_users s ON s.id = h.sys_user_id WHERE h.dom_id = $id")
    # The folder may lie on another disk behind a link, which must lead to the owner's own folder.
    root=$(readlink -e -- "$vhosts/$account") || root=
    [ -n "$owner" ] && [ -d "$root" ] || fail "the subscription $account has no hosting"
    [ ! -L "$vhosts/$account" ] || [ "$(stat -c %u -- "$root")" = "$(id -u -- "$owner")" ] ||
        fail "the folder of $account is a link to a folder of another user"
    # The subscription's description, keys and directory passwords; no content.
    /usr/sbin/plesk bin pleskbackup --domains-name "$account" -c "--output-file=$dir/settings.tar"
    tar --extract --touch --no-same-owner "--file=$dir/settings.tar" "--directory=$s"
    rm -f -- "$dir/settings.tar"
    mkdir -p "$s/databases"
    # The service plan by its name, which the description holds only as an id.
    sql "SELECT t.name FROM Subscriptions s JOIN PlansSubscriptions p ON p.subscription_id = s.id JOIN Templates t ON t.id = p.plan_id WHERE s.object_type = 'domain' AND s.object_id = $id AND t.type = 'domain' LIMIT 1" > "$s/plan"
    # The folder as Plesk's records name it, and where it is.
    printf '%s\n' "$vhosts/$account" "$root" | tee "$dir/vhost" > "$s/vhost"
    root=${root#/}
    # The public address of each of the server's own, where a router stands between. A Plesk
    # that knows none has no such column.
    sql "SELECT public_ip_address FROM IP_Addresses WHERE public_ip_address <> ''" > "$s/addresses" || :
    sql "SELECT DISTINCT s.login, s.quota FROM ftp_users f JOIN sys_users s ON s.id = f.sys_user_id JOIN domains d ON d.id = f.dom_id WHERE s.quota > 0 AND (d.id = $id OR d.webspace_id = $id)" > "$s/quotas"
    # Plesk's first local server is its own; the dump command reaches no other. The review names a
    # database on another server, and one whose name is no file name.
    databases=$(sql "SELECT b.name FROM data_bases b JOIN domains d ON d.id = b.dom_id WHERE b.type = 'mysql' AND COALESCE(b.db_server_id, 0) IN (0, (SELECT MIN(id) FROM DatabaseServers WHERE type = 'mysql' AND host = 'localhost')) AND (d.id = $id OR d.webspace_id = $id)")
    while IFS= read -r db; do
        case $db in ''|[-.]*|*[!A-Za-z0-9_.-]*) continue ;; esac
        if [ -n "$records" ]; then
            printf '%s\n' "$db" >> "$dir/databases"
            continue
        fi
        /usr/sbin/plesk db dump @DUMP_OPTIONS@ "$db" | gzip > "$s/databases/$db.sql.gz"
    done <<< "$databases"
    # What the subscription's system user owns in its folder, the folders its sites are served
    # from whoever owns them, and the mail of each of its domains.
    served=$(sql "SELECT DISTINCT SUBSTRING_INDEX(SUBSTR(h.www_root, CHAR_LENGTH('$vhosts/$account/') + 1), '/', 1) FROM hosting h JOIN domains d ON d.id = h.dom_id WHERE LEFT(h.www_root, CHAR_LENGTH('$vhosts/$account/')) = '$vhosts/$account/' AND (d.id = $id OR d.webspace_id = $id)")
    {
        find "$root" -mindepth 1 -maxdepth 1 -user "$owner" ! -name logs -print0
        while IFS= read -r d; do
            case $d in ''|.|..|logs) continue ;; esac
            [ -L "$root/$d" ] || [ ! -d "$root/$d" ] || printf '%s\0' "$root/$d"
        done <<< "$served"
    } | sort -zu > "$dir/members"
    # The rest of the folder is named, without the programs Plesk puts there for a jailed shell.
    declare -A taken=()
    while IFS= read -r -d '' f; do taken["$f"]=1; done < "$dir/members"
    find "$root" -mindepth 1 -maxdepth 1 ! -name logs -print0 | sort -z |
        while IFS= read -r -d '' f; do
            [ -n "${taken["$f"]:-}" ] || [ -e "$vhosts/chroot/${f##*/}" ] || printf '/%s\n' "${f//[[:cntrl:]]/?}"
        done > "$s/left"
    domains=$(sql "SELECT name FROM domains WHERE id = $id OR webspace_id = $id")
    while IFS= read -r d; do
        plain "$d"
        if [ -L "$boxes/$d" ]; then
            printf '%s\n' "$boxes/$d" >> "$s/left"
        elif [ -d "$boxes/$d" ]; then
            printf '%s\0' "${boxes#/}/$d" >> "$dir/members"
        fi
        # The web server's directives an administrator added, by Plesk's form or by hand.
        conf=$vhosts/system/${d/#\*/_}/conf
        for f in vhost.conf vhost_ssl.conf vhost_nginx.conf; do
            if [ -L "$conf/$f" ]; then
                printf '%s\n' "$conf/$f" >> "$s/left"
            elif [ -f "$conf/$f" ]; then
                mkdir -p "$s/directives/$d"
                cp -- "$conf/$f" "$s/directives/$d/"
            fi
        done
    done <<< "$domains"
    options=("--transform=s,^$(rx "$root")/,home/,rhS" "--transform=s,^$(rx "${boxes#/}")/,mail/,rhS")
    members=(--null "--files-from=$dir/members")
    ;;
cyberpanel)
    # A home on another disk is a link in /home, which only root can write.
    home=$(readlink -f -- "/home/$account") && [ -d "$home" ] || fail "CyberPanel has no site $account"
    home=${home#/}
    # The site's description and its dumps by the panel's own functions, the rest as its backup copies it.
    /usr/local/CyberCP/bin/python - "$account" "$s" "$dir/excluded" "$dir/childmail" "$records" "$dir/databases" "$dir/certificates" "$home" <<'PY'
import json, os, re, shutil, subprocess, sys
sys.path.insert(0, '/usr/local/CyberCP')
from xml.etree import ElementTree
from plogical.backupUtilities import backupUtilities
from plogical.mysqlUtilities import mysqlUtilities
from plogical.backupExcludes import SITE_BACKUP_EXCLUDED_NAMES
from django.db.utils import ProgrammingError
from websiteFunctions.models import Websites
from mailServer.models import Domains, EUsers, Forwardings, Pipeprograms
from ftp.models import Users as FtpUsers
@NAMED_FILE@
site, out, excluded, childmail, records, databases, certificates, home = sys.argv[1:]
made, why, meta = backupUtilities.prepareBackupMeta(site, 'stream', out, out, 0)
if made != 1:
    sys.exit('the site description was not made: %s' % why)
tree = ElementTree.parse(meta)
os.remove(meta)
# The owner's key to the old panel's API opens nothing on the new server: it stays behind.
for token in tree.getroot().findall('token'):
    tree.getroot().remove(token)
tree.write(out + '/meta.xml', encoding='utf-8', xml_declaration=True)
# The panel's dump command leaves routines and events out and names no character set; it takes the options.
build = getattr(mysqlUtilities, 'buildMysqldumpCommand', None)
if build:
    mysqlUtilities.buildMysqldumpCommand = staticmethod(lambda *a: build(*a) + ' @DUMP_OPTIONS@')
for name in tree.findall('Databases/database/dbName'):
    if records:
        with open(databases, 'a') as f:
            f.write(name.text + '\n')
    elif mysqlUtilities.createDatabaseBackup(name.text, out, use_compression=False) != 1:
        sys.exit('database %s was not dumped' % name.text)
children = [c.text for c in tree.findall('ChildDomains/domain/domain')]
passwords = {}
for name, prefix in [(site, '')] + [(c, c + '.') for c in children]:
    for folder in (name, name + '-suspended'):
        conf = '%s/conf/vhosts/%s/vhost.conf' % (backupUtilities.Server_root, folder)
        if os.path.exists(conf):
            shutil.copy(conf, '%s/%svhost.conf' % (out, prefix))
            break
    else:
        conf = os.devnull
    with open(conf, errors='replace') as f:
        served = f.read()
    # The password files its folders ask, and a certificate that lies elsewhere.
    for path in re.findall(r'userDB\s*\{[^}]*?location\s+(\S+)', served):
        path = path.replace('$VH_ROOT', '/home/' + site).replace('$VH_NAME', name)
        text = named_file(path, ('nobody', 'lsadm', Websites.objects.get(domain=site).externalApp))
        if text is not None:
            passwords[path] = text.decode(errors='replace')
    named = [re.search(r'^\s*%s\s+(\S+)' % key, served, re.M) for key in ('certFile', 'keyFile')]
    own = [m.group(1) for m in named if m]
    live = '/etc/letsencrypt/live/' + name
    texts = [] if len(own) < 2 or own[0].startswith(live + '/') else [named_file(p) for p in own]
    if texts and None not in texts:
        for text, kind in zip(texts, ('fullchain', 'privkey')):
            with open('%s/%s.%s.pem' % (out, name, kind), 'wb') as f:
                f.write(text)
        with open(certificates, 'a') as f:
            f.write(own[0] + '\n')
    elif os.path.isfile(live + '/fullchain.pem') and os.path.isfile(live + '/privkey.pem'):
        backupUtilities.copyCertificateFiles(live, out, destinationPrefix=name + '.')
        with open(certificates, 'a') as f:
            f.write(live + '/fullchain.pem\n')
# What the panel's backup has no place for, from the panel's own records and the servers behind it.
website = Websites.objects.get(domain=site)
mail = {site} | set(Domains.objects.filter(domain__in=children).values_list('domain', flat=True))
# The mail server opens the folder a mailbox's record names: the domain's is two above it.
boxes, elsewhere = {}, []
for u in EUsers.objects.filter(emailOwner_id__in=mail).order_by('email'):
    local, domain = u.email.rsplit('@', 1)
    named = re.fullmatch(r'maildir:(/[^\t\n]*)/%s/Maildir/?' % re.escape(local), u.mail or '')
    if not named and u.mail or named and boxes.setdefault(domain, named.group(1)) != named.group(1):
        elsewhere.append(u.email)
try:
    from websiteFunctions.models import DockerSites
    containers = [d.SiteName for d in DockerSites.objects.filter(admin=website)]
except (ImportError, ProgrammingError):
    containers = []
from dns.models import Records
# The site's description holds a zone only where it has the site's own name, and no times. A child
# domain has another zone, and a site below a registered domain is in that one's.
below = tuple('.' + d for d in [site] + children + [a.text for a in tree.findall('Aliases/alias') if a.text])
of_site = lambda rows: [r for r in rows if r.source.rsplit('@', 1)[-1] in mail]
try:
    from mailServer.models import PatternForwarding
    patterns = ['%s (%s)' % (p.pattern, p.domain_id) for p in PatternForwarding.objects.filter(domain_id__in=mail)]
except (ImportError, ProgrammingError):
    patterns = []
accounts = {(u.findtext('dbUser'), u.findtext('dbHost')) for u in tree.findall('Databases/database/databaseUsers')}
cursor = mysqlUtilities.setupConnection()[1]
grants = []
for account in sorted(accounts):
    cursor.execute('SHOW GRANTS FOR %s@%s', account)
    grants += [row[0].decode() if isinstance(row[0], bytes) else row[0] for row in cursor.fetchall()]
cron = subprocess.run(['crontab', '-l', '-u', website.externalApp], capture_output=True, text=True)
# The address the panel writes into its zones.
addresses = []
if os.path.isfile('/etc/cyberpanel/machineIP'):
    with open('/etc/cyberpanel/machineIP') as f:
        addresses = f.read().split()
with open(out + '/stream.json', 'w') as f:
    json.dump({
        'addresses': addresses,
        'passwords': passwords,
        'suspended': website.state == 0,
        'package': {f: str(getattr(website.package, f)) for f in (
            'packageName', 'diskSpace', 'enforceDiskLimits', 'bandwidth', 'emailAccounts', 'dataBases',
            'ftpAccounts', 'allowedDomains', 'allowFullDomain') if getattr(website.package, f, None) is not None},
        'cron': cron.stdout if cron.returncode == 0 else '',
        'ftp': [{'user': u.user, 'dir': u.dir, 'password': u.password, 'active': str(u.status) == '1'}
                for u in FtpUsers.objects.filter(domain=website)],
        'forwardings': [[r.source, r.destination] for r in of_site(Forwardings.objects.all())],
        'pipes': [r.source for r in of_site(Pipeprograms.objects.all())],
        'patterns': patterns,
        'mail_elsewhere': elsewhere,
        'containers': containers,
        'records': [[r.type or '', r.name or '', r.content or '', r.prio, max(r.ttl or 0, 0), bool(r.disabled)]
                    for r in Records.objects.order_by('id') if ('.' + (r.name or '').strip('. ').lower()).endswith(below)],
        'emails': [{'email': u.email, 'password': u.password}
                   for u in EUsers.objects.filter(emailOwner_id__in=mail - {site})],
        'grants': ''.join(g + ';\n' for g in grants),
    }, f)
with open(excluded, 'w') as f:
    f.writelines('%s/%s\n' % (home, name) for name in SITE_BACKUP_EXCLUDED_NAMES)
with open(childmail, 'w') as f:
    f.writelines('%s\t%s\n' % (d, boxes.get(d, '/home/vmail/' + d)) for d in sorted(mail))
PY
    for f in "$s"/*.sql; do [ ! -f "$f" ] || gzip -- "$f"; done
    u=$(rx "$account")
    options=(--anchored "--exclude-from=$dir/excluded" "--transform=s,^home/vmail/$u\(/\|\$\),vmail\1,rhS"
        "--transform=s,^home/vmail/,child-vmail/,rhS" "--transform=s,^$(rx "$home")\(/\|\$\),public_html\1,rhS")
    members=("$home")
    # The mail of a child domain lies beside the site's own, in a folder named after that domain.
    while IFS=$'\t' read -r d folder; do
        plain "$d"
        folder=${folder#/}
        [ -d "$folder" ] || continue
        members+=("$folder")
        [ "$folder" != "home/vmail/$d" ] || continue
        to=child-vmail/$d
        [ "$d" != "$account" ] || to=vmail
        options+=("--transform=s,^$(rx "$folder")\(/\|\$\),$to\1,rhS")
    done < "$dir/childmail"
    ;;
aapanel)
    /www/server/panel/pyenv/bin/python3 - "$account" "$s" "$dir" <<'PY'
@AAPANEL@
PY
    dump=/www/server/mysql/bin/mysqldump
    [ -f "$dump" ] || dump=/www/server/mysql/bin/mariadb-dump
    [ -f "$dump" ] || dump=$(command -v mariadb-dump || command -v mysqldump || :)
@DUMP_DATABASE@
    mkdir -p "$s/databases"
    while IFS=$'\t' read -r login db; do
        if [ -n "$records" ]; then
            printf '%s\n' "$db" >> "$dir/databases"
        else
            dump_database "$db" "--defaults-extra-file=$login" | gzip > "$s/databases/$db.sql.gz"
        fi
    done < "$dir/dumps"
    root=$(cat -- "$dir/folder")
    options=("--transform=s,^$(rx "$root")\(/\|\$\),home\1,rhS")
    members=("$root")
    while IFS=$'\t' read -r d folder; do
        plain "$d"
        options+=("--transform=s,^$(rx "$folder")\(/\|\$\),mail/$d\1,rhS")
        members+=("$folder")
    done < "$dir/mail"
    ;;
linux)
    dump=/usr/bin/mariadb-dump home=
    [ -f "$dump" ] || dump=/usr/bin/mysqldump
@DUMP_DATABASE@
    # Copies file $1, which the configuration of a site names, to $2. A link on its way that root
    # did not make could name any file of the server, so it is not followed.
    configured() {
        local at= left=$1 part to links=0
        while [ -n "$left" ]; do
            left=${left#/} part=${left%%/*}
            case $left in */*) left=/${left#*/} ;; *) left= ;; esac
            case $part in ''|.) continue ;; ..) at=${at%/*}; continue ;; esac
            if [ ! -L "$at/$part" ]; then at=$at/$part; continue; fi
            links=$((links + 1))
            [ "$links" -le 40 ] && [ "$(stat -c %u -- "$at/$part")" = 0 ] || return 0
            to=$(readlink -- "$at/$part")
            case $to in /*) at= ;; esac
            left=/$to$left
        done
        [ -f "$at" ] || return 0
        # What was opened is the file that was looked at, whatever its folders became since.
        if [ "$(readlink /proc/self/fd/0)" = "$at" ] && [ "$(stat -Lc %s /proc/self/fd/0)" -le 1048576 ]; then
            cat > "$2"
        fi < "$at"
    }
    mkdir "$s/files" "$s/databases"
    # What the account takes along, as this server's own settings name it.
    while IFS=$'\t' read -r kind first second path; do
        case $kind in
        doc) printf '%s\n' "$first" > "$s/generic.json" ;;
        home) home=${first#/} ;;
        file) configured "$path" "$s/files/$first" ;;
        database)
            named "$first"
            [ -n "$records" ] || dump_database "$first" --protocol=socket | gzip > "$s/databases/$first.sql.gz"
            ;;
        esac
    done <<'ACCOUNT'
@GENERIC@
ACCOUNT
    [ -n "$home" ] && [ -d "$home" ] && [ ! -L "$home" ] || fail "the folder of $account is not there"
    options=("--transform=s,^$(rx "$home")\(/\|\$\),home\1,rhS")
    members=("$home")
    ;;
*) fail "no stream for $panel" ;;
esac
settings=(.)
# tar exits 1 when a file changed while it was read: the copy is still whole.
status=0
case $part in
whole) ;;
settings) members=() ;;
list)
    # Each file by its name in the archive and by its own, `<one>//<other>`.
    tar --create --file=/dev/null --verbose --verbose --full-time --utc --numeric-owner --one-file-system \
        --quoting-style=c --show-transformed-names "--transform=s,^.*\$,&//&,rhS" ${options[@]+"${options[@]}"} \
        --directory=/ "${members[@]}" > "$s/listing" || status=$?
    [ "$status" -le 1 ] || fail "the files were not listed"
    members=()
    ;;
named)
    # Old versions of tar take `--no-recursion` for every member, so the settings go by name too.
    (cd "$s" && find . -print0) > "$dir/records"
    options+=(--no-recursion --null --no-unquote)
    settings=("--files-from=$dir/records") members=("--files-from=$dir/names")
    ;;
*) fail "no part $part" ;;
esac
status=0
# GNU tar refuses a `--directory` that no member follows: the settings part alone has none.
root=()
[ "${#members[@]}" -eq 0 ] || root=(--directory=/ "${members[@]}")
# The names of the members go to the caller, what tar has to say stays in the log.
tar --create --gzip --verbose --index-file=>(cat >&4) --one-file-system --numeric-owner ${options[@]+"${options[@]}"} "--directory=$s" "${settings[@]}" \
    ${root[@]+"${root[@]}"} >&3 2> "$dir/said" || status=$?
cat -- "$dir/said" >&2
# A named file that went since it was listed is left out: the caller misses it when it compares.
if [ "$part" = named ] && [ "$status" -eq 2 ] && ! grep -qv -e ': Cannot stat: No such file or directory$' \
    -e ': file changed as we read it$' -e ': Exiting with failure status due to previous errors$' "$dir/said"; then
    status=0
fi
[ "$status" -le 1 ] || fail "the archive was not written"
}
main "$@" </dev/null
"#,
    )
});

/// What one run of tar over a home is for.
pub(crate) enum Part<'a> {
    Whole,
    /// The names of its files, as the readers of a list take them.
    List,
    /// Of its files those that the file at this path on the source names.
    Named(&'a str),
}

/// The folder tar starts in, and the one below it that it packs.
pub(super) fn home_folder<'a>(method: &Method<'_>, home: &'a str) -> (&'a str, &'a str) {
    if matches!(method, Method::Site { .. }) {
        return (home, "public_html");
    }
    // From inside: a home may be a link to another disk, and tar packs a link it is given as one.
    (home, ".")
}

pub(crate) fn home_command(
    method: &Method<'_>,
    source: &Source,
    known_hosts: &Path,
    home: &str,
    user: &str,
    part: &Part<'_>,
) -> Vec<String> {
    let mut remote = Vec::new();
    // tar pads what it packs with zeros where its user may not look into the folder it starts in,
    // and the owner of a site may not look into the home of root.
    if matches!(method, Method::Site { .. }) {
        remote.extend(["cd", "/", "&&"]);
    }
    remote.extend([NICE, "-n", "19", IONICE, "-c", "3"]);
    let (parent, base) = home_folder(method, home);
    let mapped = if matches!(method, Method::Site { .. }) {
        remote.extend(["/usr/sbin/runuser", "-u", user, "--"]);
        format!("cpmove-{user}/homedir/public_html")
    } else {
        format!("cpmove-{user}/homedir")
    };
    match part {
        Part::List => {
            remote.extend(["/usr/bin/env", "LC_ALL=C", TAR]);
            remote.extend(LIST);
            // Each file by its name in the archive and by its own, `<one>//<other>`.
            remote.extend(["--show-transformed-names", "'--transform=s,^.*$,&//&,rhS'"]);
        }
        Part::Whole | Part::Named(_) => remote.extend([
            TAR,
            "--create",
            "--gzip",
            "--verbose",
            "--one-file-system",
            "--numeric-owner",
        ]),
    }
    // `S`: a symbolic link's target is no name of the archive and stays as it is.
    let first = if base == "." { "[.]" } else { base };
    let transform = format!("'--transform=s,^{first},{mapped},rhS'");
    let directory = format!("--directory={parent}");
    remote.extend([directory.as_str(), transform.as_str()]);
    match part {
        Part::Named(names) => remote.extend([
            "--no-recursion",
            "--null",
            "--no-unquote",
            "--files-from=-",
            "<",
            names,
        ]),
        Part::Whole | Part::List => remote.extend(["--", base]),
    }
    ssh_argv(source, known_hosts, &remote)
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
        ] {
            assert!(matches!(
                Method::parse("bob", &body(panel, account), false),
                Ok(Method::Panel { .. })
            ));
            assert!(PANEL_EXPORT.contains(&format!("\n{panel})\n")));
        }
        // CyberPanel's own backup leaves much of a site behind: its tool is never run, and a
        // site asked for that way comes as the stream.
        assert!(!PANEL_EXPORT.contains("cyberpanel"));
        assert!(matches!(
            Method::parse("bob", &body("cyberpanel", "shop.example.test"), false),
            Ok(Method::PanelStream { .. })
        ));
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

    /// Plesk's backup step, run by sh as the site's user with the panel's tools stood in for.
    #[test]
    fn a_plesk_site_with_files_its_user_cannot_read_is_left_to_the_stream() {
        use std::os::unix::fs::PermissionsExt;
        if nix::unistd::geteuid().is_root() {
            return xpanel_core::testing::skip("root may write and read everywhere");
        }
        let start = PANEL_EXPORT.find("\nplesk)\n").expect("plesk") + "\nplesk)\n".len();
        let step = &PANEL_EXPORT[start..];
        let step = &step[..step.find("    ;;\n").expect("end of plesk")];
        let dir = crate::test_dir::TestDir::new("xpanel-export-plesk");
        let site = dir.join("vhosts/shop.example.test");
        let folder = site.join("httpdocs/closed");
        std::fs::create_dir_all(&folder).expect("site");
        let psa = dir.join("psa.conf");
        std::fs::write(&psa, format!("HTTPD_VHOSTS_D {}/vhosts\n", dir.display())).expect("conf");
        let step = step.replace("/etc/psa/psa.conf", psa.to_str().expect("utf8"));
        let step = step.replace("/usr/sbin/plesk", "plesk");
        let script = format!(
            "set -eu\naccount=$1 made=$2\nplesk() {{ echo packed; }}\none() {{ :; }}\n\
             runuser() {{ shift 3; \"$@\"; }}\n{step}"
        );
        let run = |account: &str| {
            let ran = std::process::Command::new("sh")
                .args(["-c", &script, "export", account, "made"])
                .output()
                .expect("sh");
            let said = String::from_utf8_lossy(&ran.stderr).into_owned();
            (ran.status.success(), said)
        };
        let mode = |path: &Path, mode: u32| {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).expect("mode");
        };
        let file = site.join("httpdocs/a file.txt");
        std::fs::write(&file, "x").expect("file");
        std::os::unix::fs::symlink("nowhere", site.join("httpdocs/link")).expect("link");
        std::fs::create_dir(site.join("logs")).expect("logs");
        mode(&site.join("logs"), 0);
        assert_eq!(run("shop.example.test"), (true, "packed\n".to_owned()));
        // A subscription without a site has no folder.
        assert!(run("mail.example.test").0);
        for closed in [&file, &folder] {
            mode(closed, 0);
            let (ok, said) = run("shop.example.test");
            mode(closed, 0o755);
            assert!(
                !ok && said.contains(closed.to_str().expect("utf8")),
                "{said}"
            );
            assert!(!said.contains("packed"), "{said}");
        }
        mode(&site.join("logs"), 0o755);
    }

    /// The real folder script and the real export run against a stand-in that does what
    /// DirectAdmin 1.718 did: it writes as the account, which must pass every folder above.
    #[test]
    fn a_directadmin_backup_is_written_where_its_account_can_pass() {
        use std::os::unix::fs::PermissionsExt;
        let base = crate::test_dir::TestDir::new("xpanel-export-directadmin");
        let tool = base.join("directadmin");
        std::fs::write(
            &tool,
            "#!/bin/sh\n[ \"$1\" = admin-backup ] || exit 1\nto=${2#--destination=} user=${3#--user=}\nfor f in \"$to\" \"$(dirname \"$to\")\"; do\n\
             case $(stat -c %A \"$f\") in *x) ;; *) mkdir \"$to/backup\"; \
             echo \"Path does not exist: $to\"; exit 0 ;; esac\ndone\n\
             [ \"$user\" != full ] || { echo 'No space left on device'; exit 1; }\n\
             echo packed\necho data > \"$to/user.admin.$user.tar.zst\"\n",
        )
        .unwrap();
        std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();
        let script = PANEL_EXPORT.replace(
            "/usr/local/directadmin/directadmin",
            tool.to_str().expect("utf8"),
        );
        let export = |account: &str, mode: &str| {
            let dir = base.join(format!("export-{account}-{mode}"));
            let folder = export_folder_script(dir.to_str().expect("utf8"), mode);
            let mut open = std::process::Command::new("sh")
                .args(["-c", &format!("/bin/sh -c {folder}")])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .expect("sh");
            let mut ready = [0u8; 6];
            std::io::Read::read_exact(open.stdout.as_mut().expect("stdout"), &mut ready)
                .expect("ready");
            let out = dir.join("cpmove-bob.tar.gz");
            let ran = std::process::Command::new("sh")
                .args(["-c", &script, "export", "directadmin", account])
                .args([&dir, &out])
                .output()
                .expect("sh");
            let made = std::fs::read_to_string(&out).ok();
            drop(open.stdin.take());
            assert!(open.wait().expect("end").success());
            assert!(!dir.exists());
            (made, String::from_utf8_lossy(&ran.stderr).into_owned())
        };
        let method = Method::Panel {
            panel: "directadmin",
            account: "bob",
        };
        let (place, mode) = method.export_place();
        assert_eq!(place, "/home");
        assert_eq!(export("bob", mode).0.as_deref(), Some("data\n"));
        // What the tool says is told whenever no archive came of it, whatever its exit code.
        for (account, mode, why) in [
            ("bob", "700", "Path does not exist"),
            ("full", mode, "No space left on device"),
        ] {
            let (made, said) = export(account, mode);
            assert_eq!(made, None);
            assert!(said.contains(why), "{said}");
        }
        assert_eq!(Method::Tar.export_place(), ("/root", "700"));
    }

    #[test]
    fn a_stream_serves_the_panels_that_have_one_and_every_sync_of_their_accounts() {
        let body = |method: &str, panel: &str| json!({"method":method, "panel":panel, "sourceAccount": if panel == "hestia" { "bob.smith" } else { "shop.example.test" }});
        for panel in STREAM_PANELS {
            assert!(PANEL_STREAM.contains(&format!("\n{panel})\n")));
            for (method, sync) in [
                ("panelStream", false),
                ("panelStream", true),
                ("panel", true),
            ] {
                let body = body(method, panel);
                let parsed = Method::parse("bob", &body, sync);
                assert!(
                    matches!(parsed, Ok(Method::PanelStream { panel: p, account }) if p == panel && account == body["sourceAccount"])
                );
            }
        }
        // No stream was measured against DirectAdmin: its accounts come from its backup only.
        for (method, sync) in [
            ("panelStream", false),
            ("panelStream", true),
            ("panel", true),
        ] {
            let body = body(method, "directadmin");
            let refused = Method::parse("bob", &body, sync);
            assert!(refused.is_err_and(|e| e.message.contains("backup")));
        }
        assert!(Method::parse("bob", &body("panelStream", "cpanel"), false).is_err());
        let mut odd = body("panelStream", "plesk");
        odd["sourceAccount"] = json!("shop.example.test;id");
        assert!(Method::parse("bob", &odd, false).is_err());
    }

    /// The script itself, against a panel's records in a folder of the test.
    #[test]
    fn the_sites_of_an_aapanel_server_come_from_its_records_and_its_web_server() {
        let dir = crate::test_dir::TestDir::new("xpanel-aapanel");
        let at = |rel: &str| dir.join(rel).display().to_string();
        let write = |rel: &str, text: &str| {
            let path = dir.join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        write("data/shop/public/index.php", "<?php");
        write("data/app/server.js", "js");
        write("server/nginx/sbin/nginx", "");
        write("server/nginx/conf/enable-php-74.conf", "# php 7.4\n");
        write("server/pass/staff.pass", "ann:abJnggxhB/yWI\n");
        // The web server of a source reads this file, whatever mask the test runs under.
        let readable = std::os::unix::fs::PermissionsExt::from_mode(0o644);
        std::fs::set_permissions(dir.join("server/pass/staff.pass"), readable).unwrap();
        write("server/panel/data/iplist.txt", "192.0.2.9");
        write(
            "cron/root",
            "5 3 * * * flock -xn /tmp/a.lock -c /www/server/cron/aaa1 >> /x.log 2>&1\n@daily /www/server/cron/aaa2\n",
        );
        write(
            "server/panel/vhost/nginx/shop.example.conf",
            &format!(
                "server {{\n    server_name shop.example;\n    root {};\n    include {};\n    #include enable-php-74.conf;\n}}\n",
                at("server/stop"),
                at("server/panel/vhost/nginx/dir_auth/shop.example/*.conf")
            ),
        );
        write(
            "server/panel/vhost/nginx/dir_auth/shop.example/staff.conf",
            &format!("auth_basic_user_file {};\n", at("server/pass/staff.pass")),
        );
        let records = format!(
            r#"
import sqlite3
c = sqlite3.connect('{panel}/data/default.db')
c.executescript("""
CREATE TABLE sites (id, name, path, status, service_type, project_type, project_config, parent_id);
CREATE TABLE domain (id, pid, name, port);
CREATE TABLE binding (id, pid, domain, path, port);
CREATE TABLE databases (id, pid, name, username, password, db_type, conn_config, sid, type);
CREATE TABLE ftps (id, pid, name, password, path, status);
CREATE TABLE crontab (id, name, echo, sName, sBody, sType, urladdress);
CREATE TABLE config (id, mysql_root);
INSERT INTO sites VALUES (1, 'shop.example', '{data}/shop', '0', 'nginx', 'PHP', '', 0);
INSERT INTO sites VALUES (2, 'app', '{data}/app', '1', '', 'Node',
    '{{"project_script": "start", "pkg_manager": "npm", "port": 3900, "project_env": "KEY=secret-value"}}', '');
INSERT INTO sites VALUES (3, 'shop.example/wiki', '{data}/shop/wiki', '1', '', 'PHP', '', 1);
INSERT INTO domain VALUES (1, 1, 'Shop.Example', 80), (2, 1, 'موقع.example', 80), (3, 2, 'app.example', 80);
INSERT INTO binding VALUES (1, 1, 'forum.example', '/forum', 80);
INSERT INTO crontab VALUES (1, 'send', 'aaa1', '', 'sh {data}/shop/send.sh', 'toShell', '');
INSERT INTO crontab VALUES (2, 'tidy', 'aaa2', '', 'sh {data}/shop/tidy.sh', 'toShell', '');
INSERT INTO crontab VALUES (3, 'paused', 'aaa3', '', 'sh {data}/shop/old.sh', 'toShell', '');
INSERT INTO crontab VALUES (4, 'renew', 'aaa4', '', '{panel}/class/acme.py', 'toShell', '');
INSERT INTO databases VALUES (1, 0, 'orphan', 'orphan', 'word', 0, '{{}}', 0, 'MySQL');
""")
c.commit()
"#,
            panel = at("server/panel"),
            data = at("data"),
        );
        let python = |script: &str, args: &[&str]| {
            let ran = std::process::Command::new("python3")
                .args(["-I", "-c", script])
                .args(args)
                .output()
                .unwrap();
            assert!(
                ran.status.success(),
                "{}",
                String::from_utf8_lossy(&ran.stderr)
            );
            String::from_utf8(ran.stdout).unwrap()
        };
        python(&records, &[]);
        let script = aapanel()
            .replace("/www/server", &at("server"))
            .replace("/var/spool/cron", &at("cron"));

        let list = python(&script, &[]);
        let rows: Vec<Vec<&str>> = list.lines().map(|l| l.split('\t').collect()).collect();
        assert_eq!(rows.len(), 2, "{list}");
        assert_eq!(rows[0][..3], ["account", "shop.example", "shop.example"]);
        assert_eq!(rows[0][5..], ["yes", "yes"]);
        assert_eq!(rows[1][..3], ["account", "app.example", "app.example"]);

        let described = |account: &str| -> Value {
            let (out, work) = (dir.join("out"), dir.join("work"));
            for made in [&out, &work] {
                let _ = std::fs::remove_dir_all(made);
                std::fs::create_dir(made).unwrap();
            }
            let [out, work] = [out, work].map(|p| p.display().to_string());
            python(&script, &[account, &out, &work]);
            serde_json::from_slice(&std::fs::read(format!("{out}/aapanel.json")).unwrap()).unwrap()
        };
        let shop = described("shop.example");
        assert_eq!(shop["names"], json!(["shop.example", "xn--4gbrim.example"]));
        assert_eq!(shop["suspended"], true);
        // A site that is off is read as it was while it was on.
        let config = shop["config"].as_str().unwrap();
        assert!(config.contains(&format!("root {};", at("data/shop"))));
        assert!(
            shop["includes"]["enable-php-74.conf"][0]
                .as_str()
                .unwrap()
                .contains("7.4")
        );
        assert_eq!(
            shop["passwords"][at("server/pass/staff.pass")],
            "ann:abJnggxhB/yWI\n"
        );
        assert_eq!(
            shop["bindings"],
            json!([{"name": "forum.example", "folder": "forum"}])
        );
        assert_eq!(shop["children"], json!(["shop.example/wiki"]));
        assert_eq!(shop["loose_databases"], json!(["orphan"]));
        assert_eq!(shop["addresses"], json!(["192.0.2.9"]));
        assert_eq!(
            shop["cron"],
            format!(
                "5 3 * * * sh {0}/shop/send.sh\n@daily sh {0}/shop/tidy.sh",
                at("data")
            )
        );
        assert_eq!(shop["tasks_left"], json!(["paused (off)"]));
        let real = std::fs::canonicalize(dir.join("data/shop")).unwrap();
        assert_eq!(
            python(&script, &["shop.example", "folder", "-"]).trim(),
            real.to_str().unwrap()
        );

        let app = described("app.example");
        assert_eq!(app["app"]["command"], "npm run start");
        assert_eq!(app["app"]["port"], "3900");
        assert_eq!(app["app"]["variables"], json!(["KEY"]));
        assert!(!app.to_string().contains("secret-value"));
    }

    #[test]
    fn a_file_a_site_names_is_read_only_where_no_customer_leads_to_another() {
        let dir = crate::test_dir::TestDir::new("xpanel-named-file");
        std::fs::create_dir(dir.join("site")).unwrap();
        for (name, mode) in [("site/open", 0o644), ("site/closed", 0o600)] {
            std::fs::write(dir.join(name), "words").unwrap();
            let mode = std::os::unix::fs::PermissionsExt::from_mode(mode);
            std::fs::set_permissions(dir.join(name), mode).unwrap();
        }
        std::os::unix::fs::symlink("open", dir.join("site/link")).unwrap();
        std::os::unix::fs::symlink("site", dir.join("folder")).unwrap();
        std::fs::hard_link(dir.join("site/closed"), dir.join("second")).unwrap();
        let read = |path: &str, readers: &str| {
            let out = std::process::Command::new("python3")
                .args(["-I", "-c"])
                .arg(format!(
                    "import os, sys\n{NAMED_FILE}\nprint(named_file(sys.argv[1], {readers}) is not None)"
                ))
                .arg(dir.join(path))
                .output()
                .unwrap();
            assert!(out.status.success(), "{out:?}");
            out.stdout == b"True\n"
        };
        assert!(read("site/open", "('nobody',)"));
        assert!(read("site/../site/open", "()"));
        // A link of the system itself is followed.
        assert!(read("/etc/os-release", "()"));
        for closed in ["site/link", "folder/open", "site/closed", "site", "gone"] {
            assert!(!read(closed, "('nobody',)"), "{closed}");
        }
        // Under a second name it could be anyone's file.
        assert!(!read("second", "()"));
    }

    #[test]
    fn a_dump_leaves_out_only_what_its_login_may_not_read() {
        let dir = crate::test_dir::TestDir::new("xpanel-dump-login");
        // mysqldump's part in it: what it is asked for it writes, and what the login may not
        // read ends it with an error.
        std::fs::write(
            dir.join("dump"),
            r#"out= status=0
case "$*" in *--no-data*) ;; *) out=rows ;; esac
for part in routines events; do
    case "$*" in *"--skip-$part"*) continue ;; esac
    out="$out $part"
    case "$*" in *"--less"*) status=2 ;; esac
done
echo $out
exit "$status"
"#,
        )
        .unwrap();
        let run = |login: &str| {
            let script = with_dumps(
                r#"set -eu
dump=/bin/sh dir=$1
@DUMP_DATABASE@
dump_database shop "$dir/dump" "$2"
"#,
            );
            let out = std::process::Command::new("/bin/sh")
                .args(["-c", &script, "sh"])
                .arg(&*dir)
                .arg(login)
                .output()
                .unwrap();
            assert!(out.status.success(), "{out:?}");
            String::from_utf8(out.stdout).unwrap()
        };
        assert_eq!(run("--root"), "rows routines events\n");
        // The routines it may read come first: a view may use one.
        assert_eq!(run("--less"), "routines\nrows\n");
        for script in [&SITE_EXPORT, &PANEL_STREAM] {
            assert!(!script.contains("@DUMP") && !script.contains("@AAPANEL"));
            assert!(!script.contains("@NAMED"));
            assert!(script.contains(&xpanel_os::db::DUMP_OPTIONS.join(" ")));
        }
    }

    #[test]
    fn a_stream_carries_what_a_panels_own_backup_leaves_out() {
        let options = xpanel_os::db::DUMP_OPTIONS.join(" ");
        for part in [
            // Routines and events in every dump.
            r#"dump_database "$db" "--defaults-file=$dir/login" \"#,
            &format!(r#"/usr/sbin/plesk db dump {options} "$db""#),
            &format!("build(*a) + ' {options}'"),
            // HestiaCP: every account granted a database, with its grants and stored password.
            r#"sort -u "$dir/grants" > "$s/hestia/grants.sql""#,
            r#"' > "$s/hestia/grants-auth.json""#,
            // CyberPanel: the records its backup has no place for, the mail of its child
            // domains, and never the owner's key to the old panel's API.
            "tree.getroot().remove(token)",
            "with open(out + '/stream.json', 'w') as f:",
            // The plan's name, which neither panel's own backup holds.
            r#"AND t.type = 'domain' LIMIT 1" > "$s/plan""#,
            "'packageName', 'diskSpace', 'enforceDiskLimits'",
            r#""--transform=s,^home/vmail/,child-vmail/,rhS""#,
        ] {
            assert!(PANEL_STREAM.contains(part), "{part}");
        }
        // The description is written once, after the key is taken out of it.
        assert_eq!(PANEL_STREAM.matches("/meta.xml'").count(), 1);
    }

    /// The script's own lines, run by bash.
    #[test]
    fn a_file_a_site_names_is_copied_only_through_links_that_root_made() {
        let dir = crate::test_dir::TestDir::new("xpanel-configured");
        let start = PANEL_STREAM.find("    configured() {").unwrap();
        let end = start + PANEL_STREAM[start..].find("\n    }\n").unwrap() + 7;
        let script = format!(
            "set -euo pipefail\n{}configured \"$1\" \"$2\"\n",
            &PANEL_STREAM[start..end]
        );
        let copied = |path: &str| {
            let out = dir.join("out");
            let _ = std::fs::remove_file(&out);
            let ran = std::process::Command::new("bash")
                .args(["-c", &script, "bash", path])
                .arg(&out)
                .status()
                .unwrap();
            assert!(ran.success(), "a file that is not taken ends no transfer");
            std::fs::read(&out).ok()
        };
        let at = |rel: &str| dir.join(rel).display().to_string();
        std::fs::create_dir_all(dir.join("a/b")).unwrap();
        std::fs::write(dir.join("a/b/key"), "key").unwrap();
        std::fs::write(dir.join("large"), vec![b'x'; (1 << 20) + 1]).unwrap();
        assert_eq!(copied(&at("a/./b/../b//key")).unwrap(), b"key");
        assert_eq!(copied(&at("a/none")), None);
        assert_eq!(copied(&at("a/b")), None);
        assert_eq!(copied(&at("large")), None);
        // Root's own link is the server's configuration, as in /etc/letsencrypt/live.
        let release = std::fs::read("/etc/os-release").unwrap();
        assert_eq!(copied("/etc/os-release").unwrap(), release);
        if nix::unistd::geteuid().is_root() {
            return xpanel_core::testing::skip("every link of this test is made by root");
        }
        std::os::unix::fs::symlink("key", dir.join("a/b/link")).unwrap();
        std::os::unix::fs::symlink("b", dir.join("a/up")).unwrap();
        assert_eq!(copied(&at("a/b/link")), None);
        assert_eq!(copied(&at("a/up/key")), None);
    }

    /// The records of HestiaCP's domains, by the script's own lines run by bash.
    /// What DirectAdmin's backup leaves out goes behind it, packed the same way.
    #[test]
    fn a_directadmin_backup_carries_what_its_server_knows_of_the_account() {
        use std::os::unix::fs::PermissionsExt;
        let base = crate::test_dir::TestDir::new("xpanel-export-directadmin-records");
        let path = |rel: &str| base.join(rel).display().to_string();
        for folder in ["users/kim", "out", "backup"] {
            std::fs::create_dir_all(base.join(folder)).expect("folder");
        }
        for (rel, text) in [
            ("backup/user.conf", "username=kim\n"),
            ("users/kim/httpd.conf", "DocumentRoot /srv/kim\n"),
            (
                "options.conf",
                "php1_release=8.3\nphp1_mode=php-fpm\nmysql_pass=hidden\n",
            ),
            (
                "directadmin",
                &format!(
                    "#!/bin/sh\nif [ \"$1\" = c ]; then printf 'usersdir={}\\ndkim_selector=mine\\n'; exit; fi\n\
                     tar -C '{}' -cf \"${{2#--destination=}}/user.admin.kim.tar\" backup\n",
                    path("users"),
                    path("")
                ),
            ),
        ] {
            std::fs::write(base.join(rel), text).expect("file");
        }
        std::fs::set_permissions(
            base.join("directadmin"),
            std::fs::Permissions::from_mode(0o755),
        )
        .expect("mode");
        let script = PANEL_EXPORT
            .replace("/usr/local/directadmin/directadmin", &path("directadmin"))
            .replace(
                "/usr/local/directadmin/custombuild/options.conf",
                &path("options.conf"),
            );
        let ran = std::process::Command::new("sh")
            .args(["-c", &script, "export", "directadmin", "kim"])
            .args([path("out"), path("kim.tar")])
            .output()
            .expect("sh");
        let said = String::from_utf8_lossy(&ran.stderr).into_owned();
        assert!(ran.status.success(), "{said}");
        let held = |name: &str| {
            let ran = std::process::Command::new("tar")
                .args(["--ignore-zeros", "-xOf", &path("kim.tar"), name])
                .output()
                .expect("tar");
            String::from_utf8(ran.stdout).expect("text")
        };
        assert_eq!(held("backup/user.conf"), "username=kim\n");
        assert_eq!(held("backup/server/httpd.conf"), "DocumentRoot /srv/kim\n");
        assert_eq!(
            held("backup/server/options.conf"),
            "php1_release=8.3\nphp1_mode=php-fpm\n"
        );
        assert_eq!(held("backup/server/dkim_selector"), "mine\n");
    }

    #[test]
    fn a_hestia_sites_server_files_come_with_its_record() {
        let start = PANEL_STREAM
            .find("    # Each domain's record line")
            .expect("domain records");
        let end = PANEL_STREAM
            .find("    dump=/usr/bin/mariadb-dump")
            .expect("databases");
        let dir = crate::test_dir::TestDir::new("xpanel-stream-hestia");
        let write = |rel: &str, text: &str| {
            let path = dir.join(rel);
            std::fs::create_dir_all(path.parent().expect("folder")).expect("folder");
            std::fs::write(path, text).expect("file");
        };
        let socket =
            "SetHandler \"proxy:unix:/run/php/php8.5-fpm-a.example.sock|fcgi://localhost\"\n";
        write(
            "data/web.conf",
            "DOMAIN='a.example' BACKEND='default'\nDOMAIN='b.example' BACKEND='default'\n",
        );
        write("data/ssl/a.example.crt", "crt\n");
        write("srv/bob/conf/web/a.example/apache2.conf", socket);
        // A link the account made in its own folder leads root nowhere.
        write("secret", "hidden\n");
        let link = dir.join("srv/bob/conf/web/a.example/nginx.conf_own");
        std::os::unix::fs::symlink(dir.join("secret"), &link).expect("link");
        if nix::unistd::geteuid().is_root() {
            std::os::unix::fs::lchown(&link, Some(65534), None).expect("owner");
        }
        let check = PANEL_STREAM.find("roots_way() {").expect("link check");
        let check = &PANEL_STREAM[check..];
        let check = &check[..check.find("\n}\n").expect("its end") + 3];
        let script = format!(
            "set -euo pipefail\ncd \"$1\"\naccount=bob data=data s=s root=srv/bob\n\
             plain() {{ :; }}\n{check}\
             field() {{ printf '%s\\n' \"$1\" | sed -n \"s/^\\(.* \\)\\?$2='\\([^']*\\)'.*/\\2/p\"; }}\n\
             lines() {{ [ ! -f \"$1\" ] || cat -- \"$1\"; }}\n{}",
            &PANEL_STREAM[start..end]
        );
        let ran = std::process::Command::new("bash")
            .args(["-c", &script, "records"])
            .arg(&*dir)
            .output()
            .expect("bash");
        assert!(
            ran.status.success(),
            "{}",
            String::from_utf8_lossy(&ran.stderr)
        );
        let read = |rel: &str| std::fs::read_to_string(dir.join(rel)).ok();
        assert_eq!(
            read("s/web/a.example/conf/apache2.conf").as_deref(),
            Some(socket)
        );
        assert_eq!(
            read("s/web/a.example/hestia/a.example.crt").as_deref(),
            Some("crt\n")
        );
        assert!(read("s/web/a.example/conf/nginx.conf_own").is_none());
        assert!(read("s/web/b.example/hestia/web.conf").is_some());
        assert!(read("s/web/b.example/conf/nginx.conf").is_none());
    }

    /// The whole Plesk step, run by bash with the panel's tools and records stood in for.
    #[test]
    fn a_plesk_stream_finds_the_folder_and_names_what_it_leaves() {
        let start = PANEL_STREAM.find("\nplesk)\n").expect("plesk") + "\nplesk)\n".len();
        let step = &PANEL_STREAM[start..];
        let step = &step[..step.find("    ;;\ncyberpanel)").expect("end of plesk")];
        let helpers = PANEL_STREAM.find("fail() {").expect("helpers");
        let helpers = &PANEL_STREAM[helpers..];
        let helpers = &helpers[..helpers
            .find("# Whether the records")
            .expect("end of helpers")];
        let dir = crate::test_dir::TestDir::new("xpanel-stream-plesk");
        let base = std::fs::canonicalize(&*dir).expect("base");
        let base = base.to_str().expect("utf8");
        let file = |rel: &str, text: &str| {
            let path = dir.join(rel);
            std::fs::create_dir_all(path.parent().expect("folder")).expect("folder");
            std::fs::write(path, text).expect("file");
        };
        file(
            "psa.conf",
            &format!("HTTPD_VHOSTS_D {base}/sites\nPLESK_MAILNAMES_D {base}/mail/\n"),
        );
        // One subscription lies behind a link, the other holds a folder of somebody else.
        file("disk2/a.example/httpdocs/index.php", "a");
        std::fs::create_dir_all(dir.join("sites/chroot/usr")).expect("chroot");
        std::os::unix::fs::symlink(dir.join("disk2/a.example"), dir.join("sites/a.example"))
            .expect("link");
        for rel in ["httpdocs/x", "shared pages/x", "logs/x", "usr/x"] {
            file(&format!("sites/b.example/{rel}"), "b");
        }
        for name in ["a.example", "b.example"] {
            file(&format!("mail/{name}/info/Maildir/cur/1"), "mail");
        }
        std::os::unix::fs::symlink("b.example", dir.join("mail/c.example")).expect("link");
        file("sites/system/b.example/conf/vhost_nginx.conf", "gzip on;\n");
        std::os::unix::fs::symlink(
            "/etc/passwd",
            dir.join("sites/system/b.example/conf/vhost.conf"),
        )
        .expect("link");
        let answers = r#"plesk() {
    if [ "$1" = bin ]; then tar --create --file="${!##*=}" --files-from=/dev/null; return; fi
    if [ "$2" = dump ]; then echo "-- ${!#}"; return; fi
    case $3 in
    "SELECT id FROM domains"*) echo 7 ;;
    "SELECT s.login FROM hosting"*) echo "$login" ;;
    "SELECT t.name"*) echo Gold ;;
    "SELECT public_ip_address"*) return 1 ;;
    "SELECT DISTINCT s.login, s.quota"*) printf 'up\t1048576\n' ;;
    "SELECT b.name"*) printf 'shop\nshop.old\nodd$name\n' ;;
    "SELECT DISTINCT SUBSTRING_INDEX"*) printf 'httpdocs\n' ;;
    "SELECT name FROM domains"*) printf '%s\nc.example\n' "$account" ;;
    esac
}
"#;
        let step = step
            .replace("/etc/psa/psa.conf", &format!("{base}/psa.conf"))
            .replace("/usr/sbin/plesk", "plesk");
        let run = |account: &str, login: &str, records: &str| {
            let out = dir.join(format!("{account}-{login}-{records}"));
            std::fs::create_dir_all(out.join("settings")).expect("out");
            let script = format!(
                "set -euo pipefail\nexport LC_ALL=C\naccount=$1 login=$2 records=$3 dir=$4 s=$4/settings\n{helpers}{answers}cd /\n{step}"
            );
            let ran = std::process::Command::new("bash")
                .args(["-c", &script, "stream", account, login, records])
                .arg(&out)
                .output()
                .expect("bash");
            let said = String::from_utf8_lossy(&ran.stderr).into_owned();
            let read = move |rel: &str| {
                let text = std::fs::read_to_string(out.join(rel)).unwrap_or_default();
                text.replace('\0', "\n")
            };
            (ran.status.success(), said, read)
        };
        let me = String::from_utf8(
            std::process::Command::new("id")
                .arg("-un")
                .output()
                .expect("id")
                .stdout,
        )
        .expect("utf8");
        let base = base.trim_start_matches('/');

        let (ok, said, read) = run("a.example", me.trim(), "");
        assert!(ok, "{said}");
        assert_eq!(
            read("members"),
            format!("{base}/disk2/a.example/httpdocs\n{base}/mail/a.example\n")
        );
        let folders = format!("/{base}/sites/a.example\n/{base}/disk2/a.example\n");
        assert_eq!(
            (read("vhost"), read("settings/vhost")),
            (folders.clone(), folders)
        );
        assert_eq!(read("settings/left"), format!("/{base}/mail/c.example\n"));
        assert_eq!(read("settings/quotas"), "up\t1048576\n");
        // An older Plesk has no public addresses; the account comes without them.
        assert_eq!(read("settings/addresses"), "");
        for (name, dumped) in [("shop", true), ("shop.old", true), ("odd$name", false)] {
            let dump = format!("settings/databases/{name}.sql.gz");
            let path = dir.join(format!("a.example-{}-", me.trim())).join(dump);
            assert_eq!(path.exists(), dumped, "{name}");
        }

        // Nothing in the folder is the login's: the folder the site is served from comes, the
        // rest is named, and Plesk's logs and jail are neither.
        let (ok, said, read) = run("b.example", "daemon", "1");
        assert!(ok, "{said}");
        assert_eq!(
            read("members"),
            format!("{base}/sites/b.example/httpdocs\n{base}/mail/b.example\n")
        );
        assert_eq!(
            read("settings/left"),
            format!(
                "/{base}/sites/b.example/shared pages\n/{base}/sites/system/b.example/conf/vhost.conf\n/{base}/mail/c.example\n"
            )
        );
        assert_eq!(
            (
                read("settings/directives/b.example/vhost_nginx.conf"),
                read("settings/directives/b.example/vhost.conf")
            ),
            ("gzip on;\n".to_owned(), String::new())
        );
        assert_eq!(read("databases"), "shop\nshop.old\n");
        // A link to a folder of somebody else is not followed.
        let (ok, said, _) = run("a.example", "daemon", "1");
        assert!(
            !ok && said.contains("a link to a folder of another user"),
            "{said}"
        );
    }

    /// The archive step itself, run by bash and the system's GNU tar, with and without members.
    #[test]
    fn the_archive_step_writes_the_settings_alone_and_with_the_members() {
        let start = PANEL_STREAM.find("\nsettings=(.)\n").expect("archive step");
        let end = start + PANEL_STREAM[start..].find("\n}\n").expect("end of main");
        let step = &PANEL_STREAM[start..end];
        let dir = crate::test_dir::TestDir::new("xpanel-stream-tar");
        let (s, home) = (dir.join("s"), dir.join("home"));
        std::fs::create_dir_all(&s).expect("settings");
        std::fs::create_dir_all(&home).expect("home");
        std::fs::write(s.join("user.conf"), "x\n").expect("settings file");
        std::fs::write(home.join("index.html"), "y\n").expect("home file");
        let member = home
            .to_str()
            .expect("utf8")
            .trim_start_matches('/')
            .to_owned();
        for members in [String::new(), member] {
            let out = dir.join("out.tgz");
            let script = format!(
                "set -eu\nfail() {{ echo \"$1\" >&2; exit 1; }}\nexec 3>\"$1\" 4>&2\ns=\"$2\" dir=\"${{1%/*}}\" part=whole\noptions=()\nmembers=({members})\n{step}\n"
            );
            let ran = std::process::Command::new("bash")
                .args(["-c", &script, "step"])
                .args([&out, &s])
                .output()
                .expect("bash");
            assert!(
                ran.status.success(),
                "{}",
                String::from_utf8_lossy(&ran.stderr)
            );
            let listed = std::process::Command::new("tar")
                .args(["--list", "--gzip", "--file"])
                .arg(&out)
                .output()
                .expect("tar");
            let names = String::from_utf8_lossy(&listed.stdout).into_owned();
            assert!(names.lines().any(|n| n == "./user.conf"), "{names}");
            let with_home = names.lines().any(|n| n.ends_with("home/index.html"));
            assert_eq!(with_home, !members.is_empty(), "{names}");
        }
    }

    /// Some sources have bash 4.2 and coreutils 8.22: an empty list counts as unset there under
    /// `set -u`, and `comm` knows no `-z`.
    #[test]
    fn what_a_subscription_leaves_behind_is_named_with_the_tools_of_an_old_source() {
        for script in [PANEL_STREAM.as_str(), crate::cpanel_import::generic::FACTS] {
            let bare = r#" "${options[@]}""#;
            assert!(!script.contains(bare) && !script.contains("comm -z"));
        }
        let start = PANEL_STREAM
            .find("    declare -A taken=()\n")
            .expect("start");
        let end = start + PANEL_STREAM[start..].find("    domains=$(").expect("end");
        let dir = crate::test_dir::TestDir::new("xpanel-stream-left");
        for folder in [
            "sub/one here",
            "sub/x]y",
            "sub/$(id)",
            "sub/bin",
            "sub/logs",
            "chroot/bin",
        ] {
            std::fs::create_dir_all(dir.join(folder)).expect("folder");
        }
        let taken = format!("{}\0", dir.join("sub/x]y").display());
        std::fs::write(dir.join("members"), taken).expect("members");
        let script = format!(
            "set -euo pipefail\ncd \"$1\"\ndir=$1 s=$1 vhosts=$1 root=$1/sub\npiece() {{\n{}}}\npiece\n",
            &PANEL_STREAM[start..end]
        );
        let ran = std::process::Command::new("bash")
            .args(["-c", &script, "left"])
            .arg(&*dir)
            .output()
            .expect("bash");
        assert!(
            ran.status.success(),
            "{}",
            String::from_utf8_lossy(&ran.stderr)
        );
        let left = std::fs::read_to_string(dir.join("left")).expect("left");
        let names: Vec<&str> = left.lines().filter_map(|l| l.rsplit('/').next()).collect();
        assert_eq!(names, ["$(id)", "one here"]);
    }

    #[test]
    fn the_settings_part_alone_has_no_dump_and_no_content_and_names_the_databases() {
        // HestiaCP, Plesk and aaPanel each name a database instead of dumping it, CyberPanel too.
        assert_eq!(
            PANEL_STREAM
                .matches(r#"printf '%s\n' "$db" >> "$dir/databases""#)
                .count(),
            3
        );
        assert!(PANEL_STREAM.contains("    if records:\n"));
        // The one tar then carries the settings folder and no member.
        assert!(PANEL_STREAM.contains("settings) members=() ;;"));
    }

    #[test]
    fn a_stream_is_one_script_run_and_a_sync_names_its_parts() {
        let dir = "/root/xpanel-transfer-1";
        let all = stream_command("hestia", "bob.smith", dir, "whole");
        assert_eq!(all[6..9], ["/bin/bash", "-s", "--"]);
        assert_eq!(all[9..], ["hestia", "bob.smith", dir, "whole"]);
        // Dumps are made anew for the whole and for a sync, and nothing reaches the output before
        // the one tar.
        assert!(PANEL_STREAM.contains("case $part in settings|list) records=1 ;; esac"));
        assert!(PANEL_STREAM.contains(r#"exec 3>&1 4>&2 >"$dir/log" 2>&1"#));
        assert_eq!(PANEL_STREAM.matches(">&3").count(), 1);
        assert!(PANEL_STREAM.trim_end().ends_with(r#"main "$@" </dev/null"#));
    }

    #[test]
    fn the_reviewed_method_controls_both_parts_and_a_sync_names_its_files() {
        let source = Source {
            host: "source.example.test".to_owned(),
            port: 2222,
        };
        assert!(package_command("bob", "/root/path").contains(&"--skiphomedir"));
        let known = Path::new("/root/pin");
        let body = json!({"method":"tar"});
        assert!(Method::parse("bob", &json!({"method":"rsync"}), false).is_err());
        let site = Method::Site {
            uid: 1002,
            domain: "bob.example.test",
            databases: vec![],
        };
        let words = |method: &Method<'_>, part| {
            let argv = home_command(method, &source, known, "/home/bob", "bob", &part);
            assert!(argv.contains(&"StrictHostKeyChecking=yes".to_owned()));
            argv.join(" ")
        };
        for sync in [false, true] {
            let tar = Method::parse("bob", &body, sync).unwrap();
            assert!(words(&tar, Part::Whole).ends_with(" -- ."));
            assert!(words(&tar, Part::Named("/root/x/names")).ends_with("< /root/x/names"));
        }
        // A plain site is read as its own user.
        for part in [Part::Whole, Part::List, Part::Named("/root/x/names")] {
            assert!(words(&site, part).contains("/usr/sbin/runuser -u bob -- /usr/bin/"));
        }
        assert!(words(&site, Part::Whole).ends_with(" -- public_html"));
    }
}
