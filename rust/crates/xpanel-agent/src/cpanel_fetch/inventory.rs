//! A read-only inventory over the same pinned SSH connection as the fetch. Never source
//! os-release or execute a command supplied by the source. Only plain Linux sites under
//! /home/<user>/public_html are eligible when no control panel is detected.

use std::collections::BTreeMap;
use std::os::unix::fs::MetadataExt;

use super::export::{is_panel, is_panel_account, named_by_domain};
use super::*;
use crate::website_backups::free_bytes;

const PROBE: &str = r#"
set -euo pipefail
export LC_ALL=C PATH=/usr/sbin:/usr/bin:/sbin:/bin
panel=linux
if [ -d /usr/local/cpanel ]; then panel=cpanel
elif [ -d /opt/xpanel ]; then panel=xpanel
elif [ -d /usr/local/directadmin ]; then panel=directadmin
elif [ -d /usr/local/psa ] || [ -d /opt/psa ]; then panel=plesk
elif [ -d /usr/local/hestia ]; then panel=hestia
elif [ -d /usr/local/CyberCP ]; then panel=cyberpanel
fi
printf 'panel\t%s\n' "$panel"
awk -F= '/^PRETTY_NAME=/{gsub(/"/,"",$2);print "os\t"$2;exit}' /etc/os-release || :
exports=/root
if [ "$panel" = directadmin ]; then exports=/home; fi
# HestiaCP makes its backup in /backup, and it moves to /root from there: the smaller room counts.
if [ "$panel" = hestia ] && [ -d /backup ]; then exports="/root /backup"; fi
df -PB1 $exports | awk 'NR>1 && (free=="" || $4+0<free+0) {free=$4} END {print "free\t"free}'
printf 'cpu\t%s\n' "$(nproc)"
awk '/^MemTotal:/ {print "memory\t"$2}' /proc/meminfo
for tool in /usr/local/cpanel/scripts/pkgacct /usr/local/cpanel/bin/whmapi1 /usr/bin/tar /usr/bin/gzip /usr/bin/sha256sum /usr/bin/nice /usr/bin/ionice /usr/sbin/runuser /usr/bin/mariadb-dump /usr/bin/mysqldump; do
    if [ -x "$tool" ]; then printf 'tool\t%s\n' "${tool##*/}"; fi
done
if [ "$panel" = linux ]; then
    getent passwd | awk -F: '$3>=1000 && $3<65534 && $6=="/home/"$1 && $1~/^[a-z][a-z0-9]*$/ && length($1)<=16 {print $1, $3}' |
    while read -r user uid; do
        home="/home/$user"
        site="$home/public_html"
        [ -d "$site" ] && [ ! -L "$home" ] && [ ! -L "$site" ] || continue
        [ "$(stat -c %u -- "$home")" = "$uid" ] && [ "$(stat -c %u -- "$site")" = "$uid" ] || continue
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
# The disk an account takes by the panel's own count in megabytes, which its nightly job makes: 0
# until that has run, and for less than one.
disk() { case "${1%%.*}" in ''|*[!0-9]*|0) measure "/home/$2" ;; *) echo "$((${1%%.*} * 1048576))" ;; esac; }
value() { sed -n "s/^$1=['\"]\{0,1\}\([^'\"]*\).*/\1/p" "$2" 2>/dev/null | head -n 1 || :; }
account() { printf 'account\t%s\t%s\t%s\t%s\t%s\t%s\n' "$1" "$2" "$3" "$4" "$5" "$6"; }
case "$panel" in
directadmin)
    if [ -x /usr/local/directadmin/directadmin ]; then printf 'tool\taccount-backup\n'; fi
    for dir in /usr/local/directadmin/data/users/*/; do
        conf="$dir/user.conf"
        [ -f "$conf" ] || continue
        user=$(basename "$dir")
        account "$user" "$(value domain "$conf")" "$(value package "$conf")" "$(disk "$(value quota "$dir/user.usage")" "$user")" "$(value suspended "$conf")" yes
    done
    ;;
plesk)
    if [ -x /usr/sbin/plesk ]; then
        printf 'tool\taccount-backup\n'
        plesk bin subscription --list </dev/null 2>/dev/null | while read -r domain; do
            set -- "/var/www/vhosts/$domain"
            if [ -d "/var/qmail/mailnames/$domain" ]; then set -- "$@" "/var/qmail/mailnames/$domain"; fi
            account "$domain" "$domain" '' "$(measure "$@")" '' yes
        done
    fi
    ;;
hestia)
    root=/usr/local/hestia
    if [ -x "$root/bin/v-backup-user" ]; then printf 'tool\taccount-backup\n'; fi
    system=$(value BACKUP_SYSTEM "$root/conf/hestia.conf")
    for dir in "$root"/data/users/*/; do
        conf="$dir/user.conf"
        [ -f "$conf" ] || continue
        user=$(basename "$dir")
        limit=$(value BACKUPS "$conf")
        records=$(grep -c "^BACKUP='" "$dir/backup.conf" 2>/dev/null || :)
        files=$(find /backup -maxdepth 1 -type f -name "$user.[0-9]*.tar" 2>/dev/null | wc -l || :)
        ready=no
        case "$limit" in ''|*[!0-9]*) ;; *)
            if [ "$system" = local ] && [ "$(value SUSPENDED "$conf")" = no ] &&
                [ "${records:-0}" -lt "$limit" ] && [ "$files" -lt "$limit" ]; then ready=yes; fi ;;
        esac
        account "$user" "$(value DOMAIN "$dir/web.conf")" "$(value PACKAGE "$conf")" "$(disk "$(value U_DISK "$conf")" "$user")" "$(value SUSPENDED "$conf")" "$ready"
    done
    ;;
