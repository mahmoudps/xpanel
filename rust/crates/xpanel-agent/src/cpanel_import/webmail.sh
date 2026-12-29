# Prints what the webmails of a panel hold for one account, a row a line and each text in hexadecimal:
#   store TAB <name>, before the rows of each webmail
#   user TAB <id> TAB <login> TAB <contacts> TAB <groups> TAB <identities> TAB <has settings> TAB <its rows follow>
#   contact TAB <user> TAB <id> TAB <name> TAB <e-mails> TAB <first name> TAB <surname> TAB <vCard> TAB <vCard left out>
#   field TAB <user> TAB <contact> TAB <column or number of a property> TAB <its types> TAB <value>, of a webmail without vCards
#   group TAB <user> TAB <id> TAB <name>, and member TAB <group> TAB <contact> or members TAB <group> TAB <Horde's list>
#   identity TAB <user> TAB <id> TAB <default> TAB <name> TAB <organization> TAB <e-mail> TAB <reply to> TAB <Bcc> TAB <is HTML> TAB <signature>
#   left TAB <what> TAB <detail>
# and `read` at the end. Arguments: the panel, the account's name there and what to say: `count`, `whole`
# (the smallest address books first, up to 24 MiB) or `page` with the login, the last contact had and how
# many follow. `domains`, where it is set, are the account's; else the panel's records name them.
set -u -o pipefail
export PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin LC_ALL=C
[ "$1" != webmail ] || shift
panel=$1 account=$2 part=$3 login=${4:-} after=${5:-0} limit=${6:-1000000000}
room=$((24 << 20)) card=$((256 << 10))
cd /
@TRUSTED@
left() { printf 'left\t%s\t%s\n' "$1" "${2//[[:cntrl:]]/?}"; }
end() { echo read; exit 0; }
text() { printf '%b' "$(printf '%s' "$1" | sed 's/../\\x&/g')"; }
[[ $after =~ ^[0-9]+$ && $limit =~ ^[0-9]+$ ]] || end
# The last contact had of the webmail whose numbers begin at $1 times 2^40, as webmail.rs has them.
since() { echo $((after > ($1 << 40) ? after - ($1 << 40) : 0)); }
# Where $1 of the panel is: a conversion moves it away, on its own filesystem, before the mailboxes get their contacts.
placed() {
    local f
    for f in "$1" /var/lib/xpanel-inplace/quarantine/*"$1" /usr/.xpanel-inplace-quarantine/*"${1#/usr}" \
        /usr/local/.xpanel-inplace-quarantine/*"${1#/usr/local}"; do
        [ ! -e "$f" ] || { printf '%s\n' "$f"; return; }
    done
    return 1
}

records=
case $panel in
cpanel)
    # Its webmail keeps a file for each mailbox, which comes with the home.
    ! grep -qs '^roundcube_db=mysql' /var/cpanel/cpanel.config || left webmail 'Roundcube (MySQL)'
    end
    ;;
directadmin)
    records=/usr/local/directadmin/data/users
    owned() { awk -F ': *' -v u="$account" '$2 == u { print $1 }' /etc/virtual/domainowners; }
    ;;
hestia)
    for base in /usr/local/hestia /usr/local/vesta; do
        [ ! -d "$base/data/users" ] || { records=$base/data/users; break; }
    done
    owned() { sed -n "s/^DOMAIN='\([^']*\)'.*/\1/p" "$records/$account/mail.conf"; }
    ;;
plesk)
    owned() {
        /usr/sbin/plesk db -NB -e "SELECT d.name FROM domains d JOIN domains w ON w.id = IF(d.webspace_id = 0, d.id, d.webspace_id) WHERE w.name = '$account'"
    }
    ;;
cyberpanel)
    python=$(placed /usr/local/CyberCP/bin/python)
    [ -z "$python" ] || trusted "$python" || { left settings "$python"; python=; }
    cyberpanel() {
        "$python" - "${python%/bin/python}" "$account" "$1" "$login" "$after" "$limit" "$room" "$card" ${domains-} <<'PY'
@CYBERPANEL@
PY
    }
    owned() { [ -z "$python" ] || cyberpanel domains; }
    ;;
