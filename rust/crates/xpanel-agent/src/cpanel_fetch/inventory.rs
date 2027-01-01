//! A read-only inventory over the same pinned SSH connection as the fetch. Never source
//! os-release or execute a command supplied by the source. On a server without a control panel the
//! accounts are the ones the settings of its services make; a folder /home/<user>/public_html that
//! no web server there is seen to serve is offered beside them, for a domain the operator gives.

use std::collections::{BTreeMap, BTreeSet};
use std::os::unix::fs::MetadataExt;

use super::export::{is_panel, is_panel_account, named_by_domain};
use super::*;
use crate::cpanel_import::generic;
use crate::website_backups::free_bytes;

const PROBE: &str = r#"
set -euo pipefail
export LC_ALL=C PATH=/usr/sbin:/usr/bin:/sbin:/bin
panel=linux
# HestiaCP's folder, as its profile names it.
hestia=$(sed -n "s/^export HESTIA=['\"]\{0,1\}\([^'\"]*\).*/\1/p" /etc/profile.d/hestia.sh 2>/dev/null | head -n 1 || :)
hestia=${hestia:-/usr/local/hestia}
if [ -d /usr/local/cpanel ]; then panel=cpanel
elif [ -d /opt/xpanel ]; then panel=xpanel
elif [ -d /usr/local/directadmin ]; then panel=directadmin
elif [ -d /usr/local/psa ] || [ -d /opt/psa ]; then panel=plesk
elif [ -d "$hestia" ]; then panel=hestia
elif [ -d /usr/local/CyberCP ]; then panel=cyberpanel
elif [ -f /www/server/panel/data/default.db ]; then panel=aapanel
elif [ -d /etc/webmin/virtual-server/domains ]; then panel=virtualmin
elif [ -f /home/clp/htdocs/app/data/db.sq3 ]; then panel=cloudpanel
fi
printf 'panel\t%s\n' "$panel"
# Panels this import does not read: their sites are seen as those of a server without a panel.
if [ "$panel" = linux ]; then
    while read -r place name; do
        if [ -e "$place" ]; then printf 'other\t%s\n' "$name"; break; fi
    done <<'OTHER'
/usr/local/vesta VestaCP
/usr/local/ispconfig ISPConfig
/usr/local/cwpsrv CWP
/usr/local/fastpanel2 FASTPANEL
/usr/local/mgr5 ISPmanager
/usr/local/webuzo Webuzo
/usr/local/interworx InterWorx
/home/keyhelp KeyHelp
/var/www/froxlor Froxlor
/opt/1panel 1Panel
/var/local/enhance Enhance
OTHER
fi
awk -F= '/^PRETTY_NAME=/{gsub(/"/,"",$2);print "os\t"$2;exit}' /etc/os-release || :
df -PB1 /root | awk 'NR==2 {print "free\t"$4}'
printf 'cpu\t%s\n' "$(nproc)"
awk '/^MemTotal:/ {print "memory\t"$2}' /proc/meminfo
for tool in /usr/local/cpanel/scripts/pkgacct /usr/local/cpanel/bin/whmapi1 /usr/bin/tar /usr/bin/gzip /usr/bin/sha256sum /usr/bin/nice /usr/bin/ionice /usr/sbin/runuser /usr/bin/mariadb-dump /usr/bin/mysqldump; do
    if [ -x "$tool" ]; then printf 'tool\t%s\n' "${tool##*/}"; fi
done
if [ "$panel" = linux ]; then
    getent passwd | awk -F: '$3>=1000 && $3<65534 {print $1, $3, $6}' | while read -r user uid home; do
        site="$home/public_html"
        [ -d "$site" ] || continue
        if [ "$home" != "/home/$user" ] || [[ ! $user =~ ^[a-z][a-z0-9]{0,15}$ ]] || [ -L "$home" ] || [ -L "$site" ] ||
            [ "$(stat -c %u -- "$home")" != "$uid" ] || [ "$(stat -c %u -- "$site")" != "$uid" ]; then
            printf 'unlisted\t%s\n' "$user"
            continue
        fi
        size=$(runuser -u "$user" -- du -sxB1 --apparent-size -- "$site" </dev/null 2>/dev/null) || size=unknown
        printf 'site\t%s\t%s\t%s\n' "$user" "$uid" "${size%%[[:space:]]*}"
    done
    for client in /usr/bin/mariadb /usr/bin/mysql; do
        [ -x "$client" ] || continue
        if "$client" --protocol=socket --batch --skip-column-names -e "
            SELECT 'database', SCHEMA_NAME,
                CASE WHEN COUNT(CASE WHEN TABLE_TYPE = 'BASE TABLE'
                    AND (DATA_LENGTH IS NULL OR INDEX_LENGTH IS NULL) THEN 1 END) > 0
                    THEN NULL ELSE COALESCE(SUM(DATA_LENGTH+INDEX_LENGTH),0) END
            FROM information_schema.SCHEMATA LEFT JOIN information_schema.TABLES ON TABLE_SCHEMA=SCHEMA_NAME
            WHERE SCHEMA_NAME REGEXP '^[a-z][a-z0-9]*_[a-zA-Z0-9_]+$'
            GROUP BY SCHEMA_NAME" </dev/null 2>/dev/null; then
            printf 'databases\tok\n'
        fi
        break
    done
fi

# Other panels: their own list of accounts. Sizes stay unknown when measuring takes too long.
measure() {
    if [ "$SECONDS" -lt 60 ]; then
        timeout 10 du -scxB1 --apparent-size -- "$@" 2>/dev/null | awk 'END {if (NR) print $1}' || :
    fi
}
home() { getent passwd "$1" | awk -F: -v u="$1" '$1 == u { home = $6 } END { print (home == "" ? "/home/" u : home) }' || :; }
# The disk an account takes by the panel's own count in megabytes, which its nightly job makes: 0
# until that has run, and for less than one.
disk() { case "${1%%.*}" in ''|*[!0-9]*|0) measure "$(home "$2")" ;; *) echo "$((${1%%.*} * 1048576))" ;; esac; }
value() { sed -n "s/^$1=['\"]\{0,1\}\([^'\"]*\).*/\1/p" "$2" 2>/dev/null | head -n 1 || :; }
account() { printf 'account\t%s\t%s\t%s\t%s\t%s\n' "$1" "$2" "$3" "$4" "$5"; }
# Every domain of an account goes out as a line `name`. Past 2 MiB of them the rest stays untold, so
# that a server with very many still gives its accounts.
bounded() { awk '!/^name\t/ || (size += length($0) + 1) < 2097152'; }
case "$panel" in
cpanel)
    awk -F': *' '$2 != "nobody" { print "name\t" $2 "\t" $1 }' /etc/userdomains 2>/dev/null | bounded || :
    ;;
