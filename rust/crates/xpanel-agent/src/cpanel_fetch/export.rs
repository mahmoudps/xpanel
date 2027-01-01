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
    /// The account as it lies on the source panel's disk, with no backup packed there first;
    /// `account` is its name there.
    PanelStream {
        panel: &'a str,
        account: &'a str,
    },
}

/// The panels whose accounts [`PANEL_STREAM`] can send. cPanel and plain servers have their own
/// methods; `linux` is a server without a panel, whose way Virtualmin and CloudPanel share.
///
/// No panel's own backup is run. CyberPanel's has no place for a site's forwarders, FTP accounts,
/// cron jobs and suspension, for the mail of its child domains or for what its database users
/// are granted. HestiaCP's leaves out the database users made beside the panel, in older releases
/// the events, the settings of a site's PHP, and what the customer keeps out of backups. Plesk's
/// leaves out a database that has a view whose definer is gone, the database users made beside the
/// panel, and every file the site's own user cannot read. DirectAdmin's leaves out folders of the
/// home by their names, what its web servers really serve and the PHP versions behind its numbers.
/// None can say what changed since it was made.
const STREAM_PANELS: [&str; 8] = [
    "plesk",
    "hestia",
    "directadmin",
    "cyberpanel",
    "aapanel",
    "virtualmin",
    "cloudpanel",
    "linux",
];

