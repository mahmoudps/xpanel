//! A read-only inventory over the same pinned SSH connection as the fetch. Never source
//! os-release or execute a command supplied by the source. Only plain Linux sites under
//! /home/<user>/public_html are eligible when no control panel is detected.

use std::collections::BTreeMap;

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
df -PB1 /root | awk 'NR==2 {print "free\t"$4}'
printf 'cpu\t%s\n' "$(nproc)"
awk '/^MemTotal:/ {print "memory\t"$2}' /proc/meminfo
for tool in /usr/local/cpanel/scripts/pkgacct /usr/local/cpanel/bin/whmapi1 /usr/bin/rsync /usr/bin/tar /usr/bin/gzip /usr/bin/sha256sum /usr/bin/nice /usr/bin/ionice /usr/sbin/runuser /usr/bin/mariadb-dump /usr/bin/mysqldump; do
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
printf 'end\tok\n'
"#;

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
                        | "rsync"
                        | "tar"
                        | "gzip"
                        | "sha256sum"
                        | "nice"
                        | "ionice"
                        | "runuser"
                        | "mariadb-dump"
                        | "mysqldump"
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
    let rows = sites
        .into_iter()
        .map(|(user, (uid, disk))| {
            json!({
                "user": user, "uid": uid, "diskBytes": disk,
                "databases": if known { databases.remove(user).unwrap_or_default() } else { vec![] }
            })
        })
        .collect::<Vec<_>>();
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
    let source = parse_source(body)?;
    let pinned = body["hostKeyFingerprint"]
        .as_str()
        .filter(|f| is_host_key_fingerprint(f))
        .ok_or_else(|| invalid("a confirmed SHA256 host key fingerprint is required"))?;
    let executor = LinuxHostExecutor::with_limits(LIST_TIMEOUT_MS, 4 * 1024 * 1024);
    let name = format!("probe-{}", uuid::Uuid::new_v4());
    let (known_hosts, _known) = pin(&executor, &source, pinned, &name).await?;
    let out = executor
        .run_command_input(
            &ssh_argv(&source, &known_hosts, &["/bin/bash", "-s"]),
            None,
            Some(PROBE.as_bytes()),
        )
        .await?;
    if !out.ok {
        return Err(malformed());
    }
    let mut inventory = parse_probe(&out.stdout)?;
    if inventory["source"]["panel"] == "cpanel"
        && inventory["source"]["tools"]
            .as_array()
            .is_some_and(|tools| tools.iter().any(|t| t == "whmapi1"))
    {
        let out = whmapi(
            body,
            &["listaccts", "want=user,domain,plan,diskused,suspended"],
            "listing the accounts",
        )
        .await?;
        inventory["accounts"] = json!(parse_accounts(&out)?);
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
    let scratch = ["/usr/bin/rsync", "/usr/bin/systemd-run", TAR, SSH]
        .iter()
        .all(|p| Path::new(p).is_file())
        .then(|| free_bytes(Path::new("/var/tmp")))
        .flatten();
    use std::os::unix::fs::MetadataExt;
    let shared = std::fs::metadata("/var/tmp")
        .and_then(|tmp| std::fs::metadata(state_root).map(|state| tmp.dev() == state.dev()))
        .unwrap_or(true);
    inventory["source"]["sharedScratch"] = json!(shared);
    inventory["source"]["workers"] = json!(workers);
    inventory["source"]["stagingFreeBytes"] = json!(free_bytes(state_root));
    inventory["source"]["rsyncFreeBytes"] = json!(scratch);
    inventory["source"]["importLimit"] = json!(MAX_TOTAL_BYTES);
    Ok(inventory)
}

#[cfg(test)]
mod tests {
    use super::*;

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