directadmin)
    if [ -x /usr/local/directadmin/directadmin ]; then printf 'tool\taccount-backup\n'; fi
    for dir in /usr/local/directadmin/data/users/*/; do
        conf="$dir/user.conf"
        [ -f "$conf" ] || continue
        user=$(basename "$dir")
        account "$user" "$(value domain "$conf")" "$(value package "$conf")" "$(disk "$(value quota "$dir/user.usage")" "$user")" "$(value suspended "$conf")"
    done
    # A subdomain stands there as its label, a pointer as `<name>=type=<kind>`.
    (cd /usr/local/directadmin/data/users && find . -mindepth 2 -maxdepth 3 -type f \
        \( -name domains.list -o -path './*/domains/*.subdomains' -o -path './*/domains/*.pointers' \) -exec awk -F= '
        FNR == 1 { split(FILENAME, at, "/"); below = FILENAME ~ /\.subdomains$/ ? "." at[4] : ""; sub(/\.subdomains$/, "", below) }
        { print "name\t" at[2] "\t" $1 below }' {} +) 2>/dev/null | bounded || :
    ;;
plesk)
    if [ -x /usr/sbin/plesk ]; then
        printf 'tool\taccount-backup\n'
        psa() { awk -v k="$1" '$1 == k { print $2; exit }' /etc/psa/psa.conf 2>/dev/null || :; }
        vhosts=$(psa HTTPD_VHOSTS_D) boxes=$(psa PLESK_MAILNAMES_D)
        vhosts=${vhosts:-/var/www/vhosts} boxes=${boxes:-/var/qmail/mailnames}
        plesk bin subscription --list </dev/null 2>/dev/null | while read -r domain; do
            # The folder may lie on another disk behind a link.
            set -- "$vhosts/$domain/"
            if [ -d "$boxes/$domain" ]; then set -- "$@" "$boxes/$domain"; fi
            account "$domain" "$domain" '' "$(measure "$@")" ''
        done
        plesk db -Ne "SELECT 'name', w.name, d.name FROM domains d JOIN domains w ON w.id = d.webspace_id;
            SELECT 'name', w.name, a.name FROM domain_aliases a JOIN domains d ON d.id = a.dom_id
                JOIN domains w ON w.id IN (d.id, d.webspace_id) AND w.webspace_id = 0" </dev/null 2>/dev/null | bounded || :
    fi
    ;;
hestia)
    if [ -x "$hestia/bin/v-backup-user" ]; then printf 'tool\taccount-backup\n'; fi
    for dir in "$hestia"/data/users/*/; do
        conf="$dir/user.conf"
        [ -f "$conf" ] || continue
        user=$(basename "$dir")
        domain=
        for list in web mail dns; do domain=${domain:-$(value DOMAIN "$dir/$list.conf")}; done
        account "$user" "$domain" "$(value PACKAGE "$conf")" "$(disk "$(value U_DISK "$conf")" "$user")" "$(value SUSPENDED "$conf")"
    done
    (cd "$hestia/data/users" && awk -F"'" '{
        split(FILENAME, at, "/")
        for (i = 1; i < NF; i += 2) if ($i ~ /^ *(DOMAIN|ALIAS)=$/) {
            n = split($(i + 1), names, ",")
            for (k = 1; k <= n; k++) print "name\t" at[2] "\t" names[k]
        }
    }' ./*/web.conf) 2>/dev/null | bounded || :
    ;;
cyberpanel)
    if [ -x /usr/bin/cyberpanel ]; then
        printf 'tool\taccount-backup\n'
        printf 'websites\t%s\n' "$(cyberpanel listWebsitesJson </dev/null 2>/dev/null | tail -n 1)"
        for dir in /home/*/public_html; do
            home=${dir%/public_html}
            [ -d "$dir" ] && printf 'size\t%s\t%s\n' "${home##*/}" "$(measure "$home")"
        done
        /usr/local/CyberCP/bin/python - <<'PY' 2>/dev/null | bounded || :
import os, sys
sys.path.insert(0, '/usr/local/CyberCP')
os.environ['DJANGO_SETTINGS_MODULE'] = 'CyberCP.settings'
import django
django.setup()
from websiteFunctions.models import ChildDomains, aliasDomains
for records, name in (ChildDomains, 'domain'), (aliasDomains, 'aliasDomain'):
    for row in records.objects.values_list('master__domain', name):
        print('name', *row, sep='\t')
PY
    fi
    ;;
aapanel)
    if [ -x /www/server/panel/pyenv/bin/python3 ]; then
        printf 'tool\taccount-backup\n'
        /www/server/panel/pyenv/bin/python3 - domains <<'PY' | bounded
@AAPANEL@
PY
    fi
    ;;
# The answer of the services tells the accounts of these.
virtualmin|cloudpanel) printf 'tool\taccount-backup\n' ;;
esac
printf 'end\tok\n'
"#;

/// The cPanel accounts as the server's own files list them, for a source whose API refuses.
const ACCOUNT_FILES: &str = r#"
set -u
value() { sed -n "s/^$1=//p" "$2" 2>/dev/null | head -n 1 || :; }
for file in /var/cpanel/users/*; do
    [ -f "$file" ] || continue
    user=${file##*/}
    home=$(getent passwd "$user" | cut -d: -f6)
    size=
    if [ -d "$home" ] && [ "$SECONDS" -lt 60 ]; then
        size=$(timeout 10 du -sxB1 --apparent-size -- "$home" 2>/dev/null | cut -f1 || :)
    fi
    printf 'account\t%s\t%s\t%s\t%s\t%s\n' "$user" "$(value DNS "$file")" "$(value PLAN "$file")" "$size" "$(value SUSPENDED "$file")"
done
printf 'end\tok\n'
"#;

/// The rows of `ACCOUNT_FILES`, in the shape of the API's account list.
fn file_accounts(text: &str) -> Result<Vec<Value>> {
    if !text.lines().any(|l| l == "end\tok") {
        return Err(malformed());
    }
    Ok(text
        .lines()
        .filter_map(|line| {
            let row: Vec<_> = line.split('\t').collect();
            let ["account", user, domain, plan, size, suspended] = row.as_slice() else {
                return None;
            };
            is_cpanel_user(user).then(|| {
                json!({
                    "user": user, "domain": domain, "plan": plan,
                    "diskBytes": size.parse::<u64>().ok().filter(|n| *n > 0),
                    "suspended": *suspended == "1",
                })
            })
        })
        .take(MAX_LISTED_ACCOUNTS)
        .collect())
}