cyberpanel)
    if [ -x /usr/bin/cyberpanel ]; then
        printf 'tool\taccount-backup\n'
        printf 'websites\t%s\n' "$(cyberpanel listWebsitesJson </dev/null 2>/dev/null | tail -n 1)"
        for dir in /home/*/public_html; do
            home=${dir%/public_html}
            [ -d "$dir" ] && printf 'size\t%s\t%s\n' "${home##*/}" "$(measure "$home")"
        done
    fi
    ;;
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
/// of a login, or of the first label where the panel names accounts by domain, made unique
/// among `taken`.
fn local_name(panel: &str, account: &str, taken: &BTreeMap<String, Value>) -> String {
    let first = match account.split_once('.') {
        Some((label, _)) if named_by_domain(panel) => label,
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

/// The accounts another panel lists, each under the name it would get here.
fn panel_accounts(panel: &str, text: &str) -> Result<Vec<Value>> {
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
            ["account", name, domain, plan, size, suspended, ready]
                if is_panel_account(panel, name) =>
            {
                let domain = Some(*domain).filter(|d| xpanel_os::validate::is_domain_name(d));
                found.push((
                    (*name).to_owned(),
                    json!({
                        "domain": domain, "plan": known(plan), "diskBytes": size.parse::<u64>().ok(),
                        "suspended": *suspended == "yes", "exportable": *ready == "yes"
                    }),
                ));
            }
            ["websites", list] => {
                let list: Vec<Value> = serde_json::from_str(list).map_err(|_| malformed())?;
                for site in &list {
                    let name = site["domain"].as_str().unwrap_or_default();
                    if is_panel_account(panel, name) {
                        found.push((
                            name.to_owned(),
                            json!({
                                "domain": name, "plan": known(site["package"].as_str().unwrap_or_default()),
                                "diskBytes": sizes.get(name), "suspended": site["state"] == "Suspended",
                                "exportable": true
                            }),
                        ));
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
        let user = local_name(panel, &name, &rows);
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
            [key, val]
                if matches!(
                    *key,
                    "os" | "cpu" | "memory" | "free" | "panel" | "databases" | "end"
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
            Some("linux" | "cpanel" | "xpanel" | "directadmin" | "plesk" | "hestia" | "cyberpanel")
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
    if is_panel(panel) {
        rows = panel_accounts(panel, text)?;
    }
    Ok(json!({
        "accounts": rows,
        "source": {
            "panel": field("panel"),
            "os": field("os").filter(|v| v.len() <= 120 && !v.chars().any(char::is_control)),
            "freeBytes": number("free"), "tools": tools, "databasesRead": known,
            "workers": capacity(number("cpu").unwrap_or(0), number("memory").unwrap_or(0).saturating_mul(1024))
        }
    }))
}

pub(super) async fn discover(body: &Value, state_root: &Path) -> Result<Value> {
    let remote = Remote::open(body, "probe").await?;
    let out = remote
        .executor
        .run_command_input(
            &ssh_argv(&remote.source, &remote.known_hosts, &["/bin/bash", "-s"]),
            None,
            Some(PROBE.as_bytes()),
        )
        .await?;
    if !out.ok || out.stdout.len() > 4 * 1024 * 1024 {
        return Err(unreached(&out.stderr).unwrap_or_else(malformed));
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
        inventory["accounts"] = match listed {
            Ok(rows) => json!(rows),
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
                if !out.ok || out.stdout.len() > 4 * 1024 * 1024 {
                    return Err(malformed());
                }
                json!(file_accounts(&out.stdout)?)
            }
        };
    }
    let memory = std::fs::read_to_string("/proc/meminfo")
        .ok()
        .and_then(|s| crate::host_info::parse_meminfo(&s).ok())
        .map_or(0, |m| m.total_bytes);
    let cpus = std::thread::available_parallelism().map_or(1, |c| c.get() as u64);
    let workers = inventory["source"]["workers"]
        .as_u64()
        .unwrap_or(1)
        .min(capacity(cpus, memory));
    inventory["source"]["workers"] = json!(workers);
    add_room(&mut inventory["source"], state_root, Path::new("/home"));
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
            "panel\thestia\naccount\tbob.smith\tbob.example.test\tdefault\t1048576\tno\tyes\n\
             account\t9bob-smith\t\tdefault\t\tyes\tno\naccount\t--all\t\t\t\t\tyes\nend\tok\n",
        )
        .unwrap();
        let rows = v["accounts"].as_array().unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["user"], "bobsmith");
        assert_eq!(rows[0]["sourceAccount"], "9bob-smith");
        assert_eq!(rows[0]["diskBytes"], Value::Null);
        assert_eq!(rows[0]["exportable"], false);
        assert_eq!(rows[1]["user"], "bobsmith2");
        assert_eq!(rows[1]["domain"], "bob.example.test");

        let v = parse_probe(
            "panel\tcyberpanel\nwebsites\t[{\"domain\":\"a-very-long-shop-name.example.test\",\"package\":\"Default\",\"state\":\"Suspended\"}]\n\
             size\ta-very-long-shop-name.example.test\t42\nend\tok\n",
        )
        .unwrap();
        assert_eq!(v["accounts"][0]["user"], "averylongshopnam");
        assert_eq!(v["accounts"][0]["diskBytes"], 42);
        assert_eq!(v["accounts"][0]["suspended"], true);
    }

    /// The probe itself, on a DirectAdmin whose nightly count has not run for `bob`, has found
    /// less than a megabyte for `carol` and has counted `dave`.
    #[test]
    fn a_directadmin_account_its_panel_has_not_counted_is_measured_and_so_is_the_export_disk() {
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
            let home = dir.join(format!("home/{user}"));
            std::fs::create_dir_all(&home).unwrap();
            std::fs::write(home.join("index.html"), vec![b'x'; 300_000]).unwrap();
        }
        let homes = dir.join("home").display().to_string();
        let probe = PROBE
            .replace(
                "/usr/local/directadmin",
                &dir.join("directadmin").display().to_string(),
            )
            .replace("/home", &homes);
        // Only the disk of the homes has room: the export is written there.
        let script = format!(
            "df() {{ [ \"$2\" = '{homes}' ] && n=7 || n=1; printf 'head\\ndisk 0 0 %s\\n' $n; }}\n{probe}"
        );
        let ran = std::process::Command::new("bash")
            .args(["-c", &script])
            .output()
            .unwrap();
        assert!(ran.status.success(), "{ran:?}");
        let found = parse_probe(&String::from_utf8(ran.stdout).unwrap()).unwrap();
        assert_eq!(found["source"]["panel"], "directadmin");
        assert_eq!(found["source"]["freeBytes"], 7);
        let size = |n: usize| found["accounts"][n]["diskBytes"].as_u64().unwrap_or(0);
        assert!((300_000..400_000).contains(&size(0)), "{found}");
        assert!((300_000..400_000).contains(&size(1)), "{found}");
        assert_eq!(size(2), 12 * 1_048_576);
    }

    #[test]
    fn hestiacp_has_the_smaller_room_of_its_backup_folder_and_of_roots() {
        let dir = crate::test_dir::TestDir::new("xpanel-probe-hestia");
        let backup = dir.join("backup").display().to_string();
        let panel = dir.join("hestia").display().to_string();
        std::fs::create_dir_all(&backup).unwrap();
        std::fs::create_dir_all(&panel).unwrap();
        let probe = PROBE
            .replace("/usr/local/hestia", &panel)
            .replace("/backup", &backup);
        let script = format!(
            "df() {{ [ \"$2 $3\" = '/root {backup}' ] && printf 'head\\nd 0 0 90\\nd 0 0 7\\n'; }}\n{probe}"
        );
        let ran = std::process::Command::new("bash")
            .args(["-c", &script])
            .output()
            .unwrap();
        assert!(ran.status.success(), "{ran:?}");
        let found = parse_probe(&String::from_utf8(ran.stdout).unwrap()).unwrap();
        assert_eq!(found["source"]["panel"], "hestia");
        assert_eq!(found["source"]["freeBytes"], 7);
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
            json!([{"user":"bob","uid":1002,"diskBytes":543,"databases":[{"name":"bob_shop","bytes":400}]}])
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
