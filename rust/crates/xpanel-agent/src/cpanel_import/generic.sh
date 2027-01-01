# What the services of a server without a panel say of its sites, from the settings each one runs
# with: one fact a line, its kind first, TAB between the words, and `end TAB ok` last. Nothing is
# written. Arguments: `list`, or `whole` to add the stored password hashes and the crontabs that
# travel with an account; and the folder the server's files lie below, empty for the server itself.
main() {
set -uo pipefail -f
export LC_ALL=C PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin
part=$1 under=${2:-}
row() { local IFS=$'\t'; printf '%s\n' "${*//[$'\r\n']/?}"; }
real() { local at; at=$(readlink -f -- "$under$1") && printf '%s\n' "/${at#"$under"/}"; }
# The processes named like $1 that root runs on this server itself, without the ones each of them
# started: `<pid> <command line>`.
masters() {
    local pid parent name line of=' '
    ps -U root -o pid=,ppid=,comm=,args= | while read -r pid parent name line; do
        case $name in $1) ;; *) continue ;; esac
        case $of in *" $parent "*) ;; *) ! here "$pid" || printf '%s %s\n' "$pid" "$line" ;; esac
        of+="$pid "
    done
}
# Whether process $1 lies in no container.
here() { [ "/proc/$1/root" -ef / ]; }
# Keeps in `at` the program of process $1, or the installed one named $2. One that others than root
# can change is named and not started.
program() {
    at=$(readlink "/proc/$1/exe") at=${at%" (deleted)"}
    [ -x "$at" ] || at=$(command -v "$2") || return
    trusted "$at" || { row other "$at, which others than root can change"; return 1; }
}
# Keeps in `options` the options $1 names, each with its value, of a command line. Before version
# 4.4 bash calls an empty list unset, so each use of one asks first.
kept() {
    local flags=" $1 "
    shift
    options=()
    while [ $# -gt 1 ]; do
        case $flags in *" $1 "*) options+=("$1" "$2"); shift ;; esac
        shift
    done
}
lines() { awk -v kind="$1" '{ print kind "\t" $0 }' "${@:2}"; }

nginx_sites() {
    local text
    text=$("$1" -T ${options[@]+"${options[@]}"} 2>/dev/null) || { row failed nginx; return; }
    row server nginx
    printf '%s\n' "$text" | lines line
}
apache_sites() {
    local said file at=$1
    # Debian's program takes its settings from the environment that this script of it makes.
    if [ "${at##*/}" = apache2 ]; then at=$(command -v apache2ctl || printf '%s\n' "$at"); fi
    said=$("$at" -t -D DUMP_INCLUDES -D DUMP_RUN_CFG ${options[@]+"${options[@]}"} 2>/dev/null) || { row failed Apache; return; }
    row server apache
    printf '%s\n' "$said" | grep -E '^(ServerRoot|Define): ' | lines run
    while read -r file; do
        row line "# configuration file $file:"
        lines line "$under$file"
    done < <(printf '%s\n' "$said" | sed -n 's/^ *([^)]*) \//\//p')
    if "$at" -M ${options[@]+"${options[@]}"} 2>/dev/null | grep '^ *php[0-9]*_module' >/dev/null; then
        row module "$(runuser -u nobody -- php -nr 'echo PHP_MAJOR_VERSION, ".", PHP_MINOR_VERSION;' 2>/dev/null)"
    fi
}
web() {
    local found= pid line at
    while read -r pid line; do
        found=yes
        kept '-c -p' $line
        ! program "$pid" nginx || nginx_sites "$at"
    done < <(masters nginx)
    while read -r pid line; do
        found=yes
        kept '-f -d -D' $line
        ! program "$pid" httpd || apache_sites "$at"
    done < <(masters '@(httpd|apache2)')
    [ -z "$found" ] || return 0
    # None runs: the settings each would start with.
    options=()
    ! command -v nginx >/dev/null || nginx_sites nginx
    for name in apache2 httpd; do
        ! command -v "$name" >/dev/null || apache_sites "$(command -v "$name")"
    done
}
shopt -s extglob
settings=$(web)
printf '%s\n' "$settings"
# Services that hold sites or databases this script does not read.
ps -A -o pid=,comm= | while read -r pid name; do
    case $name in
    caddy|lighttpd|openlitespeed|lshttpd|litespeed) row other "$name" ;;
    nginx|httpd|apache2|mysqld|mariadbd|postgres) here "$pid" || row other "$name in a container" ;;
    esac