/// The most names of what is not offered that the review shows. It counts the others.
const MAX_UNLISTED: usize = 200;

/// The most other domains an account's row holds.
const MAX_DOMAINS: usize = 500;

/// The domains among `names` beside the `main` one, sorted. A site answers at `www.` by itself, so
/// that name of a domain in the row is none of its own.
fn other_domains<'a>(main: &str, names: impl IntoIterator<Item = &'a str>) -> Value {
    let names: BTreeSet<String> = names
        .into_iter()
        .map(|n| n.trim().to_ascii_lowercase())
        .filter(|n| xpanel_os::validate::is_domain_name(n))
        .collect();
    let known = |n: &str| n.eq_ignore_ascii_case(main) || names.contains(n);
    names
        .iter()
        .filter(|n| !n.eq_ignore_ascii_case(main) && !n.strip_prefix("www.").is_some_and(known))
        .take(MAX_DOMAINS)
        .map(String::as_str)
        .collect()
}

/// Gives each account its other domains, from the lines `name` of the [`PROBE`].
fn add_domains(rows: &mut [Value], text: &str) {
    let mut names: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for line in text.lines().filter_map(|l| l.strip_prefix("name\t")) {
        if let Some((account, name)) = line.split_once('\t') {
            names.entry(account).or_default().push(name);
        }
    }
    for row in rows {
        let account = row["sourceAccount"].as_str().or(row["user"].as_str());
        let names = names.remove(account.unwrap_or_default());
        let main = row["domain"].as_str().unwrap_or_default();
        row["domains"] = other_domains(main, names.unwrap_or_default());
    }
}

fn clean_name(name: &str) -> String {
    name.chars().filter(|c| !c.is_control()).take(120).collect()
}

fn malformed() -> xpanel_core::XpanelError {
    xpanel_err(
        ErrorCode::PreconditionFailed,
        "the source inventory is incomplete",
    )
}

fn capacity(cpus: u64, memory: u64) -> u64 {
    if cpus >= 4 && memory >= 8 * 1024 * 1024 * 1024 {
        2
    } else {
        1
    }
}

/// A name this server can give an account its own panel calls `account`: the letters and digits
/// of a login, or of the first label of a `domain`, made unique among `taken`.
fn local_name(domain: bool, account: &str, taken: &BTreeMap<String, Value>) -> String {
    let first = match account.split_once('.') {
        Some((label, _)) if domain => label,
        _ => account,
    };
    let plain: String = first
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .skip_while(char::is_ascii_digit)
        .collect();
    let base = if plain.is_empty() { "site" } else { &plain };
    (1u32..)
        .map(|n| {
            let tail = if n == 1 { String::new() } else { n.to_string() };
            let room = 16 - tail.len();
            format!("{}{tail}", &base[..base.len().min(room)])
        })
        .find(|name| !taken.contains_key(name))
        .unwrap_or_default()
}

/// The accounts another panel lists, each under the name it would get here. One whose own name
/// cannot be passed on safely goes to `unlisted`.
fn panel_accounts(panel: &str, text: &str, unlisted: &mut Vec<String>) -> Result<Vec<Value>> {
    let known = |s: &str| (!s.is_empty()).then(|| s.chars().take(120).collect::<String>());
    let sizes: BTreeMap<&str, u64> = text
        .lines()
        .filter_map(|l| l.strip_prefix("size\t")?.split_once('\t'))
        .filter_map(|(site, n)| Some((site, n.parse().ok()?)))
        .collect();
    let mut found: Vec<(String, Value)> = Vec::new();
    for line in text.lines() {
        let row: Vec<_> = line.split('\t').collect();
        match row.as_slice() {
            ["account", name, domain, plan, size, suspended] if is_panel_account(panel, name) => {
                let domain = Some(*domain).filter(|d| xpanel_os::validate::is_domain_name(d));
                found.push((
                    (*name).to_owned(),
                    json!({
                        "domain": domain, "plan": known(plan), "diskBytes": size.parse::<u64>().ok(),
                        "suspended": *suspended == "yes"
                    }),
                ));
            }
            ["account", name, ..] if !name.is_empty() => unlisted.push((*name).to_owned()),
            ["websites", list] => {
                // CyberPanel 2.3 prints the list as text inside a JSON string.
                let inner: Option<String> = serde_json::from_str(list).ok();
                let list: Vec<Value> = serde_json::from_str(inner.as_deref().unwrap_or(list))
                    .map_err(|_| malformed())?;
                for site in &list {
                    let name = site["domain"].as_str().unwrap_or_default();
                    if is_panel_account(panel, name) {
                        found.push((
                            name.to_owned(),
                            json!({
                                "domain": name, "plan": known(site["package"].as_str().unwrap_or_default()),
                                "diskBytes": sizes.get(name), "suspended": site["state"] == "Suspended"
                            }),
                        ));
                    } else if !name.is_empty() {
                        unlisted.push(name.to_owned());
                    }
                }
            }
            _ => {}
        }
    }
    if found.len() > MAX_LISTED_ACCOUNTS {
        return Err(malformed());
    }
    // Sorted first, so an account keeps its name here between the review and the approval.
    found.sort_by(|a, b| a.0.cmp(&b.0));
    let mut rows = BTreeMap::new();
    for (name, mut row) in found {
        let user = local_name(named_by_domain(panel), &name, &rows);
        row["user"] = json!(user);
        row["sourceAccount"] = json!(name);
        rows.insert(user, row);
    }
    Ok(rows.into_values().collect())
}

