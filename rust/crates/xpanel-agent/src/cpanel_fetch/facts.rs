//! What the source server says of an account that no record or backup of a panel holds: the
//! programs that run under it, its folders on other disks, its lines in the system's own cron
//! files, its PHP programs with their extensions, what each gives a site that sets nothing itself and which
//! encoded files they run, the character set and the SQL mode of its database server and, on cPanel, whose mail
//! the server passes on.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use base64::Engine;
use serde_json::{Value, json};
use xpanel_core::{ErrorCode, Result};

use super::Method;
use crate::cpanel_import::{beside, mail_route, php_directives::ZEND_GUARD, source_php};
use crate::error::xpanel_err;
use crate::executor::CommandResult;

/// The longest answer of [`SCRIPT`] that is read: the 24 MiB of web server files that it sends at
/// most, in base64, and as much again for the rest.
pub(super) const MAX_ANSWER: usize = 64 * 1024 * 1024;

/// The last line of the answer of [`SCRIPT`].
const END: &str = "read";

/// What the source printed of an account.
pub struct Said {
    /// Its PHP files, for [`source_php::server_versions`]; empty where the panel has none of them.
    pub php: String,
    /// The answer of [`SCRIPT`].
    pub facts: String,
}

/// The answer of [`SCRIPT`], where the source gave it to the end.
pub(super) fn whole(said: CommandResult) -> Result<String> {
    if said.ok && said.stdout.lines().next_back() == Some(END) {
        return Ok(said.stdout);
    }
    let last = said.stderr.lines().map(str::trim).rfind(|l| !l.is_empty());
    let why = last.unwrap_or("no reason given");
    let why: String = why.chars().filter(|c| !c.is_control()).take(300).collect();
    Err(super::unreached(&said.stderr).unwrap_or_else(|| {
        xpanel_err(
            ErrorCode::PreconditionFailed,
            format!("the old server ended its answer about the account early, and nothing was copied; fetch the account again ({why})"),
        )
    }))
}

/// Keeps what the source `said` for [`kept`].
pub(super) fn keep(state_root: &Path, id: &str, said: &Said) -> Result<()> {
    let facts =
        json!({ "php": source_php::server_versions(&said.php), "facts": parse(&said.facts) });
    beside::keep(state_root, id, beside::FACTS, &facts)
}

/// What the source of import `id` said: `php`, its [`source_php::server_versions`], and `facts`, as
/// [`parse`] has them. Null for an archive that did not come from its server by SSH.
pub(crate) fn kept(state_root: &Path, id: &str) -> Result<Value> {
    let unread =
        "what the source server said of the account could not be read; fetch the account again";
    Ok(beside::kept(state_root, id, beside::FACTS, unread)?.unwrap_or(Value::Null))
}

/// Where the packages of a system and of each panel put the PHP that serves sites; the running ones
/// come first. A module of Apache serves with the settings beside it or, on Red Hat, with those of
/// the command line.
const PHP_PROGRAMS: &str = "/opt/cpanel/ea-php*/root/usr/bin/php-cgi /opt/plesk/php/*/sbin/php-fpm \
/opt/alt/php*/usr/bin/php-cgi /usr/local/php*/sbin/php-fpm* /www/server/php/*/sbin/php-fpm /usr/local/lsws/lsphp*/bin/lsphp \
/opt/remi/php*/root/usr/sbin/php-fpm /usr/sbin/php-fpm* /etc/php/*/apache2/php.ini /usr/bin/php";