done | sort -u
# The settings in file $1 of the PHP-FPM program $2 and in the files it includes. The program can
# print them itself, but it writes them to its log as well.
pools() {
    local line file
    [ -f "$under$1" ] || return 0
    while IFS= read -r line; do
        case $line in
        \[*\]) pool=${line//[][]/} ;;
        'include = '*)
            file=${line#* = }
            case $file in /*) ;; *) file=${2%/*/*}/$file ;; esac
            while IFS= read -r file; do pools "${file#"$under"}" "$2"; done < <(compgen -G "$under$file" | sort)
            continue
            ;;
        esac
        printf '%s\n' "${line//\$pool/$pool}"
    done < <(sed -E 's/^[[:space:]]+//; /^([;#]|$)/d; s/[[:space:]]+;.*//; s/[[:space:]]+$//; s/[[:space:]]*=[[:space:]]*/ = /; s/ = "(.*)"$/ = \1/' "$under$1")
}
while read -r pid line; do
    conf=${line#*\(} pool=
    program "$pid" php-fpm || continue
    version=$(cd / && runuser -u nobody -- "$at" -v 2>/dev/null | sed -n '1s/^PHP \([0-9]*\.[0-9]*\).*/\1/p')
    pools "${conf%%\)*}" "$at" | lines "pool	$version"
done < <(masters 'php-fpm*')

# Users, and the folders the sites are served from with every folder above each.
users=$(getent passwd)
declare -A seen=()
login() {
    local name uid home shell at
    IFS=: read -r name _ uid _ _ home shell <<<"$1"
    case $uid in ''|*[!0-9]*) return ;; esac
    at=$(real "$home") && [ -d "$under$at" ] || return 0
    row user "$name" "$uid" "$home" "$at" "$(stat -c %u -- "$under$at")" "$shell"
    if [ "$part" = whole ]; then
        crontab -l -u "$name" 2>/dev/null | lines "cron	$name"
        if [ "$uid" -ge 1000 ]; then row shadow "$name" "$(getent shadow "$name" | cut -d: -f2)"; fi
    fi
}
while IFS= read -r line; do
    uid=$(printf '%s\n' "$line" | cut -d: -f3)
    case $uid in ''|*[!0-9]*) ;; *) if [ "$uid" -ge 1000 ] && [ "$uid" -lt 65534 ]; then seen[uid$uid]=1; login "$line"; fi ;; esac
