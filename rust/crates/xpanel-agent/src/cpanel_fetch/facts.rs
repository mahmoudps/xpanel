//! What the source server says of an account that no record or backup of a panel holds: the
//! programs that run under it, its folders on other disks, its lines in the system's own cron
//! files, its PHP programs with what each gives a site that sets nothing itself and, on cPanel, whose mail the
//! server passes on.

use std::collections::BTreeMap;

use serde_json::{Value, json};

use super::Method;
use crate::cpanel_import::mail_route;

/// Where the packages of a system and of each panel put the PHP that serves sites; the running ones
/// come first. A module of Apache serves with the settings beside it or, on Red Hat, with those of
/// the command line.
const PHP_PROGRAMS: &str = "/opt/cpanel/ea-php*/root/usr/bin/php-cgi /opt/plesk/php/*/sbin/php-fpm \
/usr/local/php*/sbin/php-fpm* /www/server/php/*/sbin/php-fpm /usr/local/lsws/lsphp*/bin/lsphp \
/opt/remi/php*/root/usr/sbin/php-fpm /usr/sbin/php-fpm* /etc/php/*/apache2/php.ini /usr/bin/php";

/// Prints one fact a line, `<kind> TAB <text>`, and `read` at the end. Arguments: the panel and
/// the account's name there. `folder`, where [`script`] sets it, is where the account lies.
const SCRIPT: &str = r#"
set -u
export PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin LC_ALL=C
panel=$1 account=$2 owner=$2 home=${folder:-} within=
if [ -n "$home" ]; then
    owner=$(stat -c %U -- "$home")
    # The user of a folder that is no user's home may have other sites: only what names it counts.
    [ "$owner" = "$account" ] || within=$home
elif [ "$panel" = plesk ]; then
    home=$(awk '$1 == "HTTPD_VHOSTS_D" { print $2; exit }' /etc/psa/psa.conf)
    home=${home:-/var/www/vhosts}/$account
elif [ "$panel" = aapanel ]; then
    # All its sites belong to one user, whose programs and tasks are no single site's.
    owner=root
    home=$(/www/server/panel/pyenv/bin/python3 - "$account" folder - <<'PY'
@AAPANEL@
PY
    )
else
    home=$(getent passwd -- "$account" | cut -d: -f6)
    home=${home:-/home/$account}
fi
home=$(readlink -f -- "$home") && [ -d "$home" ] || exit 1
# These name an account by its domain; its files belong to a user with another name.
case $panel in plesk|cyberpanel) owner=$(stat -c %U -- "$home") ;; esac
if [ "$owner" != root ] && [ -z "$within" ]; then
    echo owner
    ps -U "$owner" -o comm= | sort -u | awk '{ print "program\t" $0 }'
fi
# Its own tasks there, and those another user runs in its folder.
for f in /etc/crontab /etc/cron.d/*; do
    [ ! -f "$f" ] || awk -v u="$owner" -v f="$f" -v h="$home/" -v w="$within" '
        $1 ~ /^#/ { next }
        (w == "" && u != "root" && ($6 == u || ($1 ~ /^@/ && $2 == u))) || index($0, h) || (w != "" && index($0, w "/")) { print "cron\t" f ": " $0 }' "$f"
done
awk -v h="$home/" 'index($2, h) == 1 { print "disk\t" $2 }' /proc/self/mounts
# A cache server is no part of an account: the settings of its sites say that they use one.
if ps -A -o comm= | grep -qE '^(redis-server|valkey-server|memcached)$'; then
    timeout 30 find "$home" -maxdepth 6 -type f -size -512k \( -name .env -o -name wp-config.php \
        -o -name object-cache.php -o -name env.php -o -name settings.php -o -name configuration.php \) \
        -print 2>/dev/null | head -n 2000 | while IFS= read -r f; do
        case $f in
            */.env) chosen='^[A-Z_]+=["'"'"']?(redis|memcached)["'"'"']?[[:space:]]*$' ;;
            *) chosen='redis|memcache' ;;
        esac
        ! grep -qiE "$chosen" "$f" || printf 'cache\t%s\n' "${f#"$home"/}"
    done