/// Whether accounts of `panel` are fetched as its stream.
pub(super) fn is_panel(panel: &str) -> bool {
    STREAM_PANELS.contains(&panel)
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
            // The records of accounts that once came as a panel's own backup say `panel`.
            Some("panel" | "panelStream") => {
                let panel = body["panel"]
                    .as_str()
                    .filter(|p| is_panel(p))
                    .ok_or_else(|| invalid("the source panel is invalid"))?;
                let account = body["sourceAccount"]
                    .as_str()
                    .filter(|a| is_panel_account(panel, a))
                    .ok_or_else(|| invalid("the source account is invalid"))?;
                Ok(Self::PanelStream { panel, account })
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

/// The comment among the grants of a source whose `mysql.user` cannot be read.
pub(crate) const USERS_SHUT: &str = "-- mysql.user cannot be read";

/// `script` with [`DUMP_DATABASE`] and the options of every dump where it names them.
fn with_dumps(script: &str) -> String {
    script
        .replace("\n@DUMP_DATABASE@\n", DUMP_DATABASE)
        .replace("@AAPANEL@", &aapanel())
        .replace("@DATABASE_LOGIN@", include_str!("database_login.sh"))
        .replace("@CYBERPANEL@", include_str!("cyberpanel.py"))
        .replace("@NAMED_FILE@", NAMED_FILE)
        .replace("@USERS_SHUT@", USERS_SHUT)
        .replace("@DUMP_OPTIONS@", &xpanel_os::db::DUMP_OPTIONS.join(" "))
}

/// [`PANEL_STREAM`] for an account that [`generic::asks_services`] of, which `takes` what it lists.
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
/// from its records in the form of its `meta.xml`, DirectAdmin's as the `backup/` folder of its own
/// backup lays them out. `pleskbackup` keeps its working files in Plesk's own dump folders while it
/// runs.
///
/// A stream also carries what the server holds and the panel's backup leaves out. Every dump has
/// the database's routines and events. HestiaCP's has `hestia/grants.sql` and
/// `hestia/grants-auth.json`: every account granted one of the databases with all it is granted
/// and its stored password, as cPanel's `mysql.sql` and `mysql.sql-auth.json` hold them; and each
/// site's server files, whose PHP-FPM socket names the version behind a pool template, with the
/// pool itself as `php-<version>.conf`; `hestia/error-pages` has the hash of every site's error
/// pages and of the ones a new site gets; `hestia/ftp-system` names the server's FTP service.
/// Plesk's has `grants.sql` and `grants-auth.json` with the same. DirectAdmin's has them in
/// `backup/server/`, beside what the server knows of the account: its `passwd` line, the
/// configuration its web servers run, its PHP-FPM pools and the versions of `options.conf`, the
/// DKIM selector, the administrators (`admin.list`), the databases of another name that its users
/// may use (`other-databases`), and the size of the backups in the home that stay there
/// (`left-out`).
/// CyberPanel's has `stream.json` (the site's suspension, its user's crontab, its FTP accounts,
/// mail forwardings and pipes, the mailboxes of its child domains, its DNS records with their
/// times, and `SHOW GRANTS` of every database account) and `child-vmail/<domain>`, the mail folders of those child domains; its
/// `meta.xml` comes without the owner's key to the old panel's API.
///
/// With `part` = `settings` (the in-place read) the output holds the settings alone: no dump
/// and no content folder. The name of each database a dump would have been made of goes to
/// `$dir/databases`, one a line; `$dir/members` and `$dir/vhost` (Plesk), `$dir/excluded`,
/// `$dir/childmail` and `$dir/certificates` (CyberPanel) and `$dir/mail` (DirectAdmin, where the
/// account's mail is on another disk) are written as for a stream, and the caller reads the content
/// where it lies.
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
# Every account with a grant on database $1, one made beside the panel too, with all it is granted
# and its stored password. The server keeps the name with `_` escaped. `raw` is the panel's client.
take_grants() {
    local users=mysql.user stored="u.plugin, u.authentication_string" granted
    # MariaDB's `mysql.user` is a view, which nobody can read once its owner `mariadb.sys` is deleted,
    # as the installer of HestiaCP 1.4 did. The accounts themselves are in `mysql.global_priv`.
    if ! raw -e "SELECT 1 FROM mysql.user LIMIT 1" > /dev/null; then
        users="(SELECT User, Host, JSON_VALUE(Priv, '\$.plugin') plugin,
            JSON_VALUE(Priv, '\$.authentication_string') authentication_string FROM mysql.global_priv)"
        echo '@USERS_SHUT@' >> "$dir/grants"
    # MariaDB before 10.4 and MySQL before 5.7 keep the usual password in a column of its own.
    elif raw -e "SELECT Password FROM mysql.user LIMIT 1" > /dev/null; then
        stored="IF(u.plugin = '', 'mysql_native_password', u.plugin),
            COALESCE(NULLIF(u.authentication_string, ''), u.Password)"
    fi
    granted="FROM $users u JOIN mysql.db d ON d.User = u.User AND d.Host = u.Host
        WHERE REPLACE(d.Db, CHAR(92), '') = '$1'"
    raw -e "SELECT DISTINCT CONCAT('SHOW GRANTS FOR ', QUOTE(u.User), '@', QUOTE(u.Host), ';') $granted" > "$dir/show"
    raw < "$dir/show" | sed 's/$/;/' >> "$dir/grants"
    raw -e "SELECT u.User, u.Host, $stored $granted" >> "$dir/auth"
}
# All that was taken, to folder $1. Only a name, a host and a hash that need no escaping are written.
write_grants() {
    sort -u "$dir/grants" > "$1/grants.sql"
    sort -u "$dir/auth" | awk -F'\t' '
        $1 ~ /^[A-Za-z0-9_.-]+$/ && $2 ~ /^[A-Za-z0-9_.%:-]+$/ && $3 == "mysql_native_password" && $4 ~ /^[*][0-9A-Fa-f]+$/ {
            hosts[$1] = hosts[$1] (hosts[$1] == "" ? "" : ",") "\"" $2 "\":{\"auth_plugin\":\"" $3 "\",\"pass_hash\":\"" $4 "\"}"
        }
        END { printf "{"; for (u in hosts) { printf "%s\"%s\":{%s}", sep, u, hosts[u]; sep = "," }; print "}" }
    ' > "$1/grants-auth.json"
}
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
    # The server's FTP service, which lets the account itself in; empty where there is none.
    cat -- "$conf/hestia.conf" "$conf/vesta.conf" 2>/dev/null \
        | sed -n "s/^FTP_SYSTEM='\([^']*\)'.*/\1/p" > "$s/hestia/ftp-system" || :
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
                # The site's PHP settings, in a pool of its own or in the one of the account.
                for f in "/etc/php/"*"/fpm/pool.d/$account.conf" "/etc/php/"*"/fpm/pool.d/$d.conf"; do
                    v=${f#/etc/php/}
                    [ ! -f "$f" ] || cp -- "$f" "$s/web/$d/conf/php-${v%%/*}.conf"
                done
                ;;
            mail) set -- "$data/mail/$d".* "$data/mail/"*"@$d".* ;;
            dns) set -- "$data/dns/$d.conf" ;;
            esac
            for f; do [ ! -f "$f" ] || cp -- "$f" "$s/$kind/$d/hestia/"; done
        done < <(lines "$data/$kind.conf")
    done
    # Which error pages HestiaCP made and which the customer did, by their content.
    for f in "$HESTIA/data/templates/web/skel/document_errors/"*.html "$root/web/"*/document_errors/*.html; do
        if [ -f "$f" ] && roots_way "$f"; then sha256sum -- "$f"; fi
    done > "$s/hestia/error-pages"
    dump=/usr/bin/mariadb-dump client=/usr/bin/mariadb
    [ -f "$dump" ] || dump=mysqldump
    [ -f "$client" ] || client=mysql
@DUMP_DATABASE@
    raw() { "$client" "--defaults-file=$dir/login" -NBr "$@"; }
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
        take_grants "$db"
    done < <(lines "$data/db.conf")
    write_grants "$s/hestia"
    # The home without HestiaCP's own server files, its scratch folder and the web logs.
    options=(--anchored --no-wildcards-match-slash "--exclude=$root/conf"
        "--exclude=$root/tmp" "--exclude=$root/web/*/logs/*"
        "--transform=s,^$(rx "$root")\(/\|\$\),home\1,rhS")
    members=("$root")
    ;;
plesk)
    psa() { awk -v k="$1" '$1 == k { print $2; exit }' /etc/psa/psa.conf; }
    sql() { /usr/sbin/plesk db -Ne "$1"; }
    raw() { /usr/sbin/plesk db -NBr "$@"; }
    vhosts=$(psa HTTPD_VHOSTS_D) boxes=$(psa PLESK_MAILNAMES_D) lists=$(psa MAILMAN_VAR_D)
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
    # The description calls every task of a suspended account off; its crontab tells them apart.
    crontab -l -u "$owner" > "$s/crontab" 2>/dev/null || :
    root=${root#/}
    # The public address of each of the server's own, where a router stands between. A Plesk
    # that knows none has no such column.
    sql "SELECT public_ip_address FROM IP_Addresses WHERE public_ip_address <> ''" > "$s/addresses" || :
    sql "SELECT DISTINCT s.login, s.quota FROM ftp_users f JOIN sys_users s ON s.id = f.sys_user_id JOIN domains d ON d.id = f.dom_id WHERE s.quota > 0 AND (d.id = $id OR d.webspace_id = $id)" > "$s/quotas"
    # Plesk's first local server is its own; the dump command reaches no other. The review names a
    # database on another server, and one whose name is no file name.
    databases=$(sql "SELECT b.name FROM data_bases b JOIN domains d ON d.id = b.dom_id WHERE b.type = 'mysql' AND COALESCE(b.db_server_id, 0) IN (0, (SELECT MIN(id) FROM DatabaseServers WHERE type = 'mysql' AND host = 'localhost')) AND (d.id = $id OR d.webspace_id = $id)")
    : > "$dir/grants"
    : > "$dir/auth"
    while IFS= read -r db; do
        case $db in ''|[-.]*|*[!A-Za-z0-9_.-]*) continue ;; esac
        take_grants "$db"
        if [ -n "$records" ]; then
            printf '%s\n' "$db" >> "$dir/databases"
            continue
        fi
        /usr/sbin/plesk db dump @DUMP_OPTIONS@ "$db" | gzip > "$s/databases/$db.sql.gz"
    done <<< "$databases"
    write_grants "$s"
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
    # The character set Apache gives the pages of every site: the last line outside a section counts.
    cat /etc/httpd/conf/httpd.conf /etc/httpd/conf.d/*.conf \
        /etc/apache2/apache2.conf /etc/apache2/conf-enabled/*.conf 2>/dev/null |
        awk '/^[ \t]*<\// { n--; next } /^[ \t]*</ { n++; next }
            !n && tolower($1) == "adddefaultcharset" { set = $2 } END { print set }' > "$s/charset" || :
    domains=$(sql "SELECT name FROM domains WHERE id = $id OR webspace_id = $id")
    while IFS= read -r d; do
        plain "$d"
        # Mailman's own file of each list: the description names only its members and owners.
        sql "SELECT l.name FROM MailLists l JOIN domains d ON d.id = l.dom_id WHERE d.name = '$d'" < /dev/null |
            while IFS= read -r l; do
                case $l in ''|.*|*/*) continue ;; esac
                f=${lists:-/var/lib/mailman}/lists/${l,,}/config.pck
                [ ! -L "$f" ] && [ -f "$f" ] || continue
                mkdir -p "$s/lists/$d"
                cp -- "$f" "$s/lists/$d/$l"
            done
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
        # Plesk itself writes what Passenger runs into the files of its web servers.
        for f in nginx.conf httpd.conf; do
            if [ -f "$conf/$f" ] && grep -qiE '^[[:space:]]*passenger' "$conf/$f"; then
                mkdir -p "$s/directives/$d"
                grep -iE '^[[:space:]]*(passenger|SetEnv[[:space:]])' "$conf/$f" > "$s/directives/$d/passenger-$f"
            fi
        done
    done <<< "$domains"
    options=("--transform=s,^$(rx "$root")/,home/,rhS" "--transform=s,^$(rx "${boxes#/}")/,mail/,rhS")
    members=(--null "--files-from=$dir/members")
    ;;
directadmin)
    base=/usr/local/directadmin
    # Its program prints every setting, its file holds the changed ones.
    conf=$("$base/directadmin" c 2>/dev/null || :; cat -- "$base/conf/directadmin.conf" 2>/dev/null || :)
    # The value of $1 in text $2.
    value() { awk -v k="$1=" 'index($0, k) == 1 { print substr($0, length(k) + 1); exit }' <<< "$2"; }
    # The folder that setting $1 names, or $2; `./` is DirectAdmin's own.
    folder() {
        local at
        at=$(value "$1" "$conf")
        at=${at:-$2}
        case $at in ./*) at=$base/${at#./} ;; esac
        printf '%s\n' "${at%/}"
    }
    data=$(folder usersdir ./data/users)/$account
    zones=$(folder nameddir /var/named) routes=$(folder emailvirtual /etc/virtual)
    [ -f "$data/user.conf" ] || fail "DirectAdmin has no account $account"
    mkdir -p "$s/backup/server"
    # Copies record file $1 to $2 of the settings, where the server has it.
    take() {
        [ -f "$1" ] || return 0
        [ ! -L "$1" ] || [ "$(stat -c %u -- "$1")" = 0 ] || fail "$1 is a link that root did not make"
        cp -- "$1" "$s/backup/$2"
    }
    awk -F: -v u="$account" '$1 == u' /etc/passwd > "$s/backup/server/passwd"
    [ -s "$s/backup/server/passwd" ] || fail "the system has no user $account"
    awk -F: -v u="$account" '$1 == u { print $2 }' /etc/shadow > "$s/backup/.shadow"
    root=$(awk -F: '{ print $6; exit }' "$s/backup/server/passwd")
    roots_way "$root" && root=$(readlink -e -- "$root") && [ -d "$root" ] && [ "$root" != / ] ||
        fail "the home of $account is not there"
    root=${root#/}
    take "$data/user.conf" user.conf
    take "$data/crontab.conf" crontab.conf
    # What the web servers really serve, the pools, and the PHP versions behind the numbers of the
    # records. The other options hold passwords.
    for f in "$data"/{httpd,nginx,openlitespeed}.conf "$data"/php/php-fpm*.conf; do take "$f" "server/${f##*/}"; done
    sed -n '/^php[0-9]_\(release\|mode\)=/p' "$base/custombuild/options.conf" > "$s/backup/server/options.conf" || :
    value dkim_selector "$conf" > "$s/backup/server/dkim_selector"
    admins=$(folder admindir ./data/admin)
    take "$admins/admin.list" server/admin.list
    # Every address of the server, and the errors whose page Apache takes from the site's folder.
    { cat -- "$admins/ip.list" 2>/dev/null || :; hostname -I 2>/dev/null | tr ' ' '\n' || :; } > "$s/backup/server/addresses"
    sed -n 's|^[[:space:]]*ErrorDocument[[:space:]]\+\([45][0-9][0-9]\)[[:space:]]\+/\1\.shtml[[:space:]]*$|\1|p' \
        /etc/httpd/conf/httpd.conf /etc/httpd/conf/extra/*.conf 2>/dev/null > "$s/backup/server/error-pages" || :
    while read -r d _ || [ -n "$d" ]; do
        [ -n "$d" ] || continue
        plain "$d"
        own=$data/domains/$d
        mkdir -p "$s/backup/$d/email/reply" "$s/backup/$d/email/majordomo/lists"
        for f in "$own".{conf,subdomains.docroot.override,php.ini,ip_list,key,cert,cacert} "$own".cust_*; do
            take "$f" "$d/domain.${f#"$own".}"
        done
        take "$own.subdomains" "$d/subdomain.list"
        take "$own.pointers" "$d/domain.pointers"
        # The line DirectAdmin's own backup adds: whether this server takes the domain's mail.
        if [ -f "$routes/domains" ] && [ -f "$own.conf" ]; then
            here=0
            ! grep -qixF -- "$d" "$routes/domains" || here=1
            printf '\nlocal_domain=%s\n' "$here" >> "$s/backup/$d/domain.conf"
        fi
        take "$zones/$d.db" "$d/$d.db"
        [ ! -f "$own.pointers" ] || while IFS='=' read -r f _ || [ -n "$f" ]; do
            [ -n "$f" ] || continue
            plain "$f"
            take "$zones/$f.db" "$d/$f.db"
        done < "$own.pointers"
        # ProFTPD reads this file, and DirectAdmin makes Pure-FTPd's own database of it.
        [ ! -f /etc/proftpd.passwd ] || awk -F: -v u="$account" -v d="@$d" '
            function form(v) { gsub(/%/, "%25", v); gsub(/&/, "%26", v); gsub(/[+]/, "%2B", v); return v }
            NF > 5 && ($1 == u || substr($1, length($1) - length(d) + 1) == d) {
                printf "%s=passwd=%s&path=%s\n", $1, form($2), form($6)
            }
        ' /etc/proftpd.passwd > "$s/backup/$d/ftp.passwd"
        # DirectAdmin renames the mail folder of a domain it suspended.
        box=$routes/$d
        [ -d "$box" ] || box=${box}_off
        for f in "$box"/{passwd,aliases,quota,autoresponder.conf,vacation.conf,dkim.private.key,dkim.public.key} \
            "$box"/reply/*.{msg,headers,subject,once_time} "$box"/majordomo/lists/*; do
            take "$f" "$d/email/${f#"$box"/}"
        done
        take "$box/filter.conf" "$d/email/email.conf"
    done < "$data/domains.list"
    # The first of the programs $@ there is: the database server may be one DirectAdmin built.
    program() {
        local at name
        for at in /usr/local/mysql/bin /usr/local/bin /usr/bin; do
            for name; do
                if [ -x "$at/$name" ]; then printf '%s\n' "$at/$name"; return; fi
            done
        done
    }
    dump=$(program mariadb-dump mysqldump) client=$(program mariadb mysql)
    # `:` answers nothing, as a server without databases does.
    if grep -qsx mysql_inst=no "$base/custombuild/options.conf"; then client=${client:-:}; fi
    [ -n "$client" ] || fail "the server has no database client"
    login=$base/conf/my.cnf
    if [ "$client" != : ] && [ ! -f "$login" ]; then
        login=$dir/login
        own=$(sed 's/\\/\\\\/g' "$(folder mysqlconf ./conf/mysql.conf)")
        host=$(value host "$own")
        printf "[client]\nuser='%s'\npassword='%s'\nhost='%s'\n" "$(value user "$own")" \
            "$(value passwd "$own")" "${host:-localhost}" > "$login"
    fi
    # The client would take root's own login from the home it runs in over this one.
    export HOME=$dir
@DUMP_DATABASE@
    raw() { "$client" "--defaults-extra-file=$login" -NBr "$@"; }
    : > "$dir/grants"
    : > "$dir/auth"
    raw -e "SELECT SCHEMA_NAME FROM information_schema.SCHEMATA WHERE LEFT(SCHEMA_NAME, CHAR_LENGTH('${account}_')) = BINARY '${account}_'" > "$dir/schemas"
    while IFS= read -r db; do
        case $db in *[!A-Za-z0-9_.-]*) printf '%s\n' "$db" >> "$s/backup/server/undumped"; continue ;; esac
        if [ -n "$records" ]; then
            printf '%s\n' "$db" >> "$dir/databases"
        else
            dump_database "$db" "--defaults-extra-file=$login" | gzip > "$s/backup/$db.sql.gz"
        fi
        take_grants "$db"
    done < "$dir/schemas"
    write_grants "$s/backup/server"
    # The databases of another name that the account's database users may use as well.
    raw -e "SELECT DISTINCT REPLACE(Db, CHAR(92), '') FROM mysql.db WHERE User = '$account' OR LEFT(User, CHAR_LENGTH('${account}_')) = '${account}_'" |
        awk -v own="${account}_" 'index($0, own) != 1 && !index($0, "%")' > "$s/backup/server/other-databases"
    # What DirectAdmin backed up into the home stays out of the copy, with its size in the review.
    : > "$dir/excluded"
    for f in backups user_backups admin_backups; do
        [ "$part" != settings ] && [ -d "$root/$f" ] && [ ! -L "$root/$f" ] || continue
        find "$root/$f" -maxdepth 2 -regextype posix-extended -type f ! -name '*[[:cntrl:]]*' \
            -regex '.*/(backup-[A-Z][a-z]{2}-[0-9]{1,2}-[0-9]{4}-[0-9]+|(user|reseller|admin)\.[^/]+)\.tar(\.gz|\.zst)?(\.enc)?' \
            -printf '%s\t%p\n' > "$dir/archives"
        cut -f 2- "$dir/archives" >> "$dir/excluded"
        awk -v f="$f" '{ n += $1 } END { if (NR) printf "%s\t%.0f\n", f, n }' "$dir/archives" >> "$s/backup/server/left-out"
    done
    options=(--anchored --no-wildcards "--exclude-from=$dir/excluded")
    members=("$root")
    # A server may keep all mail on another disk, where the home has only links to it.
    mail=$(value mail_partition "$(cat -- "$data/user.conf")")
    mail=${mail:-$(value mail_partition "$conf")}
    [ -z "$mail" ] || mail=$(readlink -e -- "$mail/$account") || mail=
    if [ -n "$mail" ] && [ "$mail" != "/$root" ]; then
        printf '%s\n' "$mail" > "$dir/mail"
        mail=${mail#/}
        for f in imap Maildir; do
            [ ! -L "$root/$f" ] || printf '%s\n' "$root/$f" >> "$dir/excluded"
            [ -L "$mail/$f" ] || [ ! -d "$mail/$f" ] || members+=("$mail/$f")
        done
        options+=("--transform=s,^$(rx "$mail")/imap\(/\|\$\),imap\1,rhS"
            "--transform=s,^$(rx "$mail")/Maildir\(/\|\$\),home/Maildir\1,rhS")
    fi
    options+=("--transform=s,^$(rx "$root")/\(domains\|imap\)\(/\|\$\),\1\2,rhS"
        "--transform=s,^$(rx "$root")\(/\|\$\),home\1,rhS")
    ;;
cyberpanel)
    # A home on another disk is a link in /home, which only root can write.
    home=$(readlink -f -- "/home/$account") && [ -d "$home" ] || fail "CyberPanel has no site $account"
    home=${home#/}
    /usr/local/CyberCP/bin/python - "$account" "$s" "$dir" "$home" <<'PY'
@CYBERPANEL@
PY
    dump=$(command -v mariadb-dump || command -v mysqldump)
@DUMP_DATABASE@
    while IFS= read -r db; do
        named "$db"
        if [ -n "$records" ]; then
            printf '%s\n' "$db" >> "$dir/databases"
        else
            dump_database "$db" "--defaults-file=$dir/login" | gzip > "$s/$db.sql.gz"
        fi
    done < "$dir/dumps"
    u=$(rx "$account")
    options=(--anchored "--transform=s,^home/vmail/$u\(/\|\$\),vmail\1,rhS"
        "--transform=s,^home/vmail/,child-vmail/,rhS" "--transform=s,^$(rx "$home")\(/\|\$\),public_html\1,rhS")
    while IFS= read -r name; do options+=("--exclude=$home/$name"); done < "$dir/excluded"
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
    /www/server/panel/pyenv/bin/python3 - "$account" "$s" "$dir" "$records" <<'PY'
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
    options=(--anchored --no-wildcards "--exclude-from=$dir/excluded"
        "--transform=s,^$(rx "$root")\(/\|\$\),home\1,rhS")
    members=("$root")
    while IFS=$'\t' read -r d folder; do
        plain "$d"
        options+=("--transform=s,^$(rx "$folder")\(/\|\$\),mail/$d\1,rhS")
        members+=("$folder")
    done < "$dir/mail"
    ;;
linux|virtualmin|cloudpanel)
    dump=/usr/bin/mariadb-dump home=
    [ -f "$dump" ] || dump=/usr/bin/mysqldump
@DUMP_DATABASE@
@DATABASE_LOGIN@
    database_login "$panel"
    [ -z "$database_password" ] || export MYSQL_PWD="$database_password"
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
            [ -n "$records" ] || dump_database "$first" "${database_way[@]}" | gzip > "$s/databases/$first.sql.gz"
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
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Part {
    /// The names of its files, as the readers of a list take them.
    List,
    /// The files its standard input names.
    Named,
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
    part: Part,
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
        Part::Named => remote.extend([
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
        Part::Named => {
            remote.extend(["--no-recursion", "--null", "--no-unquote", "--files-from=-"])
        }
        Part::List => remote.extend(["--", base]),
    }
    ssh_argv(source, known_hosts, &remote)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Runs the stream script for `account` of a DirectAdmin server whose files lie below `root`,
    /// as that server runs it from its own `/`. The database server answers a statement that holds
    /// the first of a pair with the second.
    pub(crate) fn directadmin_stream(
        root: &Path,
        answers: &[(&str, String)],
        [account, dir, part]: [&str; 3],
    ) -> std::process::Output {
        use std::io::Write;
        use std::os::unix::fs::PermissionsExt;
        let programs = crate::test_dir::TestDir::new("xpanel-directadmin-programs");
        for (n, (key, rows)) in answers.iter().enumerate() {
            std::fs::write(programs.join(format!("key.{n}")), key).expect("key");
            std::fs::write(programs.join(format!("rows.{n}")), rows).expect("rows");
        }
        let client = "#!/bin/sh\nfor said; do :; done\ncase \"$*\" in *' -e '*) ;; *) said=$(cat) ;; esac\n\
             for key in \"${0%/*}\"/key.*; do\n    [ -f \"$key\" ] || continue\n    \
             case $said in *\"$(cat \"$key\")\"*) cat \"${0%/*}/rows.${key##*.}\"; exit ;; esac\ndone\n\
             case $said in 'SELECT Password'*) exit 1 ;; esac\n";
        let dump = "#!/bin/sh\nfor db; do :; done\necho \"CREATE TABLE of_$db (id int);\"\n";
        for (name, text) in [("mysql", client), ("mysqldump", dump)] {
            std::fs::write(programs.join(name), text).expect("program");
            let mode = std::fs::Permissions::from_mode(0o755);
            std::fs::set_permissions(programs.join(name), mode).expect("mode");
        }
        let root = root.to_str().expect("utf8");
        let mut script = PANEL_STREAM.clone();
        for (at, here) in [
            (
                "base=/usr/local/directadmin\n",
                format!("base={root}/usr/local/directadmin\n"),
            ),
            (
                "case $at in ./*) at=$base/${at#./} ;; esac",
                format!("case $at in ./*) at=$base/${{at#./}} ;; *) at={root}$at ;; esac"),
            ),
            (
                "root=$(awk -F: '{ print $6; exit }'",
                format!("root={root}$(awk -F: '{{ print $6; exit }}'"),
            ),
            (
                "mail=$(readlink -e -- \"$mail/$account\")",
                format!("mail=$(readlink -e -- \"{root}$mail/$account\")"),
            ),
            (
                "/usr/local/mysql/bin /usr/local/bin /usr/bin",
                programs.display().to_string(),
            ),
            ("/etc/passwd", format!("{root}/etc/passwd")),
            ("/etc/shadow", format!("{root}/etc/shadow")),
            ("/etc/proftpd.passwd", format!("{root}/etc/proftpd.passwd")),
            ("/etc/httpd/conf", format!("{root}/etc/httpd/conf")),
            ("hostname -I", "echo 192.0.2.20 172.31.0.5".to_owned()),
        ] {
            assert!(script.contains(at), "{at}");
            script = script.replace(at, &here);
        }
        let mut ran = std::process::Command::new("/bin/bash")
            .args(["-s", "--", "directadmin", account, dir, part])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("bash");
        let mut input = ran.stdin.take().expect("stdin");
        input.write_all(script.as_bytes()).expect("script");
        drop(input);
        ran.wait_with_output().expect("bash")
    }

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
    fn an_account_of_a_panel_is_named_as_the_panel_does_and_always_comes_as_a_stream() {
        let body = |method: &str, panel: &str, account: &str| json!({"method":method, "panel":panel, "sourceAccount":account});
        for panel in STREAM_PANELS {
            let arm = regex::Regex::new(&format!(r"\n(\w+\|)*{panel}(\|\w+)*\)\n")).unwrap();
            assert!(arm.is_match(&PANEL_STREAM), "{panel}");
            let account = match panel {
                "hestia" => "bob.smith",
                "directadmin" | "virtualmin" | "cloudpanel" => "bob",
                _ => "shop.example.test",
            };
            // An account that first came as the panel's own backup is synced like the others.
            for (method, sync) in [
                ("panelStream", false),
                ("panelStream", true),
                ("panel", true),
            ] {
                let body = body(method, panel, account);
                assert!(
                    matches!(Method::parse("bob", &body, sync), Ok(Method::PanelStream { panel: p, account: a }) if p == panel && a == account)
                );
            }
        }
        for (panel, account) in [
            ("cpanel", "bob"),
            ("hestia", "--all"),
            ("directadmin", "bob;id"),
            ("plesk", "bob"),
            ("cyberpanel", "shop.example.test$(id)"),
        ] {
            assert!(Method::parse("bob", &body("panelStream", panel, account), false).is_err());
        }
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
        write(
            "data/app/package.json",
            r#"{"scripts": {"start": "node server.js"}}"#,
        );
        write("vmail/post.example/b/cur/1", "Subject: b\n");
        write("server/nginx/sbin/nginx", "");
        write("server/nginx/conf/enable-php-74.conf", "# php 7.4\n");
        let beside = at("server/panel/vhost/nginx/*.conf");
        write(
            "server/nginx/conf/nginx.conf",
            &format!(
                "http {{\n    # server {{\n    server {{\n        listen 888;\n        location / {{ allow all; }}\n        include enable-php-74.conf;\n    }}\n    include {beside};\n}}\n"
            ),
        );
        // One file of an administrator, and one that the panel lays beside the sites itself.
        write(
            "server/panel/vhost/nginx/0-own.conf",
            "deny 198.51.100.7;\n",
        );
        write(
            "server/panel/vhost/nginx/waf2monitor_data.conf",
            "map $http_host $waf2monitor_blocked {\n    default \"\";\n}\n",
        );
        write("server/pass/staff.pass", "ann:abJnggxhB/yWI\n");
        // The web server of a source reads this file, whatever mask the test runs under.
        let readable = std::os::unix::fs::PermissionsExt::from_mode(0o644);
        std::fs::set_permissions(dir.join("server/pass/staff.pass"), readable).unwrap();
        write("server/panel/data/iplist.txt", "192.0.2.9");
        // The panel records the shop's databases with the shop; the application uses one of them.
        write(
            "data/app/.env",
            "DB_DATABASE=shop-live\nDB_USERNAME=shop\nDB_PASSWORD=word1\n",
        );
        let hash = "*2470C0C06DEE42FD1618BB99005ADCA2EC9D1E19";
        write(
            "server/mysql/bin/mysql",
            &format!(
                "#!/bin/sh\ncase \"$*\" in\n*u.authentication_string*) printf 'shop\\tlocalhost\\tmysql_native_password\\t{hash}\\n' ;;\nesac\n"
            ),
        );
        let runs = std::os::unix::fs::PermissionsExt::from_mode(0o755);
        std::fs::set_permissions(dir.join("server/mysql/bin/mysql"), runs).unwrap();
        write(
            "cron/root",
            "5 3 * * * flock -xn /tmp/a.lock -c /www/server/cron/aaa1 >> /x.log 2>&1\n@daily /www/server/cron/aaa2\n7 * * * * /www/server/cron/aaa5\n",
        );
        write(
            "server/panel/vhost/nginx/shop.example.conf",
            &format!(
                "proxy_cache_path {} levels=1:2 keys_zone=shop_cache:20m;\nserver {{\n    server_name shop.example;\n    root {};\n    include {};\n    #include enable-php-74.conf;\n}}\n",
                at("data/shop/kept[1]"),
                at("server/stop"),
                at("server/panel/vhost/nginx/dir_auth/shop.example/*.conf")
            ),
        );
        write(
            "server/panel/vhost/nginx/dir_auth/shop.example/staff.conf",
            &format!("auth_basic_user_file {};\n", at("server/pass/staff.pass")),
        );
        write("data/shop/kept[1]/a/b1", "a page kept for a day");
        // The firewall writes its defaults for every site; what an administrator added differs.
        write(
            "server/panel/vhost/nginx/btwaf.conf",
            "init_by_lua_file init.lua;",
        );
        for (file, text) in [
            (
                "config",
                r#"{"open": true, "cc": {"open": true, "cycle": 60, "limit": 120, "endtime": 300}, "ua_black": ["BadBot"],
                "drop_abroad": {"open": true}, "cc_uri_frequency": {"/login": {"frequency": "10", "cycle": "60"}}}"#,
            ),
            (
                "site",
                r#"{"shop.example": {"open": true, "disable_php_path": ["^/upload/", "^/files/"], "disable_upload_ext": ["php", "jsp"],
                "disable_path": [], "url_rule": [["^/search", "union"]], "drop_abroad": false,
                "cc": {"open": true, "cycle": 60, "limit": 30, "endtime": 300}}, "app": {"open": false}}"#,
            ),
            (
                "rule/ip_black",
                "[[[192, 0, 2, 10], [192, 0, 2, 20]], [3221225985, 3221225985], [\"$(x)\"], 7]",
            ),
            ("rule/ip_black_v6", r#"[["2001:db8::/32"]]"#),
            (
                "rule/reg_tions",
                r#"[{"site": {"allsite": "1"}}, {"site": {"app": "1"}}, {"site": 3}]"#,
            ),
            ("rule/url_black", "[\"cut"),
            ("rule/url_request_mode", "[]"),
        ] {
            write(&format!("server/btwaf/{file}.json"), text);
        }
        let records = format!(
            r#"
import sqlite3
c = sqlite3.connect('{panel}/data/default.db')
c.executescript("""
CREATE TABLE sites (id, name, path, status, service_type, project_type, project_config, parent_id, edate);
CREATE TABLE domain (id, pid, name, port);
CREATE TABLE binding (id, pid, domain, path, port);
CREATE TABLE databases (id, pid, name, username, password, db_type, conn_config, sid, type);
CREATE TABLE ftps (id, pid, name, password, path, status);
CREATE TABLE crontab (id, name, echo, sName, sBody, sType, urladdress);
CREATE TABLE config (id, mysql_root);
CREATE TABLE dk_sites (id, name);
INSERT INTO dk_sites VALUES (1, 'Cloud.example'), (2, 'shop.example');
INSERT INTO sites VALUES (1, 'shop.example', '{data}/shop', '0', 'nginx', 'PHP', '', 0, '2027-01-31');
INSERT INTO sites VALUES (2, 'app', '{data}/app', '1', '', 'Node',
    '{{"project_script": "start", "pkg_manager": "npm", "port": 3900, "project_env": "KEY=secret-value"}}', '', '0000-00-00');
INSERT INTO sites VALUES (3, 'shop.example/wiki', '{data}/shop/wiki', '1', '', 'PHP', '', 1, '0000-00-00');
INSERT INTO sites VALUES (4, 'Chat_bot', '{data}/shop/bot', '1', '', 'Python', '{{}}', 0, '0000-00-00');
INSERT INTO sites VALUES (5, 'chat-bot', '{data}/bot2', '1', '', 'Python', '{{}}', 0, '0000-00-00');
INSERT INTO domain VALUES (1, 1, 'Shop.Example', 80), (2, 1, 'موقع.example', 80), (3, 2, 'app.example', 80);
INSERT INTO domain VALUES (4, 5, 'shop.example', 8081), (5, 5, '192.0.2.5', 80), (6, 1, 'new.example', '8080');
INSERT INTO binding VALUES (1, 1, 'forum.example', '/forum', 80);
INSERT INTO crontab VALUES (1, 'send', 'aaa1', '', 'sudo -u www bash -c ''sh {data}/shop/send.sh''', 'toShell', '');
INSERT INTO crontab VALUES (2, 'tidy', 'aaa2', '', 'sh {data}/shop/tidy.sh %F', 'toShell', '');
INSERT INTO crontab VALUES (3, 'paused', 'aaa3', '', 'sh {data}/shop/old.sh', 'toShell', '');
INSERT INTO crontab VALUES (4, 'renew', 'aaa4', '', '{panel}/class/acme.py', 'toShell', '');
INSERT INTO crontab VALUES (5, 'answer', 'aaa5', '', 'python {data}/shop/bot/answer.py', 'toShell', '');
INSERT INTO crontab VALUES (6, 'every site', 'aaa6', 'ALL', '', 'site', '');
INSERT INTO crontab VALUES (7, 'hook', 'aaa7', '', '', 'to_post', 'https://shop.example/hook');
INSERT INTO crontab VALUES (8, 'folder', 'aaa8', '{data}/shop/files', '', 'path', '');
INSERT INTO crontab VALUES (9, 'its database', 'aaa9', 'shop', '', 'database', '');
INSERT INTO crontab VALUES (10, 'another site', 'aab1', 'app', '', 'site', '');
INSERT INTO crontab VALUES (11, 'another database', 'aab2', 'orphan', '', 'database', '');
INSERT INTO crontab VALUES (12, 'cut the logs', 'aab3', 'ALL', '', 'logs', '');
INSERT INTO databases VALUES (1, 0, 'orphan', 'orphan', 'word', 0, '{{}}', 0, 'MySQL');
INSERT INTO databases VALUES (2, 1, 'shop-live', 'shop', 'word1', 0, '{{}}', 0, 'MySQL');
INSERT INTO databases VALUES (3, 1, 'shop', 'shop', 'word', 0, '{{}}', 0, 'MySQL');
INSERT INTO config VALUES (1, 'word');
""")
c.commit()
c = sqlite3.connect('{mail}/postfixadmin.db')
c.executescript("""
CREATE TABLE domain (domain);
CREATE TABLE mailbox (username, password, quota, active);
INSERT INTO domain VALUES ('shop.example'), ('forum.example'), ('post.example'), ('empty.example');
INSERT INTO mailbox VALUES ('a@forum.example', '$6$s$a', 0, 1), ('b@post.example', '$6$s$b', 0, 1);
""")
c.commit()
"#,
            panel = at("server/panel"),
            data = at("data"),
            mail = at("vmail"),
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
            .replace("/www/vmail", &at("vmail"))
            .replace("/var/spool/cron", &at("cron"));

        let list = python(&script, &[]);
        let rows: Vec<Vec<&str>> = list.lines().map(|l| l.split('\t').collect()).collect();
        assert_eq!(rows.len(), 5, "{list}");
        assert_eq!(rows[0][..3], ["account", "shop.example", "shop.example"]);
        assert_eq!(rows[0][5..], ["yes"]);
        assert_eq!(rows[1][..3], ["account", "app.example", "app.example"]);
        // Sites that no domain opens without a port: each has an account name of its own.
        for (row, name) in [(2, "chat-bot.internal"), (3, "chat-bot-5.internal")] {
            assert_eq!(rows[row][..3], ["account", name, name]);
        }
        // A mail domain that no site has a name of, once it has a mailbox.
        assert_eq!(rows[4][..3], ["account", "post.example", "post.example"]);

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
        assert_eq!(
            shop["names"],
            json!(["shop.example", "xn--4gbrim.example", "new.example"])
        );
        assert_eq!(shop["ports"], json!(["new.example:8080"]));
        assert_eq!(
            (&shop["suspended"], &shop["ends"]),
            (&json!(true), &json!("2027-01-31"))
        );
        // A site that is off is read as it was while it was on.
        let config = shop["config"].as_str().unwrap();
        assert!(config.contains(&format!("root {};", at("data/shop"))));
        assert!(
            shop["includes"]["enable-php-74.conf"][0]
                .as_str()
                .unwrap()
                .contains("7.4")
        );
        let around = shop["server_files"].as_array().unwrap().iter();
        let around: Vec<&Value> = around.map(|file| &file[0]).collect();
        assert_eq!(
            around,
            [
                &json!(at("server/nginx/conf/nginx.conf")),
                &json!(at("server/panel/vhost/nginx/0-own.conf"))
            ]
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
        assert_eq!(shop["docker_sites"], json!(["cloud.example"]));
        assert_eq!(shop["loose_databases"], json!(["orphan"]));
        assert_eq!(shop["auth"]["shop"]["localhost"]["pass_hash"], hash);
        assert_eq!(shop["addresses"][0], "192.0.2.9");
        assert_eq!(
            shop["cron"],
            format!(
                "5 3 * * * sh {0}/shop/send.sh\n@daily sh {0}/shop/tidy.sh \\%F",
                at("data")
            )
        );
        // A backup of all sites is of this one too, and no task of another site is named here.
        assert_eq!(
            shop["tasks_left"],
            json!([
                "paused (off)",
                "every site",
                "hook",
                "folder",
                "its database"
            ])
        );
        assert_eq!(
            shop["firewall"],
            json!({
                "folder": at("server/btwaf"),
                "blocked": 4,
                "addresses": ["192.0.2.10-192.0.2.20", "192.0.2.1", "2001:db8::/32"],
                "rules": ["rule/url_black (?)", "reg_tions (1)", "ua_black (1)", "disable_php_path (1)", "url_rule (1)"],
                "limits": ["30/60", "/login 10/60"],
            })
        );
        // The files that come along, chosen by the stream's own lines and the real tar.
        let stream = super::super::panel_stream_script();
        let lines = |from: &str, to: &str| {
            let rest = &stream[stream.find(from).unwrap()..];
            rest[..rest.find(to).unwrap()].to_owned()
        };
        let packed = std::process::Command::new("bash")
            .args(["-c", &format!(
                "set -eu\ndir=$1\n{}{}tar --create \"${{options[@]}}\" --directory=/ \"${{members[@]}}\" | tar --list",
                lines("rx() {", "# Every account"),
                lines("    root=$(cat -- \"$dir/folder\")\n", "    ;;\n"),
            )])
            .args(["_", &at("work")])
            .output()
            .unwrap();
        let packed = String::from_utf8_lossy(&packed.stdout).into_owned();
        assert!(packed.contains("home/public/index.php\n"), "{packed}");
        assert!(!packed.contains("kept"), "{packed}");
        let real = std::fs::canonicalize(dir.join("data/shop")).unwrap();
        assert_eq!(
            python(&script, &["shop.example", "folder", "-"]).trim(),
            real.to_str().unwrap()
        );

        assert_eq!(shop["mailboxes"][0]["address"], "a@forum.example");
        assert_eq!(shop["mail_only"], false);
        assert_eq!(
            shop["mail_domains"],
            json!(["shop.example", "forum.example"])
        );

        let post = described("post.example");
        assert_eq!(post["mail_only"], true);
        assert_eq!(post["firewall"], Value::Null);
        assert_eq!(post["mailboxes"].as_array().unwrap().len(), 1);
        assert_eq!(post["mailboxes"][0]["address"], "b@post.example");
        let work = std::fs::canonicalize(dir.join("work/empty")).unwrap();
        assert_eq!(post["real"], work.to_str().unwrap());
        assert_eq!(std::fs::read_dir(work).unwrap().count(), 0);
        let its_mail = std::fs::canonicalize(dir.join("vmail/post.example")).unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.join("work/mail")).unwrap(),
            format!("post.example\t{}\n", its_mail.display()).replace("\t/", "\t")
        );

        // In place there is no copy to leave the mail out of: its folder is that of the mail.
        let (out, work) = (at("out"), at("work"));
        for made in [&out, &work] {
            std::fs::remove_dir_all(made).unwrap();
            std::fs::create_dir(made).unwrap();
        }
        python(&script, &["post.example", &out, &work, "1"]);
        assert_eq!(
            std::fs::read_to_string(dir.join("work/folder")).unwrap(),
            its_mail.to_str().unwrap()[1..]
        );
        assert!(!dir.join("work/empty").exists());

        // Its folder lies in the shop's, whose tasks do not name the one that runs here.
        std::fs::create_dir_all(dir.join("data/shop/bot")).unwrap();
        std::fs::create_dir_all(dir.join("data/bot2")).unwrap();
        let bot = described("chat-bot.internal");
        assert_eq!(
            bot["cron"],
            format!("7 * * * * python {}/shop/bot/answer.py", at("data"))
        );
        assert_eq!(
            (&bot["recorded_name"], &bot["ends"]),
            (&json!("Chat_bot"), &json!(""))
        );
        let by_port = described("chat-bot-5.internal");
        assert_eq!(by_port["names"], json!(["192.0.2.5"]));
        assert_eq!(by_port["ports"], json!(["shop.example:8081"]));

        let app = described("app.example");
        assert_eq!(app["app"]["command"], "node server.js");
        assert_eq!(app["app"]["port"], "3900");
        assert_eq!(app["firewall"], Value::Null, "off for this site");
        assert_eq!(app["app"]["variables"], json!({ "KEY": "secret-value" }));
        assert_eq!(shop["shared_databases"], json!([]));
        assert_eq!(app["shared_databases"], json!(["shop-live"]));
        let dumps = std::fs::read_to_string(dir.join("work/dumps")).unwrap();
        assert!(dumps.ends_with("\tshop-live\n") && dumps.lines().count() == 1);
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
            // HestiaCP and Plesk: every account granted a database, with its grants and password.
            r#"sort -u "$dir/grants" > "$1/grants.sql""#,
            r#"' > "$1/grants-auth.json""#,
            r#"write_grants "$s/hestia""#,
            r#"write_grants "$s""#,
            // CyberPanel: the records its backup has no place for, the mail of its child
            // domains.
            "with open(out + '/stream.json', 'w') as f:",
            // The plan's name, which neither panel's own backup holds.
            r#"AND t.type = 'domain' LIMIT 1" > "$s/plan""#,
            "'packageName', 'diskSpace', 'enforceDiskLimits'",
            r#""--transform=s,^home/vmail/,child-vmail/,rhS""#,
        ] {
            assert!(PANEL_STREAM.contains(part), "{part}");
        }
        // And never the owner's key to the old panel's API.
        assert!(!include_str!("cyberpanel.py").contains("token"));
    }

    /// The panel's own modules as release 2.0 has them, with rows instead of a database.
    const CYBERPANEL_MODELS: &str = r#"
