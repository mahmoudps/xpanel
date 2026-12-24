//! Every source becomes the same inspected archive. A plain Linux site contributes only its
//! web root and explicitly selected SQL dumps, never the owner's shell files or credentials.

use super::*;

pub(super) enum Method<'a> {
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
pub(super) const STREAM_PANELS: [&str; 3] = ["plesk", "hestia", "cyberpanel"];

/// Whether accounts of `panel` are fetched as its backup or as its stream.
pub(super) fn is_panel(panel: &str) -> bool {
    BACKUP_PANELS.contains(&panel) || STREAM_PANELS.contains(&panel)
}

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
/// at that limit is refused, and the record of the moved archive is removed again.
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

/// The words that run [`PANEL_STREAM`]: `since` is the second of the source clock the content
/// must have changed after, `0` for all of it, or `settings` for the records alone.
pub(super) fn stream_command<'c>(
    panel: &'c str,
    account: &'c str,
    dir: &'c str,
    since: &'c str,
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
        since,
    ]
}

/// Writes one account of a source panel to its output as a single gzip tar, with no backup
/// packed on the source first: the settings in the layout of that panel's own backup, a fresh
/// dump of each MariaDB or MySQL database, then the content folders as they lie on the disk.
/// Only the settings and the dumps are staged, in the private export folder, where `log` keeps
/// what the script and the panel's tools say. `since` leaves out content that has not changed.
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
/// mail forwardings and pipes, the mailboxes of its child domains, and `SHOW GRANTS` of every
/// database account) and `child-vmail/<domain>`, the mail folders of those child domains; its
/// `meta.xml` comes without the owner's key to the old panel's API.
///
/// With `since` = `settings` (the in-place read) the output holds the settings alone: no dump
/// and no content folder. The name of each database a dump would have been made of goes to
/// `$dir/databases`, one a line; `$dir/members` (Plesk), `$dir/excluded`, `$dir/childmail` and
/// `$dir/certificates` (CyberPanel) are written as for a stream, and the caller reads the content
/// where it lies.
///
/// The body is one function, called with no input: the script itself arrives on the input.
pub(super) const PANEL_STREAM: &str = r#"
main() {
set -euo pipefail
umask 077
export PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin LC_ALL=C
panel=$1 account=$2 dir=$3 since=$4
export TMPDIR=$dir
exec 3>&1 4>&2 >"$dir/log" 2>&1
fail() { echo "$*" >&2; exit 1; }
# A name the panel's records give becomes one path segment, a database name also a file name.
plain() { case $1 in ''|.*|-*|*/*|*[[:space:][:cntrl:]]*) fail "the panel records hold the name $1" ;; esac; }
named() { case $1 in ''|-*|*[!A-Za-z0-9_-]*) fail "database $1 cannot be dumped by name" ;; esac; }
# A path as tar's --transform must read it: every character for itself.
rx() { printf '%s' "$1" | sed 's/[][\\.*^$,]/\\&/g'; }
s=$dir/settings
mkdir "$s"
cd /
case "$panel" in
hestia)
    conf=/usr/local/hestia/conf data=/usr/local/hestia/data/users/$account
    [ -f "$data/user.conf" ] && [ -d "home/$account" ] && [ ! -L "home/$account" ] || fail "HestiaCP has no account $account"
    field() { printf '%s\n' "$1" | sed -n "s/^\(.* \)\?$2='\([^']*\)'.*/\2/p"; }
    lines() { [ ! -f "$1" ] || cat -- "$1"; }
    mkdir "$s/hestia" "$s/pam" "$s/cron"
    cp -- "$data/user.conf" "$s/hestia/"
    for f in passwd shadow group; do
        awk -F: -v u="$account" '$1 == u' "/etc/$f" > "$s/pam/$f"
    done
    [ -s "$s/pam/passwd" ] || fail "the system has no user $account"
    [ ! -f "$data/cron.conf" ] || cp -- "$data/cron.conf" "$s/cron/"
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
                # `BACKEND='default'` names no PHP version: the socket in the site's server files does.
                mkdir -p "$s/web/$d/conf"
                for f in "home/$account/conf/web/$d/"{apache2,nginx}.conf; do
                    [ ! -f "$f" ] || cp -- "$f" "$s/web/$d/conf/"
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
    sql() { "$client" "--defaults-file=$dir/login" -NBr "$@"; }
    : > "$dir/grants"
    : > "$dir/auth"
    while IFS= read -r line; do
        [ -n "$line" ] || continue
        db=$(field "$line" DB)
        named "$db"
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
        if [ "$since" = settings ]; then
            printf '%s\n' "$db" >> "$dir/databases"
        else
            "$dump" "--defaults-file=$dir/login" --single-transaction --routines --events "$db" \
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
    options=(--anchored --no-wildcards-match-slash "--exclude=home/$account/conf"
        "--exclude=home/$account/tmp" "--exclude=home/$account/web/*/logs/*"
        "--transform=s,^home/$(rx "$account")\(/\|\$\),home\1,rh")
    members=("home/$account")
    ;;
plesk)
    psa() { awk -v k="$1" '$1 == k { print $2 }' /etc/psa/psa.conf; }
    sql() { /usr/sbin/plesk db -Ne "$1"; }
    vhosts=$(psa HTTPD_VHOSTS_D) boxes=$(psa PLESK_MAILNAMES_D)
    vhosts=${vhosts:-/var/www/vhosts} boxes=${boxes:-/var/qmail/mailnames}
    id=$(sql "SELECT id FROM domains WHERE name = '$account' AND webspace_id = 0")
    case $id in ''|*[!0-9]*) fail "Plesk has no subscription $account" ;; esac
    owner=$(sql "SELECT s.login FROM hosting h JOIN sys_users s ON s.id = h.sys_user_id WHERE h.dom_id = $id")
    root=${vhosts#/}/$account
    [ -n "$owner" ] && [ -d "$root" ] && [ ! -L "$root" ] || fail "the subscription $account has no hosting"
    # The subscription's description, keys and directory passwords; no content.
    /usr/sbin/plesk bin pleskbackup --domains-name "$account" -c "--output-file=$dir/settings.tar"
    tar --extract --touch --no-same-owner "--file=$dir/settings.tar" "--directory=$s"
    rm -f -- "$dir/settings.tar"
    mkdir -p "$s/databases"
    # The service plan by its name, which the description holds only as an id.
    sql "SELECT t.name FROM Subscriptions s JOIN PlansSubscriptions p ON p.subscription_id = s.id JOIN Templates t ON t.id = p.plan_id WHERE s.object_type = 'domain' AND s.object_id = $id AND t.type = 'domain' LIMIT 1" > "$s/plan"
    databases=$(sql "SELECT b.name FROM data_bases b JOIN domains d ON d.id = b.dom_id WHERE b.type = 'mysql' AND (d.id = $id OR d.webspace_id = $id)")
    while IFS= read -r db; do
        [ -n "$db" ] || continue
        named "$db"
        if [ "$since" = settings ]; then
            printf '%s\n' "$db" >> "$dir/databases"
            continue
        fi
        /usr/sbin/plesk db dump --routines --events "$db" | gzip > "$s/databases/$db.sql.gz"
    done <<< "$databases"
    # What the subscription's system user owns in its folder, and the mail of each of its domains.
    find "$root" -mindepth 1 -maxdepth 1 -user "$owner" ! -name logs -print0 > "$dir/members"
    domains=$(sql "SELECT name FROM domains WHERE id = $id OR webspace_id = $id")
    while IFS= read -r d; do
        plain "$d"
        [ ! -d "$boxes/$d" ] || printf '%s\0' "${boxes#/}/$d" >> "$dir/members"
    done <<< "$domains"
    options=("--transform=s,^$(rx "$root")/,home/,rh" "--transform=s,^$(rx "${boxes#/}")/,mail/,rh")
    members=(--null "--files-from=$dir/members")
    ;;
cyberpanel)
    [ -d "home/$account" ] && [ ! -L "home/$account" ] || fail "CyberPanel has no site $account"
    # The site's description and its dumps by the panel's own functions, the rest as its backup copies it.
    /usr/local/CyberCP/bin/python - "$account" "$s" "$dir/excluded" "$dir/childmail" "$since" "$dir/databases" "$dir/certificates" <<'PY'
import json, os, shutil, subprocess, sys
sys.path.insert(0, '/usr/local/CyberCP')
from xml.etree import ElementTree
from plogical.backupUtilities import backupUtilities
from plogical.mysqlUtilities import mysqlUtilities
from plogical.backupExcludes import SITE_BACKUP_EXCLUDED_NAMES
from django.db.utils import ProgrammingError
from websiteFunctions.models import Websites
from mailServer.models import Domains, EUsers, Forwardings, Pipeprograms
from ftp.models import Users as FtpUsers
site, out, excluded, childmail, since, databases, certificates = sys.argv[1:]
made, why, meta = backupUtilities.prepareBackupMeta(site, 'stream', out, out, 0)
if made != 1:
    sys.exit('the site description was not made: %s' % why)
tree = ElementTree.parse(meta)
os.remove(meta)
# The owner's key to the old panel's API opens nothing on the new server: it stays behind.
for token in tree.getroot().findall('token'):
    tree.getroot().remove(token)
tree.write(out + '/meta.xml', encoding='utf-8', xml_declaration=True)
# The panel's dump command leaves routines and events out; it takes the options that add them.
build = getattr(mysqlUtilities, 'buildMysqldumpCommand', None)
if build:
    mysqlUtilities.buildMysqldumpCommand = staticmethod(lambda *a: build(*a) + ' --routines --events')
for name in tree.findall('Databases/database/dbName'):
    if since == 'settings':
        with open(databases, 'a') as f:
            f.write(name.text + '\n')
    elif mysqlUtilities.createDatabaseBackup(name.text, out, use_compression=False) != 1:
        sys.exit('database %s was not dumped' % name.text)
children = [c.text for c in tree.findall('ChildDomains/domain/domain')]
for name, prefix in [(site, '')] + [(c, c + '.') for c in children]:
    for folder in (name, name + '-suspended'):
        conf = '%s/conf/vhosts/%s/vhost.conf' % (backupUtilities.Server_root, folder)
        if os.path.exists(conf):
            shutil.copy(conf, '%s/%svhost.conf' % (out, prefix))
            break
    live = '/etc/letsencrypt/live/' + name
    if os.path.isfile(live + '/fullchain.pem') and os.path.isfile(live + '/privkey.pem'):
        backupUtilities.copyCertificateFiles(live, out, destinationPrefix=name + '.')
        with open(certificates, 'a') as f:
            f.write(live + '/fullchain.pem\n')
# What the panel's backup has no place for, from the panel's own records and the servers behind it.
website = Websites.objects.get(domain=site)
mail = {site} | set(Domains.objects.filter(domain__in=children).values_list('domain', flat=True))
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
with open(out + '/stream.json', 'w') as f:
    json.dump({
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
        'emails': [{'email': u.email, 'password': u.password}
                   for u in EUsers.objects.filter(emailOwner_id__in=mail - {site})],
        'grants': ''.join(g + ';\n' for g in grants),
    }, f)
with open(excluded, 'w') as f:
    f.writelines('home/%s/%s\n' % (site, name) for name in SITE_BACKUP_EXCLUDED_NAMES)
with open(childmail, 'w') as f:
    f.writelines(d + '\n' for d in sorted(mail - {site}))
PY
    for f in "$s"/*.sql; do [ ! -f "$f" ] || gzip -- "$f"; done
    u=$(rx "$account")
    options=(--anchored "--exclude-from=$dir/excluded" "--transform=s,^home/vmail/$u\(/\|\$\),vmail\1,rh"
        "--transform=s,^home/vmail/,child-vmail/,rh" "--transform=s,^home/$u\(/\|\$\),public_html\1,rh")
    members=("home/$account")
    [ ! -d "home/vmail/$account" ] || members+=("home/vmail/$account")
    # The mail of a child domain lies beside the site's own, in a folder named after that domain.
    while IFS= read -r d; do
        plain "$d"
        [ ! -d "home/vmail/$d" ] || members+=("home/vmail/$d")
    done < "$dir/childmail"
    ;;
*) fail "no stream for $panel" ;;
esac
case $since in
0) ;;
settings) members=() ;;
*) options+=("--newer-mtime=@$since") ;;
esac
# tar exits 1 when a file changed while it was read: the copy is still whole.
status=0
# GNU tar refuses a `--directory` that no member follows: the settings part alone has none.
root=()
[ "${#members[@]}" -eq 0 ] || root=(--directory=/ "${members[@]}")
# The names of the members go to the caller, what tar has to say stays in the log.
tar --create --gzip --verbose --index-file=>(cat >&4) --one-file-system --numeric-owner "${options[@]}" "--directory=$s" . \
    "${root[@]}" >&3 || status=$?
[ "$status" -le 1 ] || fail "the archive was not written"
}
main "$@" </dev/null
"#;

pub(super) fn home_command(
    method: &Method<'_>,
    source: &Source,
    known_hosts: &Path,
    home: &str,
    user: &str,
    changed_since: Option<u64>,
) -> Vec<String> {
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
        "--verbose",
        "--one-file-system",
        "--numeric-owner",
    ]);
    let newer = changed_since.map(|t| format!("--newer-mtime=@{t}"));
    remote.extend(newer.as_deref());
    let transform = format!("'--transform=s,^{base},{mapped},rh'");
    let directory = format!("--directory={parent}");
    remote.extend([directory.as_str(), transform.as_str(), "--", base]);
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

    #[test]
    fn a_stream_carries_what_a_panels_own_backup_leaves_out() {
        for part in [
            // Routines and events in every dump.
            r#"--single-transaction --routines --events "$db""#,
            r#"/usr/sbin/plesk db dump --routines --events "$db""#,
            "build(*a) + ' --routines --events'",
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
            r#""--transform=s,^home/vmail/,child-vmail/,rh""#,
        ] {
            assert!(PANEL_STREAM.contains(part), "{part}");
        }
        // The description is written once, after the key is taken out of it.
        assert_eq!(PANEL_STREAM.matches("/meta.xml'").count(), 1);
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
        write("home/bob/conf/web/a.example/apache2.conf", socket);
        let script = format!(
            "set -euo pipefail\ncd \"$1\"\naccount=bob data=data s=s\n\
             plain() {{ :; }}\n\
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
        assert!(read("s/web/b.example/hestia/web.conf").is_some());
        assert!(read("s/web/b.example/conf/nginx.conf").is_none());
    }

    /// The archive step itself, run by bash and the system's GNU tar, with and without members.
    #[test]
    fn the_archive_step_writes_the_settings_alone_and_with_the_members() {
        let start = PANEL_STREAM
            .find("# tar exits 1 when")
            .expect("archive step");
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
                "set -eu\nfail() {{ echo \"$1\" >&2; exit 1; }}\nexec 3>\"$1\"\ns=\"$2\"\noptions=()\nmembers=({members})\n{step}\n"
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

    #[test]
    fn the_settings_part_alone_has_no_dump_and_no_content_and_names_the_databases() {
        // HestiaCP and Plesk each name a database instead of dumping it, CyberPanel too.
        assert_eq!(
            PANEL_STREAM
                .matches(r#"printf '%s\n' "$db" >> "$dir/databases""#)
                .count(),
            2
        );
        assert!(PANEL_STREAM.contains("    if since == 'settings':\n"));
        // The one tar then carries the settings folder and no member.
        assert!(PANEL_STREAM.contains("settings) members=() ;;"));
    }

    #[test]
    fn a_stream_is_one_script_run_and_a_sync_names_the_second_content_changed_after() {
        let all = stream_command("hestia", "bob.smith", "/root/xpanel-transfer-1", "0");
        assert_eq!(all[6..9], ["/bin/bash", "-s", "--"]);
        assert_eq!(
            all[9..],
            ["hestia", "bob.smith", "/root/xpanel-transfer-1", "0"]
        );
        let delta = stream_command("plesk", "shop.example.test", "/root/x", "1766140000");
        assert_eq!(delta[12], "1766140000");
        // The whole account without a second, only what changed with one; dumps are made anew
        // either way, and nothing reaches the output before the one tar.
        assert!(PANEL_STREAM.contains(r#"*) options+=("--newer-mtime=@$since") ;;"#));
        assert!(PANEL_STREAM.contains(r#"exec 3>&1 4>&2 >"$dir/log" 2>&1"#));
        assert_eq!(PANEL_STREAM.matches(">&3").count(), 1);
        assert!(PANEL_STREAM.trim_end().ends_with(r#"main "$@" </dev/null"#));
    }

    #[test]
    fn the_reviewed_method_controls_both_parts_and_sync_always_takes_a_delta() {
        let source = Source {
            host: "source.example.test".to_owned(),
            port: 2222,
        };
        assert!(package_command("bob", "/root/path").contains(&"--skiphomedir"));
        let known = Path::new("/root/pin");
        let body = json!({"method":"tar"});
        let whole = Method::parse("bob", &body, false).unwrap();
        let argv = home_command(&whole, &source, known, "/home/bob", "bob", None);
        assert!(argv.contains(&"StrictHostKeyChecking=yes".to_owned()));
        assert!(!argv.join(" ").contains("--newer-mtime"));
        assert!(Method::parse("bob", &json!({"method":"rsync"}), false).is_err());
        let sync = Method::parse("bob", &body, true).unwrap();
        let argv = home_command(&sync, &source, known, "/home/bob", "bob", Some(145));
        assert!(argv.contains(&"--newer-mtime=@145".to_owned()));
        let site = Method::Site {
            uid: 1002,
            domain: "bob.example.test",
            databases: vec![],
        };
        let argv = home_command(&site, &source, known, "/home/bob", "bob", None);
        assert!(argv.ends_with(&["--".to_owned(), "public_html".to_owned()]));
        assert!(argv.join(" ").contains("/usr/sbin/runuser -u bob --"));
    }
}