/// Prints `phtml TAB yes` where the settings of a web server give files that end in `.phtml` to PHP,
/// else `phtml TAB no`: a section that names the ending and hands its files on, or a handler line.
pub(crate) const PHTML: &str = r#"
printf 'phtml\t%s\n' "$(timeout 60 find -L /etc/apache2 /etc/httpd /etc/nginx /usr/local/apache/conf \
    /usr/local/nginx/conf /usr/local/lsws/conf /www/server/apache/conf /www/server/nginx/conf \
    /www/server/panel/vhost /usr/local/directadmin/data/users -maxdepth 6 \
    \( -name '*-available' -o -name original \) -prune -o -type f -name '*.conf' -size -4096k -print0 2>/dev/null |
    xargs -0 -r cat 2>/dev/null | awk '
    { line = tolower($0) }
    line ~ /^[ \t]*(<files|location )/ { names = line ~ /phtml|ph\((\?:)?([^|)]*\|)*tml/; depth = 0 }
    names && line ~ /^[ \t]*(sethandler .*(php|fcgi|fastcgi)|fastcgi_pass |include .*php)/ { ran = 1 }
    line ~ /^[ \t]*add(handler|type)[ \t].*php.*phtml/ || line ~ /^[ \t]*add[ \t]+[^ \t]+[ \t]+phtml/ { ran = 1 }
    { depth += gsub(/{/, "") - gsub(/}/, "") }
    line ~ /^[ \t]*<\/files/ || (line ~ /}/ && depth <= 0) { names = 0 }
    END { print ran ? "yes" : "no" }')"
"#;

/// Whether the answer of [`PHTML`] in `said` has `.phtml` files run; None where it has no answer.
pub(crate) fn runs_phtml(said: &str) -> Option<bool> {
    said.lines()
        .find_map(|l| l.strip_prefix("phtml\t"))
        .map(|answer| answer == "yes")
}

/// The function `trusted`, which tells whether root alone can change a program.
const TRUSTED: &str = include_str!("trusted.sh");

/// Prints one fact a line, `<kind> TAB <text>`, and `read` at the end. Arguments: the panel and
/// the account's name there. `folder`, where [`script`] sets it, is where the account lies. PHP and
/// the database server's program start only where root alone can change them, and as a user without
/// rights over the server.
const SCRIPT: &str = r#"
set -u
export PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin LC_ALL=C
panel=$1 account=$2 owner=$2 home=${folder:-} within=
# PHP also takes settings from the folder it is started in.
cd /
@TRUSTED@
# Whether program $1 is there and may be started. One that may not is named.
starts() {
    [ -x "$1" ] || return
    ! trusted "$1" || return 0
    printf 'unstarted\t%s\n' "${1//[[:cntrl:]]/?}"
    return 1
}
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
if ! home=$(readlink -f -- "$home") || [ ! -d "$home" ]; then
    # A subscription of Plesk without a site has no folder, and no file or program to ask about.
    [ "$panel" != plesk ] || { echo read; exit; }
    echo "the folder of $account is not there" >&2
    exit 1
fi
# These name an account by its domain; its files belong to a user with another name.
case $panel in plesk|cyberpanel) owner=$(stat -c %U -- "$home") ;; esac
as=$(stat -c %U -- "$home")
case $as in root|UNKNOWN) as=nobody ;; esac
unprivileged() { runuser -u "$as" -- timeout 10 "$@" </dev/null; }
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
    timeout 120 find "$home" -maxdepth 6 -type f -size -512k \( -name .env -o -name wp-config.php \
        -o -name object-cache.php -o -name env.php -o -name settings.php -o -name configuration.php \) \
        -print 2>/dev/null | while IFS= read -r f; do
        case $f in
            */.env) chosen='^[A-Z_]+=["'"'"']?(redis|memcached)["'"'"']?[[:space:]]*$' ;;
            *) chosen='redis|memcache' ;;
        esac
        ! grep -qiE "$chosen" "$f" || printf 'cache\t%s\n' "${f#"$home"/}"
    done
    [ "${PIPESTATUS[0]}" != 124 ] || printf 'left\t%s\n' "$home (.env, wp-config.php)"
fi
for engine in docker podman; do
    command -v "$engine" >/dev/null || continue
    timeout 20 "$engine" ps -aq 2>/dev/null | xargs -r timeout 20 "$engine" inspect \
        -f '{{.Name}}{{range .Mounts}}{{"\t"}}{{.Source}}{{end}}' 2>/dev/null |
        awk -F '\t' -v h="$home/" '{ for (i = 2; i <= NF; i++) if (index($i "/", h) == 1) { sub("^/", "", $1); print "container\t" $1; next } }'