*) end ;;
esac
[[ $account =~ ^[A-Za-z0-9._-]+$ ]] || end
domains=$(printf '%s\n' ${domains-$(owned 2>/dev/null </dev/null)} | tr 'A-Z' 'a-z' | grep -xE '[a-z0-9_-]+(\.[a-z0-9_-]+)+')
list=$(printf "'%s'," $domains) list=${list%,}
[ -n "$domains" ] || list="''"

# The one user besides root who can change $1 or a folder or link on its way, else root. It fails where
# more users can.
keeper() {
    { namei -om -- "$1" && namei -om -- "$(readlink -f -- "$1")"; } 2>/dev/null | awk '
        $1 == "f:" { next }
        $2 != "root" { if (who != "" && who != $2) open = 1; who = $2 }
        $1 !~ /^l/ && (substr($1, 9, 1) == "w" || (substr($1, 6, 1) == "w" && $3 != "root" && $3 != $2)) { open = 1 }
        END { if (NR < 4 || open) exit 1; print who == "" ? "root" : who }'
}
as() {
    if [ "$1" = root ]; then "${@:2}"; else runuser -u "$1" -- "${@:2}"; fi
}
# Reads the settings in the files $@ into $settings. Nothing in a file has more rights here than the user who can change
# it: $who reads it, and asks the database. Only root and the panel's own user for its web applications count, never a
# customer. What a conversion moved away is behind a folder of root's.
gather() {
    local by f
    who= settings= refused=$1
    for f; do
        [ -e "$f" ] || continue
        refused=$f
        by=$(keeper "$f") || return 1
        case $panel:$by in *:root|directadmin:webapps|hestia:hestiamail|cyberpanel:lscpd) ;; *) return 1 ;; esac
        [ "$by" = root ] || [ ! -e "$records/$by" ] || return 1
        [ "$by" = root ] || [ -z "$who" ] || [ "$who" = root ] || [ "$who" = "$by" ] || return 1
        case $f in */quarantine/*|*-quarantine/*) by=root ;; esac
        [ -n "$who" ] && [ "$by" = root ] || who=$by
        settings+=$(as "$by" timeout 10 head -c 262144 -- "$f" 2>/dev/null </dev/null)$'\n'
    done
    [ -n "$who" ]
}

client=
for f in /usr/bin/mariadb /usr/bin/mysql /usr/local/bin/mysql /usr/local/mysql/bin/mysql; do
    ! trusted "$f" || { client=$f; break; }
done
# The rows of the statement $1, which fails where the answer did not come to its end.
ask() {
    printf '%s\nSELECT %s;\n' "$1" "'end'" |
        MYSQL_PWD=$pass MYSQL_HISTFILE=/dev/null HOME=/ as "$who" timeout 120 "$client" --no-defaults "${way[@]}" --user="$user" \
            --local-infile=0 --connect-timeout=10 --default-character-set=utf8mb4 -NBr "$db" 2>/dev/null |
        head -c $((60 << 20)) | awk '$0 == "end" { whole = 1; next } { print } END { exit !whole }'
}
# The sockets of the database servers that run here.
sockets() {
    ps -A -o pid=,user=,comm= | awk '$2 ~ /^(mysql|mariadb|root)$/ && $3 ~ /^(mysqld|mariadbd)$/ { print $1 }' | while read -r pid; do
        ss -xlp 2>/dev/null | awk -v p="pid=$pid," 'index($0, p) { for (i = 1; i <= NF; i++) if ($i ~ /^\//) { print $i; break } }'
    done
}
# Sets the way to the database server $1, which fails for one that is not this server's.
reach() {
    local f at=$1 port
    way=()
    case $at in
    ''|localhost)
        for f in $(sockets); do
            way=("--socket=$f")
            ! ask '' >/dev/null || break
        done
        [ "${#way[@]}" -gt 0 ] || way=(--host=localhost)
        ;;
    127.0.0.1|tcp\(127.0.0.1\)) way=(--host=127.0.0.1 --protocol=tcp) ;;
    127.0.0.1:*|localhost:*|tcp\(127.0.0.1:*\))
        port=${at##*:} port=${port%)}
        [[ $port =~ ^[0-9]{1,5}$ ]] || return 1
        way=(--host=127.0.0.1 --protocol=tcp "--port=$port")
        ;;
    unix\(/*\)) at=${at#unix(} way=("--socket=${at%)}") ;;
    *) return 1 ;;
    esac
}
hex() { printf "COALESCE(HEX(CONVERT(%s USING utf8mb4)), '')" "$1"; }
# The condition for the users $1 that are asked for: those of the account, or the one of a page. That one goes by its
# bytes: a collation takes a letter with an accent for the one without.
named() {
    if [ "$part" = page ]; then
        printf "HEX(CONVERT(LOWER(%s) USING utf8mb4)) = '%s'" "$1" "$(printf '%s' "$login" | od -An -v -tx1 | tr -d ' \n')"
    else
        printf "LOWER(SUBSTRING_INDEX(%s, '@', -1)) IN (%s)" "$1" "$list"
    fi
}
# Whether an address book of $1 bytes still fits into the answer.
fits() {
    [ "$part" != whole ] || [ "$1" -le "$room" ] || return 1
    room=$((room - $1))
}

# The address books of SnappyMail and of RainLoop, which it comes from and shares its tables with. Where a server has
# both, the first one took over those of the second.
snappymail() {
    local data= f type python= shared=0 said users id name contacts held rows ids=
    ini() { printf '%s' "$settings" | sed -nE "/^\[contacts\]/,/^\[/s/^$1[[:space:]]*=[[:space:]]*\"?([^\"\\\\]*)\"?[[:space:]]*$/\1/p" | tail -n 1; }
    files() {
        as "$who" timeout 120 "$python" -I - "$data" "$shared" "$part" "$login" "$(since 2)" "$limit" "$room" "$card" $domains 2>/dev/null <<'PY'
@SNAPPYMAIL@
PY
    }
    dsn() { ini pdo_dsn | sed 's/^mysql://' | tr ';' '\n' | sed -n "s/^[[:space:]]*$1=//p" | tail -n 1; }
    for f in /var/lib/snappymail /var/www/html/snappymail /etc/snappymail /usr/local/lscp/cyberpanel/snappymail \
        /var/lib/rainloop /var/www/html/rainloop /usr/local/lscp/cyberpanel/rainloop; do
        ! data=$(placed "$f/data/_data_/_default_") || break
    done
    [ -n "$data" ] && [ -n "$domains" ] || return 0
    gather "$data/configs/application.ini" || { left webmail SnappyMail; return; }
    type=$(ini type)
    case $type in
    mysql) ;;
    pgsql) left webmail SnappyMail; return ;;
    *)
        case $(ini sqlite_global) in
        On|1) shared=1 ;;
        Off|0) ;;
        *) [ ! -e "$data/AddressBook.sqlite" ] || shared=1 ;;
        esac
        for f in /usr/bin/python3 /usr/libexec/platform-python; do
            ! trusted "$f" || { python=$f; break; }
        done
        [ -n "$python" ] || { left webmail SnappyMail; return; }
        said=$(files) || left database SnappyMail
        [ -z "$said" ] || printf '%s\n' "$said"
        room=$((room - ${#said} / 2))
        return
        ;;
    esac

    user=$(ini pdo_user) pass=$(ini pdo_password) db=$(dsn dbname)
    f=$(dsn host) f=${f:-localhost}$(dsn port | sed 's/^/:/')
    [ "${f%:*}" != localhost ] || f=localhost
    [ -z "$(dsn unix_socket)" ] || f="unix($(dsn unix_socket))"
    [[ $db =~ ^[A-Za-z0-9_-]{1,64}$ && -n $user && -n $pass && -n $client ]] && reach "$f" || { left webmail SnappyMail; return; }
    users=$(ask "SHOW TABLES LIKE 'rainloop\_ab\_contacts';") || { left database SnappyMail; return; }
    # They are made for the first contact.
    [ -n "$users" ] || return 0
    held="c.id_user = u.id_user AND c.deleted = 0"
    users=$(ask "SELECT u.id_user, HEX(CONVERT(u.rl_email USING utf8mb4)), (SELECT COUNT(*) FROM rainloop_ab_contacts c WHERE $held),
        (SELECT COALESCE(SUM(50 + LEAST(LENGTH(p.prop_value), $card)), 0) FROM rainloop_ab_contacts c
            JOIN rainloop_ab_properties p ON p.id_user = c.id_user AND p.id_contact = c.id_contact WHERE $held) AS held
        FROM rainloop_users u WHERE $(named u.rl_email) ORDER BY held, u.id_user;") || { left database SnappyMail; return; }
    printf 'store\tsnappymail\n'
    while read -r id name contacts held; do
        [ -n "$id" ] || continue
        rows=0
        ! fits "$held" || { rows=1 ids+=${ids:+,}$id; }
        printf 'user\t%s\t%s\t%s\t0\t0\t0\t%s\n' "$id" "$name" "$contacts" "$rows"
    done < <(printf '%s\n' "$users")
    [ "$part" != count ] && [ -n "$ids" ] || return 0
    f="(SELECT id_user, id_contact FROM rainloop_ab_contacts WHERE id_user IN ($ids) AND deleted = 0 AND id_contact > $(since 2) ORDER BY id_contact LIMIT $limit) x"
    ask "SELECT 'contact', c.id_user, c.id_contact, $(hex c.display), '', '', '', '', EXISTS (SELECT 1 FROM rainloop_ab_properties p
            WHERE p.id_user = c.id_user AND p.id_contact = c.id_contact AND LENGTH(p.prop_value) > $card)
        FROM rainloop_ab_contacts c JOIN $f ON x.id_contact = c.id_contact ORDER BY c.id_contact;
    SELECT 'field', p.id_user, p.id_contact, p.prop_type, $(hex p.prop_type_str), $(hex p.prop_value) FROM rainloop_ab_properties p
        JOIN $f ON x.id_user = p.id_user AND x.id_contact = p.id_contact WHERE LENGTH(p.prop_value) BETWEEN 1 AND $card ORDER BY p.id_prop;" ||
        left database SnappyMail
}

# The address books of Plesk's Horde. The number of a contact, a group or an address book is made of its name there,
# as webmail.rs makes it.
horde() {
    local at tables f columns owner from group extra size=100 large=0 fields= users name contacts groups held rows ids= app table column others=
    sql() { printf '%s' "$settings" | sed -nE "s/^[[:space:]]*\\\$conf\['sql'\]\['$1'\][[:space:]]*=[[:space:]]*('([^'\\\\]*)'|([0-9]+))[[:space:]]*;.*/\2\3/p" | tail -n 1; }
    there() { [[ $'\n'$tables$'\n' == *$'\n'$1$'\n'* ]]; }
    number() { printf 'CAST(CONV(LEFT(SHA2(%s, 256), 13), 16, 10) AS UNSIGNED)' "$1"; }
    # The address books, calendars or lists of the part $1 with the columns $2. A row of the part names one of them, or
    # its user where that is the first one.
    shares() {
        local t all=
        for t in "$1_shares" "$1_sharesng"; do
            ! there "$t" || all+="${all:+ UNION ALL }SELECT share_name, share_owner$2 FROM $t"
        done
        printf '(%s) a' "${all:-SELECT '' AS share_name, '' AS share_owner, '' AS attribute_name, '' AS attribute_params}"
    }
    f=/etc/psa-webmail/horde
    [ "$panel" = plesk ] && [ -e "$f/horde/conf.php" ] && [ -n "$domains" ] || return 0
    gather "$f/.horde.shadow" && read -r pass _ <<<"$settings" && gather "$f/horde/conf.php" || { left webmail Horde; return; }
    user=$(sql username) db=$(sql database)
    at=$(sql hostspec) at=$at$(sql port | sed 's/^/:/')
    [ "$(sql protocol)" != unix ] || at="unix($(sql socket))"
    [[ $db =~ ^[A-Za-z0-9_-]{1,64}$ && -n $user && -n $pass && -n $client ]] && reach "$at" || { left webmail Horde; return; }
    tables=$(ask "SELECT TABLE_NAME FROM information_schema.TABLES WHERE TABLE_SCHEMA = DATABASE();") || { left database Horde; return; }
    there turba_objects || return 0
    columns=$(ask "SELECT COLUMN_NAME FROM information_schema.COLUMNS WHERE TABLE_SCHEMA = DATABASE() AND TABLE_NAME = 'turba_objects' AND DATA_TYPE REGEXP 'char|text';") ||
        { left database Horde; return; }
    columns=$(printf '%s\n' "$columns" | grep -xE 'object_[a-z0-9]+' | grep -vxE 'object_(id|type|uid|members|pgppublickey|smimepublickey)')
    owner="LOWER(COALESCE(s.share_owner, o.owner_id))" from="turba_objects o LEFT JOIN
        (SELECT share_name, MAX(share_owner) AS share_owner, MAX(attribute_name) AS title,
            MAX(COALESCE(attribute_params, '') LIKE '%\"default\";b:1;%') AS main
        FROM $(shares turba ', attribute_name, attribute_params') GROUP BY share_name) s ON s.share_name = o.owner_id"
    group="(COALESCE(o.object_type, '') = 'Group')" extra="(s.main = 0 AND s.share_name <> s.share_owner)"
    for f in $columns; do
        size+=" + LEAST(COALESCE(LENGTH(o.$f), 0), $card)"
        large+=" OR COALESCE(LENGTH(o.$f), 0) > $card"
        fields+=",
            IF(COALESCE(LENGTH(o.$f), 0) BETWEEN 1 AND $card, CONCAT('\\nfield\\t', x.login, '\\t', x.number, '\\t${f#object_}\\t\\t', $(hex "o.$f")), '')"
    done
    users=$(ask "SELECT $(hex "$owner") AS name, SUM(NOT $group), SUM($group) + COUNT(DISTINCT IF($extra, s.share_name, NULL)), SUM($size) AS held
        FROM $from WHERE $(named "$owner") GROUP BY name ORDER BY held, name;") || { left database Horde; return; }
    printf 'store\thorde\n'
    while read -r name contacts groups held; do
        [ -n "$name" ] || continue
        rows=0
        ! fits "$held" || { rows=1 ids+=${ids:+,}"'$name'"; }
        printf 'user\t%s\t%s\t%s\t%s\t0\t0\t%s\n' "$name" "$name" "$contacts" "$groups" "$rows"
    done < <(printf '%s\n' "$users")
    if [ "$part" != count ] && [ -n "$ids" ]; then
        held="$(hex "$owner") IN ($ids)"
        ask "SELECT CONCAT('contact\\t', x.login, '\\t', x.number, '\\t\\t\\t\\t\\t\\t', $large, IF(x.book IS NULL, '', CONCAT('\\nmember\\t', x.book, '\\t', x.number))$fields)
            FROM (SELECT o.object_id, $(hex "$owner") AS login, $(number o.object_id) AS number, IF($extra, $(number s.share_name), NULL) AS book
                FROM $from WHERE $held AND NOT $group AND $(number o.object_id) > $(since 3) ORDER BY number LIMIT $limit) x
            JOIN turba_objects o ON o.object_id = x.object_id ORDER BY x.number;
        SELECT CONCAT('group\\t', $(hex "$owner"), '\\t', $(number o.object_id), '\\t', $(hex o.object_lastname), '\\nmembers\\t', $(number o.object_id), '\\t', $(hex o.object_members))
            FROM $from WHERE $held AND $group;
        SELECT DISTINCT 'group', $(hex "$owner"), $(number s.share_name), $(hex s.title) FROM $from WHERE $held AND $extra;" || left database Horde
    fi
    [ "$part" != page ] || return 0
    # The users of its calendars, tasks and notes, which stay there.
    for f in kronolith:kronolith_events:calendar_id nag:nag_tasks:task_owner mnemo:mnemo_memos:memo_owner; do
        IFS=: read -r app table column <<<"$f"
        there "$table" || continue
        users=$(ask "SELECT DISTINCT $(hex "LOWER(COALESCE(s.share_owner, o.$column))") FROM $table o
            LEFT JOIN (SELECT share_name, MAX(share_owner) AS share_owner FROM $(shares "$app" '') GROUP BY share_name) s
            ON s.share_name = o.$column WHERE $(named "COALESCE(s.share_owner, o.$column)");") || { left database Horde; break; }
        others+=$users$'\n'
    done
    others=$(printf '%s' "$others" | grep . | sort -u | wc -l)
    [ "$others" = 0 ] || left horde "$others"
}

snappymail
horde
if [ "$panel" = cyberpanel ]; then
    [ -z "$python" ] || cyberpanel "$part" || left database cyberpanel
    end
fi

# The settings of Roundcube, as each panel puts them.
case $panel in
directadmin)
    app=/var/www/html/roundcube
    set -- "$app/../config/config.inc.php" "$app/config/config.inc.php"
    ;;