import sys, types
from types import SimpleNamespace as Row


class Rows(list):
    def filter(self, **asked):
        def fits(row):
            for name, value in asked.items():
                name, _, how = name.partition('__')
                held = getattr(row, name)
                if not (held in value if how == 'in' else held == value):
                    return False
            return True
        return Rows(r for r in self if fits(r))
    def get(self, **asked):
        return self.filter(**asked)[0]
    def all(self):
        return self
    def order_by(self, name):
        return Rows(sorted(self, key=lambda r: getattr(r, name)))
    def values_list(self, name, flat):
        return Rows(getattr(r, name) for r in self)
    def first(self):
        return self[0] if self else None
    def count(self):
        return len(self)


class Cursor:
    rows = []
    def execute(self, query, asked=()):
        if query.startswith('SHOW GRANTS'):
            self.rows = [(b'GRANT USAGE ON *.* TO `%s`@`%s`' % tuple(a.encode() for a in asked),)]
        else:
            self.rows = [('shop_wp', 'localhost', r'shop\_wp'), ('by_hand', '192.0.2.7', 'shop_wp'),
                         ('ann', 'localhost', 'shop_wp'), ('root', 'localhost', 'shop_wp'),
                         ('other', 'localhost', 'shopXwp')]
    def fetchall(self):
        return self.rows