done
# The version behind each plain name of PHP, which a task runs.
for at in /usr/bin/php /usr/local/bin/php; do
    ! starts "$at" || unprivileged "$at" -v 2>/dev/null |
        awk -v at="$at" '$1 == "PHP" { split($2, n, "."); print "command\t" at "\t" n[1] "." n[2]; exit }'
done
# The character set and the SQL mode of a connection that names none: the database server's own program says them
# without a sign-in.
ps -A -o pid=,user=,comm= | awk '$3 ~ /^(mysqld|mariadbd)$/ { print $1, $2 }' | while read -r pid by; do
    [ "/proc/$pid/root" -ef / ] || continue
    at=$(readlink "/proc/$pid/exe") at=${at%" (deleted)"}
    case $by in
    mysql|mariadb) ;;
    root) by=nobody ;;
    *) printf 'unstarted\t%s\n' "${at//[[:cntrl:]]/?}"; continue ;;
    esac
    starts "$at" || continue
    set --
    while IFS= read -r -d '' word; do
        case $word in --defaults-*|--character[-_]set[-_]server=*|--sql[-_]mode=*) set -- "$@" "$word" ;; esac
    done <"/proc/$pid/cmdline"
    runuser -u "$by" -- timeout 20 "$at" "$@" --help --verbose 2>/dev/null </dev/null |
        awk '$1 == "character-set-server" { print "charset\t" $2 } $1 == "sql-mode" { print "sqlmode\t" $2 }'
done
# The files that Zend Guard encoded. Many of them are older than the loader beside them, which refuses them.
zend=$(timeout 120 find "$home" -type f \( -iname '*.php' -o -iname '*.phtml' -o -iname '*.inc' \) -size -65536k \
    -print0 2>/dev/null | xargs -0 -r awk 'FNR == 1 && /^<\?php @Zend;/ { print FILENAME } { nextfile }' 2>/dev/null
    [ "${PIPESTATUS[0]}" != 124 ]) || zend=