fi
for engine in docker podman; do
    command -v "$engine" >/dev/null || continue
    timeout 20 "$engine" ps -aq 2>/dev/null | head -n 500 | xargs -r timeout 20 "$engine" inspect \
        -f '{{.Name}}{{range .Mounts}}{{"\t"}}{{.Source}}{{end}}' 2>/dev/null |
        awk -F '\t' -v h="$home/" '{ for (i = 2; i <= NF; i++) if (index($i "/", h) == 1) { sub("^/", "", $1); print "container\t" $1; next } }'
done
# The version behind each plain name of PHP, which a task runs.
for at in /usr/bin/php /usr/local/bin/php; do
    [ ! -x "$at" ] || timeout 10 "$at" -v 2>/dev/null </dev/null |
        awk -v at="$at" '$1 == "PHP" { split($2, n, "."); print "command\t" at "\t" n[1] "." n[2]; exit }'
done
{
    ps -A -o pid=,comm= | awk '$2 ~ /^(php-fpm|php-cgi|lsphp)/ { print $1 }' | while read -r pid; do
        [ ! "/proc/$pid/root" -ef / ] || readlink "/proc/$pid/exe"
    done
    printf '%s\n' @PHP@
} | awk '!seen[$0]++' | head -n 60 | while IFS= read -r at; do
    set -- "$at"
    case $at in */apache2/php.ini)
        at=${at%/php.ini}
        set -- "/usr/bin/php$(basename "${at%/apache2}")" -c "$at"
        export PHP_INI_SCAN_DIR=$at/conf.d
        ;;
    esac
    # A page of the CGI program is HTML. The command line sets two limits for itself alone.
    [ ! -x "$1" ] || timeout 10 "$@" -i 2>/dev/null </dev/null |
        sed 's/<\/td><td[^>]*>/ => /g; s/<[^>]*>//g' | awk -F ' => ' -v at="$at" '
        $1 ~ /^PHP Version *$/ && v == "" { split($2, n, "."); v = n[1] "." n[2] }
        $1 ~ /^Server API *$/ { cli = $2 ~ /^Command Line/ }
        $1 ~ /^(memory_limit|post_max_size|upload_max_filesize|max_execution_time|max_input_time|max_input_vars|date\.timezone|session\.gc_maxlifetime)$/ { said[$1] = $3 }
        END { for (k in said) if (v != "" && said[k] != "no value" && !(cli && k ~ /_time$/)) print "php\t" at "\t" v "\t" k "=" said[k] }'
    unset PHP_INI_SCAN_DIR
done
if [ "$panel" = cpanel ]; then
    for list in remotedomains secondarymx; do
        [ ! -f "/etc/$list" ] || awk -v u="$account" -v kind="$list" '
            FNR == NR { split($0, a, /: */); if (a[2] == u) own[a[1]] = 1; next }
            $1 in own { print kind "\t" $1 }' /etc/userdomains "/etc/$list"
    done
fi
echo read
"#;

/// [`SCRIPT`] for an account that lies in `folder`, or where its panel or its login says.
pub(super) fn script(folder: Option<&str>) -> String {
    let set = folder.map(|f| format!("folder={}\n", super::shell_word(f)));
    let script = SCRIPT.replace("@PHP@", PHP_PROGRAMS);
    set.unwrap_or_default() + &script.replace("@AAPANEL@", &super::export::aapanel())
}

/// The panel's name in [`SCRIPT`].
pub(super) fn panel<'a>(method: &Method<'a>) -> &'a str {
    match method {
        Method::Tar => "cpanel",
        Method::Site { .. } => "linux",
        Method::Panel { panel, .. } | Method::PanelStream { panel, .. } => panel,
    }
}