def module(name, **held):
    sys.modules[name] = types.ModuleType(name)
    sys.modules[name].__dict__.update(held)


table = lambda *rows: Row(objects=Rows(rows))
root = Row(pk=1, userName='admin', owner=1, state='ACTIVE', acl=Row(adminStatus=1, createNewUser=0, resellerCenter=0))
agency = Row(pk=2, userName='agency', owner=1, state='ACTIVE', acl=Row(adminStatus=0, createNewUser=1, resellerCenter=1))
ann = Row(pk=3, userName='ann', owner=2, state='SUSPENDED', password='hash', email='ann@shop.example',
          acl=Row(adminStatus=0, createNewUser=0, resellerCenter=0))
package = Row(packageName='Default', diskSpace=100, bandwidth=0, emailAccounts=1, dataBases=1, ftpAccounts=1,
              allowedDomains=1, allowFullDomain=1)
child = Row(domain='blog.shop.example', phpSelection='PHP 7.4', path='/home/shop.example/blog')
shop = Row(domain='shop.example', admin=ann, package=package, phpSelection='PHP 7.4', externalApp='shop1', state=0,
           childdomains_set=Rows([child]), aliasdomains_set=Rows([Row(aliasDomain='shop.net')]),
           databases_set=Rows([Row(dbName='shop_wp', dbUser='shop_wp')]))