hestia)
    app=/etc/roundcube
    set -- "$app/config.inc.php" "$app/debian-db-roundcube.php" "$app/debian-db.php" "$app/db.inc.php"
    ;;
plesk)
    app=/usr/share/psa-roundcube
    set -- "$app/config/config.inc.php"
    ;;
*) end ;;
esac
[ -e "$app" ] || end

gather "$@" || { left settings "$refused"; end; }
# They are PHP, and are read as text: the last plain word a setting is given counts.
setting() {
    printf '%s' "$settings" | sed -nE \
        "s/^[[:space:]]*\\\$(rcmail_)?config\[['\"]$1['\"]\][[:space:]]*=[[:space:]]*('([^'\\\\]*)'|\"([^\"\\\\\$]*)\")[[:space:]]*;.*/\3\4/p" | tail -n 1
}
variable() {
    printf '%s' "$settings" | sed -nE "s/^[[:space:]]*\\\$$1[[:space:]]*=[[:space:]]*'([^'\\\\]*)'[[:space:]]*;.*/\1/p" | tail -n 1
}
unescape() {
    local word=${1//\\/\\\\}
    printf '%b' "${word//%/\\x}"
}
address=$(setting db_dsnw)
if [ -n "$address" ]; then
    kind=${address%%:*} rest=${address#*://}
    user=${rest%@*} rest=${rest##*@}
    db=${rest##*/} at=${rest%/*} db=${db%%\?*}
    pass=
    case $user in *:*) pass=$(unescape "${user#*:}") ;; esac
    user=$(unescape "${user%%:*}")
else
    kind=$(variable dbtype) user=$(variable dbuser) pass=$(variable dbpass) db=$(variable dbname) at=$(variable dbserver)
fi
prefix=$(setting db_prefix)
[[ $kind =~ ^mysqli?$ && $db =~ ^[A-Za-z0-9_-]{1,64}$ && $prefix =~ ^[A-Za-z0-9_]{0,32}$ && -n $user && -n $client ]] || { left settings "$app"; end; }

reach "$at" || { left remote "$at"; end; }

# Whether the mail server $1, which a user of Roundcube signed in to, is this one: a user of the same name
# at another one has another mailbox.
configured=$(setting imap_host)
[ -n "$configured" ] || configured=$(setting default_host)
configured=${configured,,} configured=${configured#*://} configured=${configured%:*}
configured=$(printf '%s' "$configured" | sed 's/%[a-z]/*/g')
[[ $configured =~ ^[a-z0-9.*_-]*[a-z0-9][a-z0-9.*_-]*$ ]] || configured=
own="$(hostname -f 2>/dev/null) $(hostname 2>/dev/null) $(hostname -I 2>/dev/null)"
here() {
    local host=${1,,} d
    host=${host#*://}
    case $host in ''|localhost|localhost:*|localhost.localdomain|127.0.0.1|127.0.0.1:*|::1|'[::1]'*) return 0 ;; esac
    host=${host%:*}
    for d in ${own,,}; do [ "$host" != "$d" ] || return 0; done
    for d in $domains; do case $host in "$d"|*".$d") return 0 ;; esac; done
    [ -n "$configured" ] && [[ $host == $configured ]]
}

mine=$(named u.username)
[ "$panel" != directadmin ] || [ "$part" = page ] || mine="($mine OR u.username = '$account')"
p=$prefix live="c.user_id = u.user_id AND c.del = 0"
users=$(ask "SELECT u.user_id, HEX(CONVERT(u.username USING utf8mb4)), CONCAT('x', HEX(u.mail_host)),
    (SELECT COUNT(*) FROM ${p}contacts c WHERE $live),
    (SELECT COUNT(*) FROM ${p}contactgroups c WHERE $live),
    (SELECT COUNT(*) FROM ${p}identities c WHERE $live),
    (SELECT COALESCE(SUM(100 + LENGTH(c.name) + LENGTH(c.email) + LEAST(COALESCE(LENGTH(c.vcard), 0), $card)), 0) FROM ${p}contacts c WHERE $live) AS held,
    COALESCE(LENGTH(u.preferences), 0) > 6
    FROM ${p}users u WHERE $mine ORDER BY held, u.user_id;") || { left database "$db"; end; }
printf 'store\troundcube\n'
ids= others=0
while read -r id name host contacts groups identities held changed; do
    [ -n "$id" ] || continue
    if ! here "$(text "${host#x}")"; then
        [ "$contacts" = 0 ] || others=$((others + 1))
        continue
    fi
    rows=0
    ! fits "$held" || { rows=1 ids+=${ids:+,}$id; }
    printf 'user\t%s\t%s\t%s\t%s\t%s\t%s\t%s\n' "$id" "$name" "$contacts" "$groups" "$identities" "$changed" "$rows"
done < <(printf '%s\n' "$users")
if [ "$part" != page ]; then
    [ "$others" = 0 ] || left others "$others"
    # Addresses that the webmail gathered by itself. Its versions before 1.5 have no such table.
    [ -z "$ids" ] || others=$(ask "SELECT COUNT(DISTINCT user_id) FROM ${p}collected_addresses WHERE user_id IN ($ids);")
    [ "${others:-0}" = 0 ] || [ -z "$ids" ] || left collected "$others"
fi
[ "$part" != count ] && [ -n "$ids" ] || end

picked="(SELECT contact_id FROM ${p}contacts WHERE user_id IN ($ids) AND del = 0 AND contact_id > $after ORDER BY contact_id LIMIT $limit) x"
ask "SELECT 'group', g.user_id, g.contactgroup_id, $(hex g.name) FROM ${p}contactgroups g WHERE g.user_id IN ($ids) AND g.del = 0 ORDER BY g.contactgroup_id;
SELECT 'member', m.contactgroup_id, m.contact_id FROM ${p}contactgroupmembers m JOIN ${p}contactgroups g ON g.contactgroup_id = m.contactgroup_id AND g.del = 0
    JOIN $picked ON x.contact_id = m.contact_id;
SELECT 'contact', c.user_id, c.contact_id, $(hex c.name), $(hex c.email), $(hex c.firstname), $(hex c.surname),
    IF(LENGTH(c.vcard) > $card, '', $(hex c.vcard)), COALESCE(LENGTH(c.vcard), 0) > $card
    FROM ${p}contacts c JOIN $picked ON x.contact_id = c.contact_id ORDER BY c.contact_id;" || left database "$db"
[ "$after" = 0 ] || end
ask "SELECT 'identity', i.user_id, i.identity_id, i.standard, $(hex i.name), $(hex i.organization), $(hex i.email), $(hex 'i.`reply-to`'),
    $(hex i.bcc), i.html_signature, $(hex i.signature) FROM ${p}identities i WHERE i.user_id IN ($ids) AND i.del = 0
    ORDER BY i.standard DESC, i.identity_id;" || left database "$db"
end