/// The settings of each PHP version, as the first program of that version said them.
fn php_values(lines: &[String]) -> Value {
    let mut by_version = BTreeMap::<&str, (&str, BTreeMap<&str, &str>)>::new();
    for line in lines {
        if let [program, version, setting] = line.split('\t').collect::<Vec<_>>()[..]
            && let Some((key, value)) = setting.split_once('=')
        {
            let said = by_version
                .entry(version)
                .or_insert((program, BTreeMap::new()));
            if said.0 == program {
                said.1.insert(key, value);
            }
        }
    }
    let values = by_version.into_iter().map(|(v, (_, said))| (v, said));
    json!(values.collect::<BTreeMap<_, _>>())
}

/// The answer of [`SCRIPT`]: `programs`, `cron`, `disks`, `caches`, `containers`, `php`, `phpCommands` and
/// `mail`, or null
/// where the source did not say it all. `programs` is null for an account without a user of its own.
pub(super) fn parse(said: &str) -> Value {
    if said.lines().next_back() != Some("read") {
        return Value::Null;
    }
    let of = |kind: &str| -> Vec<String> {
        said.lines()
            .filter_map(|l| l.strip_prefix(kind)?.strip_prefix('\t'))
            .filter(|t| !t.chars().any(|c| c.is_control() && c != '\t'))
            .map(str::to_owned)
            .take(500)
            .collect()
    };
    json!({
        "programs": said.lines().any(|l| l == "owner").then(|| of("program")),
        "cron": of("cron"),
        "disks": of("disk"),
        "caches": of("cache"),
        "containers": of("container"),
        "php": php_values(&of("php")),
        "phpCommands": of("command").iter().filter_map(|l| l.split_once('\t')).collect::<BTreeMap<_, _>>(),
        "mail": mail_route::routes(&of("remotedomains"), &of("secondarymx")),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_source_names_what_no_record_of_the_account_holds() {
        let dir = crate::test_dir::TestDir::new("xpanel-account-facts");
        let user = nix::unistd::User::from_uid(nix::unistd::getuid())
            .unwrap()
            .unwrap()
            .name;
        let file = |name: &str, text: &str| {
            let path = dir.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        file(
            "userdomains",
            &format!("a.example: {user}\nb.example: other\nc.example: {user}\n"),
        );
        file("remotedomains", "a.example\nb.example\nc.example\n");
        file(
            "cron.d/shop",
            &format!(
                "# {user}\nMAILTO=x\n5 4 * * * {user} /bin/work\n@daily {user} /bin/day\n1 1 * * * other /bin/no\n2 2 * * * root sh {}/home/job.sh\n",
                dir.display()
            ),
        );
        // A site that chose the cache server, and one whose framework only names its address.
        file(
            "home/shop/.env",
            "REDIS_HOST=127.0.0.1\nCACHE_STORE=redis\n",
        );
        file("home/blog/.env", "REDIS_HOST=127.0.0.1\nCACHE_STORE=file\n");
        file(
            "home/public_html/wp-config.php",
            "<?php define('WP_REDIS_HOST', 'localhost');\n",
        );
        file(
            "engine",
            &format!(
                "case $1 in ps) echo 1 ;; *) printf '/shop\\t{0}/home/data\\n/other\\t{0}/homes\\n' ;; esac\n",
                dir.display()
            ),
        );
        // The first program that says a version speaks for it; the CGI program answers with a page.
        file(
            "php-cgi",
            "#!/bin/sh\necho '<tr><td class=\"e\">PHP Version </td><td class=\"v\">5.5.38</td></tr>\n<tr><td class=\"e\">max_execution_time</td><td class=\"v\">0</td><td class=\"v\">300</td></tr>'\n",
        );
        file(
            "php",
            "#!/bin/sh\nprintf 'PHP Version => %s\\nServer API => Command Line Interface\\nmax_execution_time => 0 => 0\\nmemory_limit => 257M => 257M\\ndate.timezone => no value => no value\\n' 5.5.1; [ \"$1\" = -i ]\n",
        );
        file(
            "php53",
            "#!/bin/sh\nprintf 'PHP Version => 5.3.29\\nServer API => Command Line Interface\\nmax_input_time => -1 => -1\\nmemory_limit => 1G => 1G\\n'\n",
        );
        file(
            "plain",
            "#!/bin/sh\necho 'PHP 8.3.38 (cgi-fcgi) (built: Dec 16 2026)'; [ \"$1\" = -v ]\n",
        );
        for name in ["php-cgi", "php", "php53", "plain"] {
            let run = std::os::unix::fs::PermissionsExt::from_mode(0o755);
            std::fs::set_permissions(dir.join(name), run).unwrap();
        }
        let etc = format!("{}/", dir.display());
        let script = SCRIPT
            .replace("@PHP@", "/etc/php-cgi /etc/php /etc/php53 /etc/none")
            .replace(
                "in /usr/bin/php /usr/local/bin/php;",
                "in /etc/none /etc/plain;",
            )
            .replace("/etc/", &etc)
            .replace(
                "getent passwd -- \"$account\"",
                &format!("echo :::::{etc}home"),
            )
            .replace("ps -A -o comm=", "echo redis-server")
            .replace("in docker podman", "in engine")
            .replace("\"$engine\"", &format!("bash {etc}engine"))
            .replace("command -v bash", "true");
        let read = |panel: &str| {
            let out = std::process::Command::new("bash")
                .args(["-c", &script, "facts", panel, &user])
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            parse(&String::from_utf8(out.stdout).unwrap())
        };
        let facts = read("cpanel");
        assert_eq!(
            facts["mail"],
            json!({ "a.example": "remote", "c.example": "remote" })
        );
        assert_eq!(
            facts["cron"],
            json!([
                format!("{etc}cron.d/shop: 5 4 * * * {user} /bin/work"),
                format!("{etc}cron.d/shop: @daily {user} /bin/day"),
                format!("{etc}cron.d/shop: 2 2 * * * root sh {etc}home/job.sh"),
            ])
        );
        assert_eq!(facts["containers"], json!(["shop"]));
        assert_eq!(facts["php"]["5.5"], json!({ "max_execution_time": "300" }));
        assert_eq!(facts["php"]["5.3"], json!({ "memory_limit": "1G" }));
        assert_eq!(
            facts["phpCommands"],
            json!({ format!("{etc}plain"): "8.3" })
        );
        let mut caches: Vec<&str> = facts["caches"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        caches.sort_unstable();
        assert_eq!(caches, ["public_html/wp-config.php", "shop/.env"]);
        // This test runs under the account it asks for.
        assert!(!facts["programs"].as_array().unwrap().is_empty());
        assert_eq!(read("linux")["mail"], json!({}));
        // A folder that is no user's home: the tasks that name it, whoever runs them.
        file("srv/it's/app/x", "");
        let folder = dir.join("srv/it's").display().to_string();
        file(
            "cron.d/site",
            &format!("5 5 * * * root cd {folder}/app && ./work\n"),
        );
        let out = std::process::Command::new("bash")
            .args(["-c", &super::script(Some(&folder)).replace("/etc/", &etc)])
            .args(["facts", "linux", "shop.example"])
            .output()
            .unwrap();
        let facts = parse(&String::from_utf8(out.stdout).unwrap());
        // Whose programs they are its user does not say.
        assert!(facts["programs"].is_null());
        assert_eq!(
            facts["cron"],
            json!([format!(
                "{etc}cron.d/site: 5 5 * * * root cd {folder}/app && ./work"
            )])
        );
        assert_eq!(parse("program\tnode\n"), Value::Null);
        // The sites of aaPanel share one user.
        assert!(parse("disk\t/srv/x\nread\n")["programs"].is_null());
        let script = super::script(None);
        assert!(
            !script.contains("PANEL@") && !script.contains("@PHP") && !script.contains("@NAMED")
        );
    }
}