done <<<"$users"
folders=()
while IFS= read -r root; do
    root=${root#"${root%%[[:space:]]*}"} root=${root#"${root%%[![:space:]]*}"}
    root=${root#[\"\']} root=${root%[\"\']}
    case $root in /*) ;; *) continue ;; esac
    at=$(real "$root") && [ -d "$under$at" ] || continue
    row root "$root" "$at"
    [ -z "${seen[$at]:-}" ] || continue
    folders+=("$at")
    while [ -n "$at" ] && [ -z "${seen[$at]:-}" ]; do
        seen[$at]=1
        owner=$(stat -c '%u' -- "$under$at")
        row place "$at" "$owner"
        # A service that owns a site, such as the web server's own user, has a crontab too.
        if [ "$owner" -gt 0 ] && [ -z "${seen[uid$owner]:-}" ]; then
            seen[uid$owner]=1
            login "$(getent passwd "$owner")"
        fi
        at=${at%/*}
    done
done < <(printf '%s\n' "$settings" | grep -aoiE '(^|[[:space:];{])(root|DocumentRoot)[[:space:]]+("[^"]*"|'\''[^'\'']*'\''|[^;{}"[:space:]]+)' |
    sed 's/^[[:space:];{]*//' | sort -u)

# The databases, who may use each, and the ones the settings of an application name.
client=$(command -v mariadb || command -v mysql || :)
sql() {
    # The one a panel holds, where root needs it.
    [ -z "${database_password:-}" ] || local -x MYSQL_PWD=$database_password
    "$client" "${database_way[@]---protocol=socket}" --batch --raw --skip-column-names -e "$1" 2>/dev/null
}
runs() { ps -A -o pid=,comm= | while read -r pid name; do case $name in $1) ! here "$pid" || echo yes ;; esac; done | grep yes >/dev/null; }
logins=
if ! runs '@(mysqld|mariadbd)'; then
    row databases none
elif [ -n "$client" ] && schemas=$(sql "
        SELECT 'schema', SCHEMA_NAME,
            CASE WHEN COUNT(CASE WHEN TABLE_TYPE = 'BASE TABLE'
                AND (DATA_LENGTH IS NULL OR INDEX_LENGTH IS NULL) THEN 1 END) > 0
                THEN NULL ELSE COALESCE(SUM(DATA_LENGTH+INDEX_LENGTH),0) END
        FROM information_schema.SCHEMATA LEFT JOIN information_schema.TABLES ON TABLE_SCHEMA=SCHEMA_NAME
        WHERE SCHEMA_NAME NOT IN ('mysql','information_schema','performance_schema','sys')
        GROUP BY SCHEMA_NAME") &&
    grants=$(sql "SELECT DISTINCT 'grant', User, Host, REPLACE(Db, CHAR(92), '') FROM mysql.db
        UNION SELECT 'grant', User, Host, '*' FROM mysql.user WHERE Select_priv = 'Y'") &&
    # Before MariaDB 10.4 the hash of an older account lies in a column of its own.
    { logins=$(sql "SELECT User, Host, plugin, IF(authentication_string = '', Password, authentication_string) FROM mysql.user") ||
        logins=$(sql "SELECT User, Host, plugin, authentication_string FROM mysql.user"); } &&
    listens=$(sql 'SELECT @@socket, @@port'); then
    IFS=$'\t' read -r socket port <<<"$listens"
    printf '%s\n' "$schemas" "$grants"
    row databases ok
else
    row databases failed
fi
if [ "$part" = whole ]; then
    while IFS=$'\t' read -r name host plugin stored; do
        case $name$host in *[!A-Za-z0-9_.%:/@-]*|'') continue ;; esac
        [ -n "$name" ] && [ -n "$host" ] || continue
        row auth "$name" "$host" "$plugin" "$stored"
        sql "SHOW GRANTS FOR '$name'@'$host'" | lines "show	$name"
    done <<<"$logins"
fi
if runs postgres; then
    (cd / && runuser -u postgres -- psql -AtXc "SELECT 'postgresql' || chr(9) || datname FROM pg_database WHERE NOT datistemplate AND datname <> 'postgres'") 2>/dev/null ||
        row postgresql '*'
fi
# Whether the database server lets user $1 in with password $2, which only the environment holds.
signs_in() {
    local way said
    for way in 'socket localhost' 'tcp 127.0.0.1'; do
        # Over the socket the server may let the user of this script in by name, whatever the password.
        [ "${way% *} $1" != "socket $(id -un)" ] || continue
        # No options file and no stored login of this server adds a user or a password of its own.
        said=$(HOME=/dev/null MYSQL_PWD=$2 "$client" --no-defaults --protocol="${way% *}" --host="${way#* }" --socket="$socket" \
            --port="$port" --user="$1" --connect-timeout=5 --batch --raw --skip-column-names -e 'SELECT CURRENT_USER()' 2>/dev/null </dev/null) || continue
        [ "${said%@*}" != "$1" ] || return 0
    done
    return 1
}
# Whether password $2 is the one the server stores for database user $1: compared as the hash, or
# tried where the server keeps one that only it can compare.
proven() {
    local name host plugin stored hash other=
    [ -n "$1" ] && [ -n "$2" ] || { echo no; return; }
    hash=$(printf '%s' "$2" | sha1sum | cut -c1-40)
    hash=$(printf "$(printf '%s' "$hash" | sed 's/../\\x&/g')" | sha1sum | cut -c1-40)
    while IFS=$'\t' read -r name host plugin stored; do
        [ "$name" = "$1" ] || continue
        case $plugin in
        ''|mysql_native_password) [ "${stored^^}" != "*${hash^^}" ] || { echo yes; return; } ;;
        # These take the user of the system for the proof, never the password.
        auth_socket|unix_socket) ;;
        *) other=yes ;;
        esac
    done <<<"$logins"
    if [ -n "$other" ] && signs_in "$1" "$2"; then echo yes; else echo no; fi
}
# The value of setting $2 (names as an expression) in file $1, by how the file writes one.
value() {
    case ${1##*/} in
    .env) sed -nE "s/^[[:space:]]*(export[[:space:]]+)?($2)=//p" "$1" | tail -n 1 | tr -d '\r' |
        sed -E "s/^\"([^\"]*)\".*/\1/; t; s/^'([^']*)'.*/\1/; t; s/[[:space:]]+#.*//; s/[[:space:]]+\$//" ;;
    wp-config.php) sed -nE "s/^[[:space:]]*define\([[:space:]]*['\"]($2)['\"][[:space:]]*,[[:space:]]*(['\"])(.*)\2[[:space:]]*\).*/\3/p" "$1" |
        tail -n 1 | sed "s/\\\\\\(['\"\\\\]\\)/\\1/g" ;;
    *) sed -nE "s/^[[:space:]]*((public|var)[[:space:]]+)?[\$]($2)[[:space:]]*=[[:space:]]*(['\"])(.*)\4[[:space:]]*;.*/\5/p" "$1" |
        tail -n 1 | sed "s/\\\\\\(['\"\\\\]\\)/\\1/g" ;;
    esac
}
for at in ${folders[@]+"${folders[@]}"}; do
    {
        find "$under$at" -maxdepth 3 \( -name node_modules -o -name vendor \) -prune -o \
            \( -name wp-config.php -o -name .env -o -name configuration.php \) -print 2>/dev/null
        printf '%s\n' "$under${at%/*}/.env" "$under${at%/*}/wp-config.php"
    } | while IFS= read -r file; do
        [ -f "$file" ] || continue
        # A link may name the settings of another site: only a file of the folder's own user counts.
        [ ! -L "$file" ] || [ "$(stat -Lc %u -- "$file")" = "$(stat -c %u -- "$under$at")" ] || continue
        case ${file##*/} in
        .env) keys=('DB_DATABASE|DB_NAME' 'DB_USERNAME|DB_USER' 'DB_PASSWORD|DB_PASS' DB_HOST) ;;
        wp-config.php) keys=(DB_NAME DB_USER DB_PASSWORD DB_HOST) ;;
        *) keys=('db|db_name' 'user|db_username' 'password|db_password' 'host|db_host') ;;
        esac
        db=$(value "$file" "${keys[0]}") user=$(value "$file" "${keys[1]}") host=$(value "$file" "${keys[3]}")
        [ -n "$db" ] || continue
        case $db$user$host in *[!A-Za-z0-9_.:/@\$-]*) continue ;; esac
        if [ "${file##*/}" = .env ] && [ "$(value "$file" DB_CONNECTION)" = pgsql ]; then
            row uses "${file#"$under"}" "$db" "$user" "$host" postgresql
        else
            row uses "${file#"$under"}" "$db" "$user" "$host" "$(proven "$user" "$(value "$file" "${keys[2]}")")"
        fi
    done