fn parse_probe(text: &str) -> Result<Value> {
    let mut fields = BTreeMap::new();
    let mut sites = BTreeMap::new();
    let mut databases: BTreeMap<&str, Vec<Value>> = BTreeMap::new();
    let mut tools = Vec::new();
    let mut unlisted: Vec<String> = Vec::new();
    for line in text.lines() {
        let row: Vec<_> = line.split('\t').collect();
        match row.as_slice() {
            ["tool", tool]
                if matches!(
                    *tool,
                    "pkgacct"
                        | "whmapi1"
                        | "tar"
                        | "gzip"
                        | "sha256sum"
                        | "nice"
                        | "ionice"
                        | "runuser"
                        | "mariadb-dump"
                        | "mysqldump"
                        | "account-backup"
                ) =>
            {
                tools.push(*tool)
            }
            ["site", user, uid, size]
                if is_cpanel_user(user)
                    && xpanel_core::validation::validate_username(user).is_ok() =>
            {
                let uid = uid
                    .parse::<u32>()
                    .ok()
                    .filter(|n| (1000..65534).contains(n))
                    .ok_or_else(malformed)?;
                if sites.len() >= MAX_LISTED_ACCOUNTS
                    || sites
                        .insert(*user, (uid, size.parse::<u64>().ok()))
                        .is_some()
                {
                    return Err(malformed());
                }
            }
            ["database", name, size] => {
                if let Some((user, _)) = name.split_once('_')
                    && sites.contains_key(user)
                    && xpanel_core::validation::assert_db_name_owned(user, name).is_ok()
                {
                    databases
                        .entry(user)
                        .or_default()
                        .push(json!({"name": name, "bytes": size.parse::<u64>().ok()}));
                }
            }
            ["unlisted", name] => unlisted.push((*name).to_owned()),
            [key, val]
                if matches!(
                    *key,
                    "other" | "os" | "cpu" | "memory" | "free" | "panel" | "databases" | "end"
                ) && fields.insert(*key, *val).is_some() =>
            {
                return Err(malformed());
            }
            _ => {}
        }
    }
    let field = |key| fields.get(key).copied();
    if field("end") != Some("ok")
        || !matches!(
            field("panel"),
            Some(
                "linux"
                    | "cpanel"
                    | "xpanel"
                    | "directadmin"
                    | "plesk"
                    | "hestia"
                    | "cyberpanel"
                    | "aapanel"
                    | "virtualmin"
                    | "cloudpanel"
            )
        )
    {
        return Err(malformed());
    }
    let number = |key| field(key).and_then(|v| v.parse::<u64>().ok());
    let known = field("databases") == Some("ok");
    let panel = field("panel").unwrap_or_default();
    let mut rows = sites
        .into_iter()
        .map(|(user, (uid, disk))| {
            json!({
                "user": user, "uid": uid, "diskBytes": disk,
                "databases": if known { databases.remove(user).unwrap_or_default() } else { vec![] }
            })
        })
        .collect::<Vec<_>>();
    if is_panel(panel) && !generic::asks_services(panel) {
        rows = panel_accounts(panel, text, &mut unlisted)?;
    }
    add_domains(&mut rows, text);
    let unlisted_more = unlisted.len().saturating_sub(MAX_UNLISTED);
    let unlisted: Vec<String> = unlisted
        .iter()
        .take(MAX_UNLISTED)
        .map(|name| clean_name(name))
        .collect();
    Ok(json!({
        "accounts": rows,
        "source": {
            "panel": field("panel"), "otherPanel": field("other"), "unlisted": unlisted, "unlistedMore": unlisted_more,
            "os": field("os").filter(|v| v.len() <= 120 && !v.chars().any(char::is_control)),
            "freeBytes": number("free"), "tools": tools, "databasesRead": known,
            "workers": capacity(number("cpu").unwrap_or(0), number("memory").unwrap_or(0).saturating_mul(1024))
        }
    }))
}

/// What the services of a server without a panel, or with one that only sets them up, are set to;
/// `part` as [`generic::FACTS`] takes it.
pub(super) async fn plain_server(
    source: &Source,
    known_hosts: &Path,
    panel: &str,
    part: &str,
) -> Result<generic::Server> {
    let out = LinuxHostExecutor::with_limits(LIST_TIMEOUT_MS, 64 * 1024 * 1024)
        .run_command_input(
            &ssh_argv(source, known_hosts, &["/bin/bash", "-s", "--", part]),
            None,
            Some(generic::facts_of(panel).as_bytes()),
        )
        .await?;
    if !out.ok {
        return Err(fetch_failed("reading the server", &out.stderr));
    }
    generic::Server::parse(&out.stdout)
}

/// Adds to the `inventory` of such a server the accounts its services are set to, each
/// under the name it would get here. What the probe found of the same user is a part of them.
fn add_plain(inventory: &mut Value, server: &generic::Server, sizes: &[Option<u64>]) -> Result<()> {
    let (accounts, mut unlisted) = server.accounts(false);
    let known = |name: &Value| accounts.iter().any(|a| *name == a.name.as_str());
    let probed = |list: &mut Value| list.as_array_mut().map(std::mem::take).unwrap_or_default();
    let mut rows = BTreeMap::new();
    for row in probed(&mut inventory["accounts"]) {
        if !known(&row["user"]) {
            rows.insert(row["user"].as_str().unwrap_or_default().to_owned(), row);
        }
    }
    for (at, account) in accounts.iter().enumerate() {
        if !is_panel_account("linux", &account.name) {
            unlisted.push(account.name.clone());
            continue;
        }
        let user = local_name(!account.is_user(), &account.name, &rows);
        let databases: Vec<Value> = account
            .databases
            .iter()
            .map(|db| json!({ "name": db, "bytes": server.schemas.get(db).copied().flatten() }))
            .collect();
        let row = json!({
            "user": user, "sourceAccount": account.name, "domain": account.domain,
            "domains": other_domains(&account.domain, account.names()),
            "diskBytes": sizes.get(at).copied().flatten(), "databases": databases,
            "plan": account.plan(), "suspended": account.is_suspended()
        });
        rows.insert(user, row);
    }
    if rows.len() > MAX_LISTED_ACCOUNTS {
        return Err(malformed());
    }
    let source = &mut inventory["source"];
    let seen = probed(&mut source["unlisted"]);
    let mut left: Vec<Value> = seen.into_iter().filter(|name| !known(name)).collect();
    left.extend(unlisted.iter().map(|n| json!(clean_name(n))));
    let more = left.len().saturating_sub(MAX_UNLISTED) as u64;
    left.truncate(MAX_UNLISTED);
    source["unlisted"] = json!(left);
    source["unlistedMore"] = json!(more + source["unlistedMore"].as_u64().unwrap_or(0));
    source["databasesRead"] = json!(server.databases_read());
    inventory["accounts"] = rows.into_values().collect();
    Ok(())
}

/// The bytes in the folder of each account, in their order; none for one that takes too long.
async fn sizes(remote: &Remote, accounts: &[generic::Account]) -> Result<Vec<Option<u64>>> {
    let mut script = String::from(
        "export LC_ALL=C PATH=/usr/sbin:/usr/bin:/sbin:/bin\n\
         size() { if [ \"$SECONDS\" -lt 60 ]; then timeout 10 du -sxB1 --apparent-size -- \"$1\" 2>/dev/null | cut -f1; fi; echo; }\n",
    );
    for account in accounts {
        script.push_str(&format!("size {}\n", shell_word(&account.real)));
    }
    let out = remote
        .executor
        .run_command_input(
            &ssh_argv(&remote.source, &remote.known_hosts, &["/bin/bash", "-s"]),
            None,
            Some(script.as_bytes()),
        )
        .await?;
    // One answer is a number and an empty line, or the empty line alone.
    let mut found = Vec::new();
    let mut size = None;
    for line in out.stdout.lines() {
        if line.is_empty() {
            found.push(size.take());
        } else {
            size = line.parse().ok();
        }
    }
    Ok(found)
}