second = Row(domain='second.example', admin=ann)
module('django', setup=lambda: None)
module('django.db')
module('django.db.utils', ProgrammingError=KeyError)
module('backup')
module('backup.models', DBUsers=table(Row(user='shop_wp', host='localhost', password='*A'),
                                      Row(user='by_hand', host='192.0.2.7', password='*B')))
module('databases')
module('databases.models', GlobalUserDB=table(Row(username='ann')))
module('dns')
module('dns.models', Records=table(
    Row(id=1, type='A', name='shop.example', content='192.0.2.5', prio=0, ttl=60, disabled=0),
    Row(id=2, type='A', name='notshop.example', content='192.0.2.6', prio=0, ttl=60, disabled=0)))
module('ftp')
module('ftp.models', Users=table(Row(domain=shop, user='ann_up', dir='/home/shop.example', password='h', status='0')))
module('loginSystem')
module('loginSystem.models', Administrator=table(root, agency, ann))
module('mailServer')
module('mailServer.models', Domains=table(Row(domain='shop.example'), Row(domain='second.example')),
       EUsers=table(Row(emailOwner_id='shop.example', email='info@shop.example', password='p', mail='')),
       Forwardings=table(Row(source='a@shop.example', destination='b@elsewhere.test'),
                         Row(source='a@second.example', destination='c@elsewhere.test')),
       Pipeprograms=table())