done | sort -u

# Who else signs in to the folders, and whose mail the server takes.
{
    {
        grep -rhsiE '^[[:space:]]*AuthUserFile[[:space:]]' "$under/etc/proftpd" "$under/etc/proftpd.conf" | while read -r _ file _; do
            cat -- "$under$file" 2>/dev/null
        done
        cat -- "$under/etc/pure-ftpd/pureftpd.passwd" "$under/etc/pureftpd.passwd" 2>/dev/null
    } | awk -F: -v part="$part" 'NF > 6 { sub("/[.]/*$", "", $6); print "ftp\t" $1 "\t" $6 (part == "whole" ? "\t" $2 : "") }'
    ! command -v pure-pw >/dev/null || pure-pw list 2>/dev/null | awk '{ sub("/[.]/$", "", $2); print "ftp\t" $1 "\t" $2 }'
    ! grep -rqsE '^guest_enable=YES' "$under/etc/vsftpd" "$under/etc/vsftpd.conf" || row ftp '*' ''
} | sort -u
if runs dovecot || runs '@(exim4|exim)'; then row mail '*'; fi
if runs master && command -v postconf >/dev/null; then
    for name in mydestination virtual_mailbox_domains virtual_alias_domains; do
        for word in $(postconf -xh "$name" 2>/dev/null | tr ',' ' '); do
            case $word in *[:/\$]*) row mail '*' ;; *) row mail "$word" ;; esac
        done
    done | sort -u
fi
row name "$(hostname -f 2>/dev/null || hostname)"
for word in $(hostname -I 2>/dev/null); do row address "$word"; done
row end ok
}
main "$@" </dev/null