pub(super) async fn discover(body: &Value, state_root: &Path) -> Result<Value> {
    let remote = Remote::open(body, "probe").await?;
    let out = remote
        .executor
        .run_command_input(
            &ssh_argv(&remote.source, &remote.known_hosts, &["/bin/bash", "-s"]),
            None,
            Some(PROBE.replace("@AAPANEL@", &export::aapanel()).as_bytes()),
        )
        .await?;
    if !out.ok {
        return Err(fetch_failed("reading the server", &out.stderr));
    }
    if out.stdout.len() > 4 * 1024 * 1024 {
        return Err(malformed());
    }
    let mut inventory = parse_probe(&out.stdout)?;
    if inventory["source"]["panel"] == "cpanel"
        && inventory["source"]["tools"]
            .as_array()
            .is_some_and(|tools| tools.iter().any(|t| t == "whmapi1"))
    {
        let listed = remote
            .whmapi(
                &["listaccts", "want=user,domain,plan,diskused,suspended"],
                "listing the accounts",
            )
            .await
            .and_then(|out| parse_accounts(&out));
        let mut rows = match listed {
            Ok(rows) => rows,
            // A lapsed licence stops the API; the account files and pkgacct go on working.
            Err(_) => {
                let out = remote
                    .executor
                    .run_command_input(
                        &ssh_argv(&remote.source, &remote.known_hosts, &["/bin/bash", "-s"]),
                        None,
                        Some(ACCOUNT_FILES.as_bytes()),
                    )
                    .await?;
                if !out.ok {
                    return Err(fetch_failed("listing the accounts", &out.stderr));
                }
                if out.stdout.len() > 4 * 1024 * 1024 {
                    return Err(malformed());
                }
                file_accounts(&out.stdout)?
            }
        };
        add_domains(&mut rows, &out.stdout);
        inventory["accounts"] = json!(rows);
    }
    let panel = inventory["source"]["panel"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    if generic::asks_services(&panel) {
        let server = plain_server(&remote.source, &remote.known_hosts, &panel, "list").await?;
        let sizes = sizes(&remote, &server.accounts(false).0).await?;
        add_plain(&mut inventory, &server, &sizes)?;
    }
    let meminfo = std::fs::read_to_string("/proc/meminfo").unwrap_or_default();
    let bytes = |key| crate::host_info::parse_meminfo_kb(&meminfo, key);
    let memory = bytes("MemTotal").unwrap_or(0);
    let cpus = std::thread::available_parallelism().map_or(1, |c| c.get() as u64);
    let workers = inventory["source"]["workers"]
        .as_u64()
        .unwrap_or(1)
        .min(capacity(cpus, memory));
    inventory["source"]["workers"] = json!(workers);
    add_room(&mut inventory["source"], state_root, Path::new("/home"));
    // An account with a memory limit may not use swap, so the swap here is no room for it.
    inventory["source"]["memoryFreeBytes"] = json!(bytes("MemAvailable"));
    inventory["source"]["importLimit"] = json!(MAX_TOTAL_BYTES);
    Ok(inventory)
}

/// The free space here for the archives, and for the homes where they lie on another disk.
fn add_room(source: &mut Value, state_root: &Path, homes: &Path) {
    let disk = |path: &Path| {
        let found = path.ancestors().find_map(|p| p.metadata().ok());
        found.map(|m| m.dev())
    };
    source["stagingFreeBytes"] = json!(free_bytes(state_root));
    if disk(homes) != disk(state_root) {
        source["homeFreeBytes"] = json!(free_bytes(homes));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the probe finds when it runs here as `script`.
    fn probed(script: &str) -> Value {
        let ran = std::process::Command::new("bash")
            .args(["-c", script])
            .output()
            .unwrap();
        assert!(ran.status.success(), "{ran:?}");
        parse_probe(&String::from_utf8(ran.stdout).unwrap()).unwrap()
    }

    fn write(path: PathBuf, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    #[test]
    fn homes_on_a_disk_of_their_own_are_measured_there() {
        let state = std::env::temp_dir();
        let mut source = json!({});
        add_room(&mut source, &state, &state.join("not/made/yet"));
        assert!(source["stagingFreeBytes"].is_u64());
        assert!(source.get("homeFreeBytes").is_none());
        add_room(&mut source, &state, Path::new("/proc"));
        assert!(source["homeFreeBytes"].is_u64());
    }

    #[test]
    fn other_panels_list_their_accounts_under_a_name_this_server_takes() {
        let v = parse_probe(
            "panel\thestia\naccount\tbob.smith\tbob.example.test\tdefault\t1048576\tno\n\
             account\t9bob-smith\t\tdefault\t\tyes\naccount\t--all\t\t\t\t\nend\tok\n",
        )
        .unwrap();
        let rows = v["accounts"].as_array().unwrap();
        assert_eq!(rows.len(), 2);
        // One that cannot be passed on as a name is told, not dropped in silence.
        assert_eq!(v["source"]["unlisted"], json!(["--all"]));
        // The names past the limit are counted.
        let many: String = (0..203).map(|n| format!("unlisted\ta_{n}\n")).collect();
        let v = parse_probe(&format!("panel\tlinux\n{many}end\tok\n")).unwrap();
        assert_eq!(v["source"]["unlisted"].as_array().unwrap().len(), 200);
        assert_eq!(v["source"]["unlistedMore"], 3);
        // The accounts of these come from what their services are set to.
        for panel in ["virtualmin", "cloudpanel"] {
            let found = format!("panel\t{panel}\ntool\taccount-backup\nend\tok\n");
            let v = parse_probe(&found).unwrap();
            assert_eq!(v["source"]["panel"], panel);
            assert_eq!(v["source"]["tools"], json!(["account-backup"]));
            assert_eq!(v["accounts"], json!([]));
        }
        let v = parse_probe("panel\tlinux\nother\tISPConfig\nend\tok\n").unwrap();
        assert_eq!(v["source"]["otherPanel"], "ISPConfig");
        let v = parse_probe(
            "panel\thestia\naccount\tbob.smith\tbob.example.test\tdefault\t1048576\tno\n\
             account\t9bob-smith\t\tdefault\t\tyes\nend\tok\n",
        )
        .unwrap();
        let rows = v["accounts"].as_array().unwrap();
        assert_eq!(v["source"]["unlisted"], json!([]));
        assert_eq!(rows[0]["user"], "bobsmith");
        assert_eq!(rows[0]["sourceAccount"], "9bob-smith");
        assert_eq!(rows[0]["diskBytes"], Value::Null);
        assert_eq!(rows[1]["user"], "bobsmith2");
        assert_eq!(rows[1]["domain"], "bob.example.test");

        let v = parse_probe(
            "panel\tcyberpanel\nwebsites\t[{\"domain\":\"../shop\"},{\"domain\":\"a-very-long-shop-name.example.test\",\"package\":\"Default\",\"state\":\"Suspended\"}]\n\
             size\ta-very-long-shop-name.example.test\t42\n\
             name\ta-very-long-shop-name.example.test\tblog.example.test\n\
             name\tanother.example.test\tother.example.test\nend\tok\n",
        )
        .unwrap();
        assert_eq!(v["source"]["unlisted"], json!(["../shop"]));
        assert_eq!(v["accounts"][0]["user"], "averylongshopnam");
        assert_eq!(v["accounts"][0]["diskBytes"], 42);
        assert_eq!(v["accounts"][0]["domains"], json!(["blog.example.test"]));
        assert_eq!(v["accounts"][0]["suspended"], true);

        let list = r#"[{"domain":"shop.example.test","package":"Default","state":"Active"}]"#;
        let quoted = serde_json::to_string(list).unwrap();
        let v = parse_probe(&format!("panel\tcyberpanel\nwebsites\t{quoted}\nend\tok\n")).unwrap();
        assert_eq!(v["accounts"][0]["domain"], "shop.example.test");
    }

    #[test]
    fn virtualmin_and_cloudpanel_are_known_by_their_records_and_offer_their_accounts() {
        use crate::cpanel_import::{cloudpanel, generic::tests::recorded_facts, virtualmin};
        let found = |panel: &str, dir: &Path, answers: &[(&str, &str)], programs: &str| {
            let probe = ["/etc/webmin", "/home/clp"]
                .into_iter()
                .fold(PROBE.replace("@AAPANEL@", ""), |probe, folder| {
                    probe.replace(folder, &format!("{}{folder}", dir.display()))
                });
            let mut found = probed(&probe);
            assert_eq!(found["source"]["panel"], panel);
            let tools = found["source"]["tools"].as_array().unwrap();
            assert!(tools.contains(&json!("account-backup")));
            let said = recorded_facts(panel, dir, "list", answers, programs);
            let server = generic::Server::parse(&said).unwrap();
            add_plain(&mut found, &server, &[Some(10), Some(20)]).unwrap();
            found
        };
        let dir = virtualmin::tests::server();
        let (answers, programs) = (virtualmin::tests::ANSWERS, virtualmin::tests::PROGRAMS);
        let v = found("virtualmin", &dir, &answers, programs);
        let rows = v["accounts"].as_array().unwrap().iter();
        let rows: Vec<Value> = rows
            .map(|r| {
                json!([
                    r["user"],
                    r["sourceAccount"],
                    r["domain"],
                    r["plan"],
                    r["suspended"],
                    r["databases"],
                    r["diskBytes"]
                ])
            })
            .collect();
        assert_eq!(
            json!(rows),
            json!([
                ["old", "old", "old.example", null, true, [{"name":"old_db","bytes":7}], 20],
                ["shop", "shop", "shop.example", "Business", false, [{"name":"shop_live","bytes":500}], 10],
            ])
        );
        assert_eq!(v["source"]["databasesRead"], true);
        let left = v["source"]["unlisted"].to_string();
        assert!(left.contains("ghost.example"), "{left}");

        let dir = cloudpanel::tests::server();
        let v = found("cloudpanel", &dir, &cloudpanel::tests::ANSWERS, "");
        assert_eq!(v["accounts"].as_array().unwrap().len(), 6);
    }

    #[test]
    fn a_server_without_a_panel_offers_its_served_sites_beside_the_folders_nobody_serves() {
        use generic::tests::{ANSWERS, facts, plain_server};
        let dir = plain_server();
        let server = generic::Server::parse(&facts(&dir, "list", &ANSWERS)).unwrap();
        // `ann-b` is no name this server gives an account; her sites come by their own way.
        let mut found = parse_probe(
            "panel\tlinux\nsite\tbob\t1002\t10\nunlisted\tann-b\nunlisted\tc_d\nend\tok\n",
        )
        .unwrap();
        add_plain(&mut found, &server, &[Some(5), None]).unwrap();
        let rows = found["accounts"].as_array().unwrap();
        let row = |at: usize, key: &str| rows[at][key].clone();
        assert_eq!(rows.len(), 3);
        assert_eq!(row(0, "user"), "annb");
        assert_eq!(row(0, "sourceAccount"), "ann-b");
        assert_eq!(row(0, "diskBytes"), 5);
        assert_eq!(row(0, "domains"), json!(["blog.example.net"]));
        assert_eq!(row(1, "domains"), json!([]));
        assert_eq!(row(2, "domains"), json!(["old-shop.example"]));
        assert_eq!(row(1, "user"), "bob");
        assert_eq!(row(1, "sourceAccount"), Value::Null);
        assert_eq!(row(2, "user"), "shop");
        assert_eq!(row(2, "sourceAccount"), "shop.example");
        assert_eq!(row(2, "diskBytes"), Value::Null);
        assert_eq!(
            row(2, "databases"),
            json!([{ "name": "shop_live", "bytes": 500 }])
        );
        let unlisted = found["source"]["unlisted"].to_string();
        assert!(unlisted.contains("c_d") && unlisted.contains("api.example"));
        assert!(!unlisted.contains("ann-b"), "{unlisted}");
        assert_eq!(found["source"]["databasesRead"], true);
    }

    /// The probe itself, on a DirectAdmin whose nightly count has not run for `bob`, has found
    /// less than a megabyte for `carol` and has counted `dave`.
    #[test]
    fn a_directadmin_account_its_panel_has_not_counted_is_measured() {
        let dir = crate::test_dir::TestDir::new("xpanel-probe-directadmin");
        for (user, usage) in [("bob", "0.0"), ("carol", "0.75"), ("dave", "12.5")] {
            let records = dir.join(format!("directadmin/data/users/{user}"));
            std::fs::create_dir_all(&records).unwrap();
            std::fs::write(
                records.join("user.conf"),
                format!("domain={user}.example.test\npackage=basic\nsuspended=no\n"),
            )
            .unwrap();
            std::fs::write(records.join("user.usage"), format!("quota={usage}\n")).unwrap();
            write(
                records.join("domains.list"),
                &format!("{user}.example.test\n"),
            );
            let home = dir.join(format!("home/{user}"));
            std::fs::create_dir_all(&home).unwrap();
            std::fs::write(home.join("index.html"), vec![b'x'; 300_000]).unwrap();
        }
        let bob = dir.join("directadmin/data/users/bob");
        write(bob.join("domains.list"), "bob.example.test\nShop.test\n");
        write(bob.join("domains/shop.test.subdomains"), "blog\n\n../x\n");
        write(
            bob.join("domains/shop.test.subdomains.docroot.override"),
            "no.test\n",
        );
        write(bob.join("domains/bob.example.test.subdomains"), "");
        write(
            bob.join("domains/bob.example.test.pointers"),
            "bob-alias.test=type=alias\nold-bob.test=type=pointer\n",
        );
        let homes = dir.join("home").display().to_string();
        let probe = PROBE
            .replace(
                "/usr/local/directadmin",
                &dir.join("directadmin").display().to_string(),
            )
            .replace("/home", &homes);
        let found = probed(&probe);
        assert_eq!(found["source"]["panel"], "directadmin");
        let size = |n: usize| found["accounts"][n]["diskBytes"].as_u64().unwrap_or(0);
        assert!((300_000..400_000).contains(&size(0)), "{found}");
        assert!((300_000..400_000).contains(&size(1)), "{found}");
        assert_eq!(size(2), 12 * 1_048_576);
        assert_eq!(
            found["accounts"][0]["domains"],
            json!([
                "blog.shop.test",
                "bob-alias.test",
                "old-bob.test",
                "shop.test"
            ])
        );
        assert_eq!(found["accounts"][1]["domains"], json!([]));
    }

    #[test]
    fn every_hestiacp_account_can_come_with_the_room_of_roots_folder() {
        let dir = crate::test_dir::TestDir::new("xpanel-probe-hestia");
        let panel = dir.join("hestia").display().to_string();
        let user = |name: &str| dir.join("hestia/data/users").join(name);
        write(
            user("ann").join("user.conf"),
            "PACKAGE='default'\nU_DISK='3'\nSUSPENDED='no'\n",
        );
        write(
            user("ann").join("web.conf"),
            "DOMAIN='ann.test' IP='192.0.2.7' ALIAS='www.ann.test,ann-alias.test' TPL='default'\n\
             DOMAIN='blog.ann.test' IP='192.0.2.7' ALIAS='*.blog.ann.test' TPL='default'\n\
             DOMAIN='second.test' IP='192.0.2.7' ALIAS='' TPL='default'\n",
        );
        write(
            user("mail").join("user.conf"),
            "U_DISK='3'\nBACKUPS='0'\nSUSPENDED='yes'\n",
        );
        write(user("mail").join("web.conf"), "");
        write(
            user("mail").join("mail.conf"),
            "DOMAIN='mail.test' ANTIVIRUS='no'\n",
        );
        write(user("none").join("user.conf"), "U_DISK='3'\n");
        let probe = PROBE.replace("/usr/local/hestia", &panel);
        let script =
            format!("df() {{ [ \"$*\" = '-PB1 /root' ] && printf 'head\\nd 0 0 7\\n'; }}\n{probe}");
        let found = probed(&script);
        assert_eq!(found["source"]["panel"], "hestia");
        assert_eq!(found["source"]["freeBytes"], 7);
        assert_eq!(found["accounts"][0]["domain"], "ann.test");
        assert_eq!(
            found["accounts"][0]["domains"],
            json!(["ann-alias.test", "blog.ann.test", "second.test"])
        );
        assert_eq!(found["accounts"][1]["domain"], "mail.test");
        assert_eq!(found["accounts"][1]["domains"], json!([]));
        assert_eq!(found["accounts"][2]["domain"], Value::Null);
        assert_eq!(found["accounts"][1]["suspended"], true);
    }

    #[test]
    fn a_cpanel_account_has_the_domains_the_server_records_for_it() {
        let dir = crate::test_dir::TestDir::new("xpanel-probe-cpanel");
        std::fs::create_dir(dir.join("cpanel")).unwrap();
        let list = dir.join("userdomains");
        let probe = PROBE
            .replace("/usr/local/cpanel", dir.join("cpanel").to_str().unwrap())
            .replace("/etc/userdomains", list.to_str().unwrap());
        let said = || {
            let ran = std::process::Command::new("bash")
                .args(["-c", &probe])
                .output()
                .unwrap();
            assert!(ran.status.success(), "{ran:?}");
            String::from_utf8(ran.stdout).unwrap()
        };
        let accounts = || {
            file_accounts("account\tbob\tbob.test\t\t\t\naccount\tfred\tfred.test\t\t\t\nend\tok\n")
                .unwrap()
        };
        // Without its list the accounts are there all the same.
        let mut rows = accounts();
        add_domains(&mut rows, &said());
        assert_eq!(rows[0]["domains"], json!([]));

        write(
            list.clone(),
            "*: nobody\nserver.test: nobody\nshop.test: bob\nbob.test: bob\n*.bob.test: bob\nblog.bob.test: bob\nfred.test: fred\n",
        );
        let text = said();
        assert!(!text.contains("nobody"), "{text}");
        let mut rows = accounts();
        add_domains(&mut rows, &text);
        assert_eq!(rows[0]["domains"], json!(["blog.bob.test", "shop.test"]));
        assert_eq!(rows[1]["domains"], json!([]));

        // The accounts come through whatever the number of names.
        let many: String = (0..60_000)
            .map(|n| format!("a-rather-long-name-of-a-domain-{n:05}.test: bob\n"))
            .collect();
        write(list.clone(), &many);
        let text = said();
        assert!(text.len() < 2_200_000 && text.ends_with("end\tok\n"));
        let mut rows = accounts();
        add_domains(&mut rows, &text);
        assert_eq!(rows[0]["domains"].as_array().unwrap().len(), MAX_DOMAINS);
    }

    #[test]
    fn the_other_domains_of_a_row_are_clean_names_told_once() {
        let names = [
            "shop.test",
            "SHOP.test",
            " blog.main.test ",
            "main.test",
            "Main.Test",
            "www.main.test",
            "www.shop.test",
            "www.alone.test",
            "*.main.test",
            "_.main.test",
            "a..b",
            "localhost",
            "",
            "x.test/../y",
            "xn--mgbh0fb.test",
        ];
        assert_eq!(
            other_domains("main.test", names),
            json!([
                "blog.main.test",
                "shop.test",
                "www.alone.test",
                "xn--mgbh0fb.test"
            ])
        );
        assert_eq!(other_domains("", []), json!([]));
    }

    #[test]
    fn a_site_of_aapanel_has_the_other_names_of_its_records() {
        let dir = crate::test_dir::TestDir::new("xpanel-probe-aapanel");
        let panel = dir.join("server/panel");
        write(
            panel.join("pyenv/bin/python3"),
            "#!/bin/sh\nexec python3 \"$@\"\n",
        );
        let runs = std::os::unix::fs::PermissionsExt::from_mode(0o755);
        std::fs::set_permissions(panel.join("pyenv/bin/python3"), runs).unwrap();
        std::fs::create_dir(panel.join("data")).unwrap();
        let records = format!(
            r#"
import sqlite3
c = sqlite3.connect('{}/data/default.db')
c.executescript("""
CREATE TABLE sites (id, name, path, status, project_type, parent_id);
CREATE TABLE domain (id, pid, name, port);
CREATE TABLE binding (id, pid, domain, path, port);
INSERT INTO sites VALUES (1, 'shop.test', '/none', '1', 'PHP', 0), (2, 'app', '/none', '1', 'Node', 0);
INSERT INTO domain VALUES (1, 1, 'shop.test', 80), (2, 1, 'Second.test', 80), (3, 1, 'موقع.test', 80),
    (4, 1, 'www.shop.test', 80), (5, 1, 'second.test', 8080), (6, 2, 'app.test', 80);
INSERT INTO binding VALUES (1, 1, 'forum.test', '/forum', 80);
""")
c.commit()
"#,
            panel.display()
        );
        let made = std::process::Command::new("python3")
            .args(["-I", "-c", &records])
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
        let probe = PROBE.replace("@AAPANEL@", &export::aapanel());
        let found = probed(&probe.replace("/www/server", dir.join("server").to_str().unwrap()));
        assert_eq!(found["source"]["panel"], "aapanel");
        assert_eq!(found["accounts"][0]["domain"], "app.test");
        assert_eq!(found["accounts"][0]["domains"], json!([]));
        assert_eq!(found["accounts"][1]["domain"], "shop.test");
        assert_eq!(
            found["accounts"][1]["domains"],
            json!(["forum.test", "second.test", "xn--4gbrim.test"])
        );
        // The conversion in place asks for the names alone.
        let script = dir.join("aapanel.py");
        let text = export::aapanel().replace("/www/server", dir.join("server").to_str().unwrap());
        std::fs::write(&script, text).unwrap();
        let named = std::process::Command::new("python3")
            .arg(&script)
            .arg("names")
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&named.stdout),
            "shop.test\napp.test\n",
            "{named:?}"
        );
    }

    #[test]
    fn cpanel_accounts_are_read_from_its_files_when_its_api_refuses() {
        let rows = file_accounts(
            "account\tbob\tbob.example\tbasic\t5242880\t\naccount\tfred\tfred.example\t\t\t1\n\
             account\tBad Name\tx\t\t\t\nend\tok\n",
        )
        .unwrap();
        assert_eq!(
            rows,
            [
                json!({"user":"bob","domain":"bob.example","plan":"basic","diskBytes":5242880,"suspended":false}),
                json!({"user":"fred","domain":"fred.example","plan":"","diskBytes":null,"suspended":true}),
            ]
        );
        assert!(file_accounts("account\tbob\tbob.example\tbasic\t1\t\n").is_err());
    }

    #[test]
    fn plain_sites_get_only_databases_the_account_can_own() {
        let v = parse_probe("panel\tlinux\nos\tLinux 9\nfree\t10240\ntool\ttar\nsite\tbob\t1002\t543\nsite\troot\t1001\t1\ndatabase\tbob_shop\t400\ndatabase\tdave_shop\t20\ndatabase\tbob_../escape\t30\ndatabases\tok\nend\tok\n").unwrap();
        assert_eq!(
            v["accounts"],
            json!([{"user":"bob","uid":1002,"diskBytes":543,"databases":[{"name":"bob_shop","bytes":400}],"domains":[]}])
        );
        assert_eq!(v["source"]["tools"], json!(["tar"]));
        assert_eq!(v["source"]["freeBytes"], 10240);
    }

    #[test]
    fn missing_site_or_database_sizes_are_distinct_from_measured_zero() {
        let v = parse_probe(concat!(
            "panel\tlinux\nsite\tbob\t1002\tunknown\n",
            "database\tbob_shop\tNULL\ndatabase\tbob_empty\t0\n",
            "databases\tok\nend\tok\n",
        ))
        .unwrap();
        let row = &v["accounts"][0];
        assert_eq!(row["diskBytes"], Value::Null);
        assert_eq!(
            row["databases"],
            json!([
                {"name":"bob_shop","bytes":null}, {"name":"bob_empty","bytes":0}
            ])
        );
    }

    #[test]
    fn a_plesk_subscription_is_measured_where_its_settings_put_it() {
        let step = PROBE.split("\nplesk)\n").nth(1).expect("plesk");
        let step = step.split("\n    ;;\n").next().expect("end of plesk");
        let dir = crate::test_dir::TestDir::new("xpanel-inventory-plesk");
        std::fs::create_dir_all(dir.join("mail/shop.example")).unwrap();
        let conf = dir.join("psa.conf");
        let base = dir.display();
        std::fs::write(
            &conf,
            format!("HTTPD_VHOSTS_D {base}/sites\nPLESK_MAILNAMES_D {base}/mail\n"),
        )
        .unwrap();
        let step = step
            .replace("[ -x /usr/sbin/plesk ]", "true")
            .replace("/etc/psa/psa.conf", conf.to_str().unwrap());
        let ran = std::process::Command::new("sh")
            .arg("-c")
            .arg(format!(
                "set -eu\nplesk() {{ case $1 in db) printf 'name\\tshop.example\\tblog.example\\n' ;; *) echo shop.example ;; esac; }}\nbounded() {{ cat; }}\nmeasure() {{ echo \"$*\"; }}\naccount() {{ echo \"$4\"; }}\n{step}"
            ))
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&ran.stdout),
            format!(
                "tool\taccount-backup\n{base}/sites/shop.example/ {base}/mail/shop.example\nname\tshop.example\tblog.example\n"
            ),
            "{ran:?}"
        );
    }

    #[test]
    fn partial_probes_do_not_turn_into_plain_servers() {
        assert!(parse_probe("panel\tlinux\n").is_err());
        assert!(parse_probe("end\tok\n").is_err());
        assert!(parse_probe("panel\tcpanel\npanel\tlinux\nend\tok\n").is_err());
        let v = parse_probe("panel\tplesk\nend\tok\n").unwrap();
        assert_eq!(v["source"]["panel"], "plesk");
        assert_eq!(v["source"]["freeBytes"], Value::Null);
        assert_eq!(v["source"]["workers"], 1);
        assert_eq!(capacity(4, 8 << 30), 2);
    }
}