module('plogical')
module('plogical.mysqlUtilities', mysqlUtilities=Row(setupConnection=lambda: (1, Cursor())))
module('websiteFunctions')
module('websiteFunctions.models', Websites=table(shop, second))
"#;

    #[test]
    fn a_cyberpanel_site_of_an_early_release_is_described_from_its_records() {
        let dir = crate::test_dir::TestDir::new("xpanel-cyberpanel-records");
        let at = |rel: &str| dir.join(rel).display().to_string();
        for folder in ["out", "vhosts/shop.example-suspended", "etc", "ftp"] {
            std::fs::create_dir_all(dir.join(folder)).unwrap();
        }
        std::fs::write(
            dir.join("vhosts/shop.example-suspended/vhost.conf"),
            "docRoot x\n",
        )
        .unwrap();
        std::fs::write(dir.join("etc/mysqlPassword"), "a\\b\n").unwrap();
        std::fs::write(dir.join("etc/machineIP"), "192.0.2.5").unwrap();
        let query = |more: &str| {
            let text = format!("MYSQLGetPW SELECT Password FROM users WHERE User='\\L'{more}\n");
            std::fs::write(dir.join("ftp/pureftpd-mysql.conf"), text).unwrap();
        };
        let script = include_str!("cyberpanel.py")
            .replace("@NAMED_FILE@", NAMED_FILE)
            .replace("/usr/local/lsws/conf/vhosts", &at("vhosts"))
            .replace("/etc/cyberpanel", &at("etc"))
            .replace("/etc/pure-ftpd", &at("ftp"));
        let lies = |rel: &str| {
            std::fs::create_dir_all(dir.join(rel).parent().unwrap()).unwrap();
            std::fs::write(dir.join(rel), "x").unwrap();
        };
        for rel in [
            ".wp-cli/config.yml",
            ".wp-cli/cache/core/a.zip",
            "logs/shop.example.access_log",
            "logs/shop.example.error_log.2026_12_01.gz",
            "backup/status",
            "backup/backup-shop.example-12.27.2026_10-20-30.tar.gz",
            "backup/backup-ann-10-20-30-Sun-Dec-2026/meta.xml",
            "backup/backup-2024.zip",
            "incbackup/notes.txt",
            "incrementalbackups/config",
            "incrementalbackups/data/00/x",
            "incrementalbackups/keys/x",
            "incrementalbackups/snapshots/x",
            "lscache/0/a",
        ] {
            lies(&format!("home/{rel}"));
        }
        let home = at("home")[1..].to_owned();
        let described = || -> Value {
            let ran = std::process::Command::new("python3")
                .args(["-I", "-c", &format!("{CYBERPANEL_MODELS}\n{script}")])
                .args(["shop.example", &at("out"), &at(""), &home])
                .output()
                .unwrap();
            assert!(
                ran.status.success(),
                "{}",
                String::from_utf8_lossy(&ran.stderr)
            );
            serde_json::from_slice(&std::fs::read(dir.join("out/stream.json")).unwrap()).unwrap()
        };
        query("");
        let stream = described();
        assert_eq!(stream["owner"], "agency");
        assert_eq!(stream["customer"], "ann");
        assert_eq!(stream["signs_in"], false);
        assert_eq!(stream["suspended"], true);
        assert_eq!(stream["addresses"][0], "192.0.2.5");
        assert_eq!(stream["mail_domains"], json!(["shop.example"]));
        assert_eq!(stream["emails"][0]["email"], "info@shop.example");
        assert_eq!(
            stream["forwardings"],
            json!([["a@shop.example", "b@elsewhere.test"]])
        );
        assert_eq!(stream["records"].as_array().map(Vec::len), Some(1));
        let left = stream["left_out"].as_array().unwrap();
        let folders: Vec<&str> = left.iter().map(|x| x[0].as_str().unwrap()).collect();
        assert_eq!(
            folders,
            [".wp-cli", "logs", "backup", "incrementalbackups", "lscache"]
        );
        assert!(left.iter().all(|x| x[1].as_u64() > Some(0)), "{left:?}");
        let excluded = std::fs::read_to_string(dir.join("excluded")).unwrap();
        let mut excluded: Vec<&str> = excluded.lines().collect();
        excluded.sort_unstable();
        assert_eq!(
            excluded,
            [
                ".wp-cli/cache",
                "backup/backup-ann-10-20-30-Sun-Dec-2026",
                "backup/backup-shop.example-12.27.2026_10-20-30.tar.gz",
                "backup/status",
                "incrementalbackups",
                "logs",
                "lscache",
            ]
        );
        // The FTP server does not ask for the status, until its own query does.
        assert_eq!(stream["ftp"][0]["active"], true);
        query(" AND Status='1'");
        assert_eq!(described()["ftp"][0]["active"], false);

        let read = |rel: &str| std::fs::read_to_string(dir.join(rel)).unwrap();
        let meta = read("out/meta.xml");
        for part in [
            "<BackupWholeDir>1</BackupWholeDir>",
            "<domain>blog.shop.example</domain><phpSelection>PHP 7.4</phpSelection><path>/home/shop.example/blog</path><state>1</state>",
            "<alias>shop.net</alias>",
            "<dbUser>shop_wp</dbUser><dbHost>localhost</dbHost><password>*A</password>",
            "<dbUser>by_hand</dbUser><dbHost>192.0.2.7</dbHost><password>*B</password>",
        ] {
            assert!(meta.contains(part), "{part} in {meta}");
        }
        assert_eq!(meta.matches("<dbUser>").count(), 2, "{meta}");
        assert_eq!(read("out/vhost.conf"), "docRoot x\n");
        assert_eq!(read("dumps"), "shop_wp\n");
        assert_eq!(
            read("login"),
            "[client]\nuser=\"root\"\npassword=\"a\\\\b\"\n"
        );
        assert_eq!(
            read("childmail"),
            "shop.example\t/home/vmail/shop.example\n"
        );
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
        // The site's own pool, and the one a server keeps for a whole account.
        write("php/8.5/fpm/pool.d/a.example.conf", "site\n");
        write("php/8.5/fpm/pool.d/bob.conf", "account\n");
        write("php/7.4/fpm/pool.d/bob.conf", "account\n");
        write("srv/bob/web/a.example/document_errors/404.html", "own\n");
        let skeleton = "panel/data/templates/web/skel/document_errors/404.html";
        write(skeleton, "stock\n");
        let check = PANEL_STREAM.find("roots_way() {").expect("link check");
        let check = &PANEL_STREAM[check..];
        let check = &check[..check.find("\n}\n").expect("its end") + 3];
        let script = format!(
            "set -euo pipefail\ncd \"$1\"\naccount=bob data=data s=s root=srv/bob HESTIA=panel\n\
             mkdir -p s/hestia\nplain() {{ :; }}\n{check}\
             field() {{ printf '%s\\n' \"$1\" | sed -n \"s/^\\(.* \\)\\?$2='\\([^']*\\)'.*/\\2/p\"; }}\n\
             lines() {{ [ ! -f \"$1\" ] || cat -- \"$1\"; }}\n{}",
            PANEL_STREAM[start..end].replace("/etc/php/", "php/")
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
        let pool =
            |site: &str, version: &str| read(&format!("s/web/{site}/conf/php-{version}.conf"));
        assert_eq!(pool("a.example", "8.5").as_deref(), Some("site\n"));
        assert_eq!(pool("a.example", "7.4").as_deref(), Some("account\n"));
        assert_eq!(pool("b.example", "8.5").as_deref(), Some("account\n"));
        let pages = read("s/hestia/error-pages").expect("error pages");
        let pages: Vec<(&str, &str)> = pages.lines().filter_map(|l| l.split_once("  ")).collect();
        assert_eq!(
            pages.iter().map(|(_, path)| *path).collect::<Vec<_>>(),
            [skeleton, "srv/bob/web/a.example/document_errors/404.html"]
        );
        assert!(pages[0].0.len() == 64 && pages[0].0 != pages[1].0);
    }

    /// `raw` answers as MariaDB does once `mariadb.sys` is deleted.
    #[test]
    fn database_users_are_read_where_nobody_can_read_their_view() {
        let at = |text: &str| PANEL_STREAM.find(text).expect("helpers");
        let helpers = &PANEL_STREAM[at("take_grants() {")..at("# Whether the records")];
        let answers = r#"raw() {
    case "${2:-}" in
    *"mysql.user "*) return 1 ;;
    "SELECT DISTINCT CONCAT"*"mysql.global_priv) u"*) echo "SHOW GRANTS FOR 'bob_wp'@'localhost';" ;;
    "SELECT u.User"*"'$.authentication_string'"*) printf 'bob_wp\tlocalhost\tmysql_native_password\t*%040d\n' 7 ;;
    *) cat > /dev/null; printf 'GRANT SELECT ON `bob_wp`.* TO `bob_wp`@`localhost`\n' ;;
    esac
}
"#;
        let dir = crate::test_dir::TestDir::new("xpanel-stream-grants");
        let ran = std::process::Command::new("bash")
            .arg("-c")
            .arg(format!(
                "set -euo pipefail\nexport LC_ALL=C\ndir=$1\n{helpers}{answers}take_grants bob_wp\nwrite_grants \"$dir\""
            ))
            .arg("stream")
            .arg(&*dir)
            .output()
            .expect("bash");
        assert!(ran.status.success(), "{ran:?}");
        let read = |name: &str| std::fs::read_to_string(dir.join(name)).expect("file");
        assert_eq!(
            read("grants.sql"),
            format!("{USERS_SHUT}\nGRANT SELECT ON `bob_wp`.* TO `bob_wp`@`localhost`;\n")
        );
        let auth: Value = serde_json::from_str(&read("grants-auth.json")).expect("json");
        assert_eq!(
            auth["bob_wp"]["localhost"]["pass_hash"],
            format!("*{:040}", 7)
        );
    }

    /// The whole Plesk step, run by bash with the panel's tools and records stood in for.
    #[test]
    fn a_plesk_stream_finds_the_folder_and_names_what_it_leaves() {
        let start = PANEL_STREAM.find("\nplesk)\n").expect("plesk") + "\nplesk)\n".len();
        let step = &PANEL_STREAM[start..];
        let step = &step[..step.find("    ;;\ndirectadmin)").expect("end of plesk")];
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
            &format!(
                "HTTPD_VHOSTS_D {base}/sites\nPLESK_MAILNAMES_D {base}/mail/\nMAILMAN_VAR_D {base}/mailman\n"
            ),
        );
        file("mailman/lists/news/config.pck", "news");
        std::fs::create_dir_all(dir.join("mailman/lists/linked")).expect("list");
        std::os::unix::fs::symlink("/etc/passwd", dir.join("mailman/lists/linked/config.pck"))
            .expect("link");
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
        file(
            "httpd/conf/httpd.conf",
            "<Directory />\nAddDefaultCharset x\n</Directory>\nAddDefaultCharset UTF-8\n",
        );
        std::os::unix::fs::symlink(
            "/etc/passwd",
            dir.join("sites/system/b.example/conf/vhost.conf"),
        )
        .expect("link");
        let answers = r#"plesk() {
    if [ "$1" = bin ]; then tar --create --file="${!##*=}" --files-from=/dev/null; return; fi
    if [ "$2" = dump ]; then echo "-- ${!#}"; return; fi
    case "$2 ${4:-}" in
    "-NBr ") cat > /dev/null; printf 'GRANT SELECT ON `shop`.* TO `far`@`203.0.113.9`\n'; return ;;
    "-NBr SELECT DISTINCT CONCAT"*) echo "SHOW GRANTS FOR 'far'@'203.0.113.9';"; return ;;
    "-NBr SELECT u.User"*) printf 'far\t203.0.113.9\tmysql_native_password\t*%040d\n' 7; return ;;
    esac
    case $3 in
    "SELECT id FROM domains"*) echo 7 ;;
    "SELECT s.login FROM hosting"*) echo "$login" ;;
    "SELECT t.name"*) echo Gold ;;
    "SELECT public_ip_address"*) return 1 ;;
    "SELECT DISTINCT s.login, s.quota"*) printf 'up\t1048576\n' ;;
    "SELECT b.name"*) printf 'shop\nshop.old\nodd$name\n' ;;
    "SELECT DISTINCT SUBSTRING_INDEX"*) printf 'httpdocs\n' ;;
    "SELECT name FROM domains"*) printf '%s\nc.example\n' "$account" ;;
    *"FROM MailLists"*"'a.example'"*) printf 'News\nlinked\ngone\n../x\n' ;;
    esac
}
"#;
        let step = step
            .replace("/etc/psa/psa.conf", &format!("{base}/psa.conf"))
            .replace("/etc/httpd/", &format!("{base}/httpd/"))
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
        assert_eq!(read("settings/charset"), "UTF-8\n");
        assert_eq!(read("settings/lists/a.example/News"), "news");
        let lists = format!("a.example-{}-/settings/lists/a.example", me.trim());
        let lists = std::fs::read_dir(dir.join(lists)).expect("lists");
        assert_eq!(lists.count(), 1, "a link and a missing file stay behind");
        // A user made beside the panel is in no record of Plesk; MariaDB names it.
        assert_eq!(
            read("settings/grants.sql"),
            "GRANT SELECT ON `shop`.* TO `far`@`203.0.113.9`;\n"
        );
        let auth: Value = serde_json::from_str(&read("settings/grants-auth.json")).expect("json");
        assert_eq!(
            auth["far"]["203.0.113.9"]["auth_plugin"],
            "mysql_native_password"
        );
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
        // Every panel names a database instead of dumping it; three of them share one part.
        assert_eq!(
            PANEL_STREAM
                .matches(r#"printf '%s\n' "$db" >> "$dir/databases""#)
                .count(),
            STREAM_PANELS.len() - 3
        );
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
            let argv = home_command(method, &source, known, "/home/bob", "bob", part);
            assert!(argv.contains(&"StrictHostKeyChecking=yes".to_owned()));
            argv.join(" ")
        };
        for sync in [false, true] {
            let tar = Method::parse("bob", &body, sync).unwrap();
            assert!(words(&tar, Part::List).ends_with(" -- ."));
            assert!(words(&tar, Part::Named).ends_with(" --files-from=-"));
        }
        // A plain site is read as its own user.
        for part in [Part::List, Part::Named] {
            assert!(words(&site, part).contains("/usr/sbin/runuser -u bob -- /usr/bin/"));
        }
        assert!(words(&site, Part::List).ends_with(" -- public_html"));
    }
}