# Whether the PHP beside the program $1 has that loader and refuses each file. It only compiles one.
refuses() {
    cli=${1%/*}/../bin/php${1##*[a-z-]}
    [ -x "$cli" ] || cli=${1%/*}/../bin/php
    shift
    starts "$cli" && unprivileged "$cli" "$@" -m 2>/dev/null | grep -qE '^Zend (Guard Loader|Optimizer)' || return
    while IFS= read -r f; do
        [ "$SECONDS" -lt 300 ] || return
        unprivileged "$cli" "$@" -l "$f" 2>&1 | grep -qE 'Fatal error: .*ncoded file' || return
    done <<<"$zend"
}
{
    ps -A -o pid=,comm= | awk '$2 ~ /^(php-fpm|php-cgi|lsphp)/ { print $1 }' | while read -r pid; do
        [ ! "/proc/$pid/root" -ef / ] || readlink "/proc/$pid/exe" | sed 's/ (deleted)$//'
    done
    printf '%s\n' @PHP@
} | awk '!seen[$0]++' | while IFS= read -r at; do
    unset PHP_INI_SCAN_DIR
    set -- "$at"
    case $at in */apache2/php.ini)
        at=${at%/php.ini}
        set -- "/usr/bin/php$(basename "${at%/apache2}")" -c "$at"
        export PHP_INI_SCAN_DIR=$at/conf.d
        ;;
    esac
    starts "$1" || continue
    # A page of the CGI program is HTML. The command line sets two limits for itself alone.
    unprivileged "$@" -i 2>/dev/null |
        sed 's/<\/td><td[^>]*>/ => /g; s/<[^>]*>//g' | awk -F ' => ' -v at="$at" '
        $1 ~ /^PHP Version *$/ && v == "" { split($2, n, "."); v = n[1] "." n[2] }
        $1 ~ /^Server API *$/ { cli = $2 ~ /^Command Line/ }
        $1 ~ /^(memory_limit|post_max_size|upload_max_filesize|max_execution_time|max_input_time|max_input_vars|date\.timezone|session\.gc_maxlifetime|short_open_tag|allow_url_fopen|file_uploads|error_reporting|disable_functions|disable_classes)$/ { said[$1] = $3 }
        # Before PHP 5.6 a page went out without a character set unless its program named one.
        $1 == "default_charset" { said[$1] = $3 == "no value" ? "" : $3 }
        /Zend.+(Guard.+Loader|Optimizer).+v[0-9]/ { loader["Zend Guard"] }
        /ionCube.+Loader.+v[0-9]/ { loader["ionCube"] }
        /SourceGuardian.+v?[0-9]/ { loader["SourceGuardian"] }
        END { for (k in loader) print "loader\t" k "\t" at
             for (k in said) if (v != "" && said[k] != "no value" && !(cli && k ~ /_time$/)) print "php\t" at "\t" v "\t" k "=" said[k] }'
    unprivileged "$@" -m 2>/dev/null | awk -v at="$at" '
        /^[A-Za-z][A-Za-z0-9_]*$/ { names = names " " tolower($0) }
        END { if (names != "") print "modules\t" at "\t" substr(names, 2) }'
    [ -z "$zend" ] || ! refuses "$@" || printf 'refuses\t%s\n' "$at"
done
if [ "$panel" = cpanel ]; then
    for list in remotedomains secondarymx; do
        [ ! -f "/etc/$list" ] || awk -v u="$account" -v kind="$list" '
            FNR == NR { split($0, a, /: */); if (a[2] == u) own[a[1]] = 1; next }
            $1 in own { print kind "\t" $1 }' /etc/userdomains "/etc/$list"
    done
    # The administrator's own lines for the sites of the account. WP Toolkit writes the same ones for
    # every site.
    room=$((24 << 20))
    find @WEB@ -type f -path "*/$account/*.conf" ! -name '*wp-toolkit.conf' -printf '%p\t%s\n' 2>/dev/null |
        sort | while IFS=$'\t' read -r f size; do
        if [ "$size" -gt $((1 << 20)) ] || [ "$size" -gt "$room" ]; then
            printf 'left\t%s\n' "$f"
            continue
        fi
        room=$((room - size))
        printf 'web\t%s\t%s\n' "$f" "$(base64 -w0 -- "$f")"
    done
    # Every user of the databases with the account's prefix, one made beside cPanel too: that one is
    # in no record of the account, and not in its backup. What each may do is asked at every address it
    # has, since a right over the whole server may belong to another one.
    ask() { timeout 60 mysql -NBr "$@" 2>/dev/null; }
    users="FROM mysql.user u JOIN mysql.db d ON d.User = u.User"
    granted="WHERE u.User <> '' AND SUBSTRING_INDEX(REPLACE(d.Db, CHAR(92), ''), '_', 1) IN ('$account', LEFT('$account', 8))"
    if command -v mysql >/dev/null; then
        ask -e "SELECT DISTINCT 'dbuser', u.User, u.Host, u.plugin, u.authentication_string $users AND d.Host = u.Host $granted" </dev/null ||
            printf 'left\tmysql.user\n'
        ask -e "SELECT DISTINCT CONCAT('SHOW GRANTS FOR ', QUOTE(u.User), '@', QUOTE(u.Host), ';') $users $granted" </dev/null |
            ask --force | sed 's/^/grant\t/'
        printf 'host\t%s\n' "$(hostname -f 2>/dev/null || hostname)"
        printf 'address\t%s\n' $(hostname -I 2>/dev/null)
    fi
fi
@PHTML@
echo read
"#;

/// [`SCRIPT`] for an account that lies in `folder`, or where its panel or its login says.
pub(crate) fn script(folder: Option<&str>) -> String {
    let set = folder.map(|f| format!("folder={}\n", super::shell_word(f)));
    let web = format!("{} {}", super::WEB_USERDATA_DIR, super::NGINX_USER_DIR);
    let script = SCRIPT
        .replace("@TRUSTED@", TRUSTED)
        .replace("@PHP@", PHP_PROGRAMS)
        .replace("@WEB@", &web)
        .replace("@PHTML@", PHTML);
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

/// The extensions of each PHP version, as the first program of that version that names them has them.
fn php_modules(lines: &[String], modules: &[String]) -> Value {
    let versions: BTreeMap<&str, &str> = lines
        .iter()
        .filter_map(|l| {
            let (program, said) = l.split_once('\t')?;
            Some((program, said.split_once('\t')?.0))
        })
        .collect();
    let mut by_version = BTreeMap::<&str, Vec<&str>>::new();
    for (program, names) in modules.iter().filter_map(|l| l.split_once('\t')) {
        if let Some(version) = versions.get(program) {
            by_version
                .entry(version)
                .or_insert_with(|| names.split(' ').collect());
        }
    }
    json!(by_version)
}

/// The settings of each PHP version, as the first program of that version said them. CloudLinux's
/// own packages have settings apart from those of cPanel, so theirs are under `alt-<version>`.
fn php_values(lines: &[String]) -> Value {
    let mut by_version = BTreeMap::<String, (&str, BTreeMap<&str, &str>)>::new();
    for line in lines {
        if let [program, version, setting] = line.split('\t').collect::<Vec<_>>()[..]
            && let Some((key, value)) = setting.split_once('=')
        {
            let alt = if program.starts_with("/opt/alt/") {
                "alt-"
            } else {
                ""
            };
            let said = by_version
                .entry(format!("{alt}{version}"))
                .or_insert((program, BTreeMap::new()));
            if said.0 == program {
                said.1.insert(key, value);
            }
        }
    }
    let values = by_version.into_iter().map(|(v, (_, said))| (v, said));
    json!(values.collect::<BTreeMap<_, _>>())
}

/// The administrator's web server files, each with its text.
fn web_files(lines: &[String]) -> Value {
    let one = |line: &String| {
        let (path, text) = line.split_once('\t')?;
        let text = base64::engine::general_purpose::STANDARD
            .decode(text)
            .ok()?;
        Some(json!({ "path": path, "text": String::from_utf8_lossy(&text) }))
    };
    lines.iter().filter_map(one).collect()
}

/// `own` are the name and the addresses of the server itself, which a user's address may be.
fn database_users(users: &[String], grants: &[String], own: &[String]) -> Value {
    let mut auth = json!({});
    for line in users {
        if let [user, host, plugin, hash] = line.split('\t').collect::<Vec<_>>()[..] {
            auth[user][host] = json!({ "auth_plugin": plugin, "pass_hash": hash });
        }
    }
    let own: Vec<&String> = own.iter().filter(|word| !word.is_empty()).collect();
    json!({ "grants": grants.join("\n"), "auth": auth, "own": own })
}

/// The encoders with a loader in a PHP program of the server, without Zend Guard where each such
/// program refuses the account's files.
fn loaders(found: &[String], refusing: &[String]) -> BTreeSet<String> {
    found
        .iter()
        .filter_map(|l| l.split_once('\t'))
        .filter(|(name, at)| *name != ZEND_GUARD || !refusing.iter().any(|r| r == at))
        .map(|(name, _)| name.to_owned())
        .collect()
}

/// The answer of [`SCRIPT`]: `programs`, `cron`, `disks`, `caches`, `containers`, `php`, `phpModules`,
/// `loaders`, `phpCommands`, `databaseCharset`, `databaseMode`, `unstarted` (the programs that were
/// not asked), `left` (the settings that were not read), `mail`, `webFiles` and
/// `databaseUsers` (their grants and, as cPanel's own `mysql.sql-auth.json` has them, stored
/// passwords), or null where the source did not say it all. `loaders` is null where no PHP program answered. `programs` is null for an account
/// without a user of its own.
pub(crate) fn parse(said: &str) -> Value {
    if said.lines().next_back() != Some(END) {
        return Value::Null;
    }
    let of = |kind: &str| -> Vec<String> {
        said.lines()
            .filter_map(|l| l.strip_prefix(kind)?.strip_prefix('\t'))
            .filter(|t| !t.chars().any(|c| c.is_control() && c != '\t'))
            .map(str::to_owned)
            .collect()
    };
    json!({
        "programs": said.lines().any(|l| l == "owner").then(|| of("program")),
        "cron": of("cron"),
        "disks": of("disk"),
        "caches": of("cache"),
        "containers": of("container"),
        "php": php_values(&of("php")),
        "phpModules": php_modules(&of("php"), &of("modules")),
        "databaseCharset": of("charset").first(),
        "databaseMode": of("sqlmode").first(),
        "unstarted": of("unstarted").into_iter().collect::<BTreeSet<_>>(),
        "loaders": (!of("php").is_empty()).then(|| loaders(&of("loader"), &of("refuses"))),
        "phpCommands": of("command").iter().filter_map(|l| l.split_once('\t')).collect::<BTreeMap<_, _>>(),
        "phtml": runs_phtml(said),
        "left": of("left"),
        "mail": mail_route::routes(&of("remotedomains"), &of("secondarymx")),
        "webFiles": web_files(&of("web")),
        "databaseUsers": database_users(&of("dbuser"), &of("grant"), &[of("host"), of("address")].concat()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_settings_of_the_web_server_say_whether_phtml_files_ran() {
        let dir = crate::test_dir::TestDir::new("xpanel-phtml-facts");
        let ran = |name: &str, text: &str| {
            let path = dir.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, text).unwrap();
            let script = PHTML
                .replace("/etc/", &format!("{}/etc/", dir.display()))
                .replace("/www/", "/nowhere/")
                .replace("/usr/local/", "/nowhere/");
            let out = std::process::Command::new("bash")
                .args(["-c", &script])
                .output()
                .unwrap();
            std::fs::remove_file(&path).unwrap();
            runs_phtml(&String::from_utf8(out.stdout).unwrap()).unwrap()
        };
        let site = "etc/apache2/sites-enabled/a.conf";
        for text in [
            "<FilesMatch \"\\.(phtml|php[0-9]*)$\">\n  SetHandler application/x-httpd-ea-php82\n</FilesMatch>\n",
            "<FilesMatch \".+\\.ph(?:ar|p|tml)$\">\n  SetHandler application/x-httpd-php\n</FilesMatch>\n",
            "AddType application/x-httpd-php .php .phtml\n",
            "location ~ \\.(php|phtml)$ {\n  if (!-f $request_filename) {\n    return 404;\n  }\n  fastcgi_pass unix:/a.sock;\n}\n",
            "scripthandler {\n  add                     lsapi:bob phtml\n}\n",
        ] {
            assert!(ran(site, text), "{text}");
        }
        for text in [
            "<FilesMatch \\.php$>\n  SetHandler \"proxy:unix:/tmp/a.sock|fcgi://localhost\"\n</FilesMatch>\n",
            "<FilesMatch \"\\.(cgi|shtml|phtml|php)$\">\n  SSLOptions +StdEnvVars\n</FilesMatch>\n<Files a.php>\n  SetHandler x-php\n</Files>\n",
            "# AddType application/x-httpd-php .phtml\nAddType application/x-httpd-php .php\n",
            "location ~ \\.(php|shtml)$ {\n  fastcgi_pass unix:/a.sock;\n}\nlocation ~ \\.phtml$ {\n  deny all;\n}\n",
        ] {
            assert!(!ran(site, text), "{text}");
        }
        assert!(!ran(
            "etc/apache2/mods-available/a.conf",
            "AddType application/x-httpd-php .phtml\n"
        ));
        assert_eq!(runs_phtml("read\n"), None);
    }

    #[test]
    fn an_answer_that_ends_early_ends_the_fetch() {
        let said = |ok: bool, stdout: &str, stderr: &str| {
            whole(CommandResult {
                ok,
                code: i32::from(!ok),
                stdout: stdout.to_owned(),
                stderr: stderr.to_owned(),
            })
        };
        assert_eq!(said(true, "owner\nread\n", "").unwrap(), "owner\nread\n");
        for (ok, stdout) in [(true, "owner\n"), (true, ""), (false, "owner\nread\n")] {
            let e = said(ok, stdout, "Welcome\nout of memory\n").unwrap_err();
            assert!(
                e.message
                    .contains("fetch the account again (out of memory)"),
                "{}",
                e.message
            );
        }
    }

    #[test]
    fn a_program_that_another_user_than_root_can_change_or_runs_is_named_and_not_started() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = crate::test_dir::TestDir::new("xpanel-account-programs");
        let at = |name: &str| dir.join(name).display().to_string();
        std::fs::write(at("php"), format!("#!/bin/sh\n: >{}\n", at("started"))).unwrap();
        std::fs::set_permissions(at("php"), std::fs::Permissions::from_mode(0o755)).unwrap();
        // Two database servers: a program that lies here, and one that an ordinary user runs.
        // `cp` writes it: a file this process holds open for writing would not start (ETXTBSY)
        // where another test starts a program at that moment.
        let copied = std::process::Command::new("cp")
            .args(["/bin/bash", &at("mysqld")])
            .status();
        assert!(copied.unwrap().success());
        let mut server = std::process::Command::new(at("mysqld"))
            .args(["-c", "read -r word"])
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let running = format!(
            "{} mysql mysqld\n{} bob mysqld",
            server.id(),
            std::process::id()
        );
        let script = super::script(Some(&at("")))
            .replace(PHP_PROGRAMS, &at("php"))
            .replace(
                "in /usr/bin/php /usr/local/bin/php;",
                &format!("in {};", at("php")),
            )
            .replace("runuser -u \"$as\" --", "env")
            .replace("ps -A -o pid=,user=,comm=", &format!("echo '{running}'"));
        let out = std::process::Command::new("bash")
            .args(["-c", &script, "facts", "linux", "shop.example"])
            .output()
            .unwrap();
        server.kill().unwrap();
        server.wait().unwrap();
        let facts = parse(&String::from_utf8(out.stdout).unwrap());
        let own = std::env::current_exe().unwrap().display().to_string();
        let mut named = [at("mysqld"), at("php"), own];
        named.sort();
        assert_eq!(facts["unstarted"], json!(named));
        assert!(!dir.join("started").exists());
        let trusts = |program: &str| {
            let asked = format!("{TRUSTED}\ntrusted \"$(command -v \"$1\")\"");
            let mut bash = std::process::Command::new("bash");
            let ran = bash.args(["-c", &asked, "trusted", program]).status();
            ran.unwrap().success()
        };
        assert!(trusts("bash") && !trusts(&at("php")) && !trusts("no-such-program"));
    }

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
            &format!("userdata/std/2_4/{user}/a.example/own.conf"),
            "Header set X-Shop \"a b\"\n",
        );
        file(
            &format!("userdata/std/2_4/{user}/a.example/wp-toolkit.conf"),
            "x",
        );
        file("userdata/std/2_4/other/a.example/own.conf", "x");
        let long = format!("userdata/std/2_4/{user}/a.example/long.conf");
        file(&long, &"#".repeat((1 << 20) + 1));
        file(
            "mysql",
            r#"#!/bin/sh
case "$*" in
*"'dbuser'"*) printf 'dbuser\treport\tlocalhost\tmysql_native_password\t*AB\n' ;;
*'SHOW GRANTS'*) echo 'SHOW GRANTS FOR report;' ;;
*) sed 's/SHOW GRANTS/GRANT SELECT ON bob_shop.*/' ;;
esac
"#,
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
            "#!/bin/sh\n[ \"$1\" != -m ] || { printf '[PHP Modules]\\nCore\\nmcrypt\\nPDO_DBLIB\\nZend OPcache\\n'; exit; }\nprintf 'PHP Version => 5.3.29\\nServer API => Command Line Interface\\nmax_input_time => -1 => -1\\nmemory_limit => 1G => 1G\\n'\n",
        );
        file(
            "plain",
            "#!/bin/sh\necho 'PHP 8.3.38 (cgi-fcgi) (built: Dec 16 2026)'; [ \"$1\" = -v ]\n",
        );
        // The loader of a server and an older file that it refuses.
        file(
            "old/sbin/php-fpm",
            "#!/bin/sh\nprintf 'PHP Version => 5.4.45\\nmemory_limit => 128M => 128M\\n    with Zend Guard Loader v3.3, Copyright\\n    with the ionCube PHP Loader v4.7.5, Copyright\\n'\n",
        );
        let refusal = "#!/bin/sh\n[ \"$1\" = -m ] && echo 'Zend Guard Loader' || echo 'PHP Fatal error:  Incompatible file format:  The encoded file has format major ID 1, whereas the Loader expects 5'\n";
        file("old/bin/php", refusal);
        file("home/public_html/old/a.php", "<?php @Zend;\n3074;\n");
        for name in [
            "php-cgi",
            "php",
            "php53",
            "plain",
            "mysql",
            "old/sbin/php-fpm",
            "old/bin/php",
        ] {
            let run = std::os::unix::fs::PermissionsExt::from_mode(0o755);
            std::fs::set_permissions(dir.join(name), run).unwrap();
        }
        let etc = format!("{}/", dir.display());
        let script = SCRIPT
            .replace("@TRUSTED@", "trusted() { true; }")
            .replace(
                "@PHP@",
                "/etc/php-cgi /etc/php /etc/php53 /etc/old/sbin/php-fpm /etc/none",
            )
            .replace("runuser -u \"$as\" --", "env")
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
            .replace("command -v bash", "true")
            .replace("command -v mysql", "true")
            .replace("60 mysql ", &format!("60 {etc}mysql "))
            .replace("hostname -f", "echo old.example")
            .replace("hostname -I", "echo 192.0.2.5 192.0.2.6")
            .replace("@WEB@", &format!("{etc}userdata"))
            .replace("@PHTML@", "");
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
        assert_eq!(
            facts["webFiles"],
            json!([{ "path": format!("{etc}userdata/std/2_4/{user}/a.example/own.conf"), "text": "Header set X-Shop \"a b\"\n" }])
        );
        assert_eq!(facts["left"], json!([format!("{etc}{long}")]));
        assert_eq!(
            facts["databaseUsers"],
            json!({
                "own": ["old.example", "192.0.2.5", "192.0.2.6"],
                "grants": "GRANT SELECT ON bob_shop.* FOR report;",
                "auth": { "report": { "localhost": { "auth_plugin": "mysql_native_password", "pass_hash": "*AB" } } },
            })
        );
        assert_eq!(facts["containers"], json!(["shop"]));
        assert_eq!(facts["php"]["5.5"], json!({ "max_execution_time": "300" }));
        assert_eq!(facts["php"]["5.3"], json!({ "memory_limit": "1G" }));
        assert_eq!(
            facts["phpModules"],
            json!({ "5.3": ["core", "mcrypt", "pdo_dblib"] })
        );
        assert_eq!(facts["loaders"], json!(["ionCube"]));
        file(
            "old/bin/php",
            &refusal.replace("PHP Fatal error", "No syntax errors, not"),
        );
        assert_eq!(read("cpanel")["loaders"], json!(["Zend Guard", "ionCube"]));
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
        // A folder that is gone ends the answer with its reason.
        let out = std::process::Command::new("bash")
            .args(["-c", &super::script(Some("/srv/no-such-folder"))])
            .args(["facts", "linux", "shop.example"])
            .output()
            .unwrap();
        assert!(!out.status.success());
        assert!(String::from_utf8_lossy(&out.stderr).contains("shop.example is not there"));
        // Each domain whose mail another server keeps counts, however many there are.
        let many: String = (0..3000)
            .map(|n| format!("remotedomains\ts{n}.example\n"))
            .collect();
        let many = parse(&format!("{many}read\n"));
        assert_eq!(many["mail"].as_object().unwrap().len(), 3000);
        // CloudLinux's own packages have settings of their own.
        let two = parse(
            "php\t/opt/cpanel/ea-php74/x\t7.4\tmemory_limit=1M\nphp\t/opt/alt/php74/x\t7.4\tmemory_limit=2M\nread\n",
        );
        assert_eq!(
            two["php"],
            json!({ "7.4": { "memory_limit": "1M" }, "alt-7.4": { "memory_limit": "2M" } })
        );
        // A server without an SQL mode says so.
        assert_eq!(parse("sqlmode\t\nread\n")["databaseMode"], "");
        assert!(parse("read\n")["databaseMode"].is_null());
        // The sites of aaPanel share one user.
        assert!(parse("disk\t/srv/x\nread\n")["programs"].is_null());
        let script = super::script(None);
        assert!(
            !script.contains("PANEL@") && !script.contains("@PHP") && !script.contains("@NAMED")
        );
    }
}
