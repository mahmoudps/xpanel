# Prints what the webmail of a panel holds for one account, a row a line and each text in hexadecimal:
#   store TAB <name>
#   user TAB <id> TAB <login> TAB <contacts> TAB <groups> TAB <identities> TAB <has settings> TAB <its rows follow>
#   contact TAB <user> TAB <id> TAB <name> TAB <e-mails> TAB <first name> TAB <surname> TAB <vCard> TAB <vCard left out>
#   group TAB <user> TAB <id> TAB <name>, and member TAB <group> TAB <contact>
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
    # A conversion has moved the panel away, on its own filesystem, before the mailboxes get their contacts.
    for base in /usr/local/CyberCP /var/lib/xpanel-inplace/quarantine/*/usr/local/CyberCP \
        /usr/.xpanel-inplace-quarantine/*/local/CyberCP /usr/local/.xpanel-inplace-quarantine/*/CyberCP; do
        [ ! -e "$base/bin/python" ] || break
    done
    python=$base/bin/python
    [ -e "$python" ] || end
    trusted "$python" || { left settings "$python"; end; }
    "$python" - "$base" "$account" "$part" "$login" "$after" "$limit" "$room" "$card" ${domains-} <<'PY' || left database cyberpanel
@CYBERPANEL@
PY
    owned() { :; }
    ;;
*) end ;;
esac
[[ $account =~ ^[A-Za-z0-9._-]+$ ]] || end
domains=$(printf '%s\n' ${domains-$(owned 2>/dev/null </dev/null)} | tr 'A-Z' 'a-z' | grep -xE '[a-z0-9_-]+(\.[a-z0-9_-]+)+')

# Webmails whose address books are not read.
for d in $domains; do
    for f in /etc/snappymail/data/_data_/_default_/storage/"$d"/*/AddressBook.sqlite \
        /var/www/html/snappymail/data/_data_/_default_/storage/"$d"/*/AddressBook.sqlite; do
        [ "$part" = page ] || [ ! -s "$f" ] || { left webmail SnappyMail; break 2; }
    done
done
list=$(printf "'%s'," $domains) list=${list%,}
[ -n "$domains" ] || list="''"
if [ "$panel" = plesk ] && [ "$part" != page ]; then
    horde=$(/usr/sbin/plesk db -NB -e "SELECT 1 FROM horde.turba_objects WHERE LOWER(SUBSTRING_INDEX(owner_id, '@', -1)) IN ($list) LIMIT 1" 2>/dev/null </dev/null)
    [ -z "$horde" ] || left webmail Horde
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
# Nothing in a file has more rights here than the user who can change it: that user reads it, and asks the
# database. Only root and the panel's own user for its web applications count, never a customer.
who= settings=
for f in "$@"; do
    [ -e "$f" ] || continue
    by=$(keeper "$f") || { left settings "$f"; end; }
    case $panel:$by in
    *:root|directadmin:webapps|hestia:hestiamail) ;;
    *) left settings "$f"; end ;;
    esac
    [ "$by" = root ] || [ ! -e "$records/$by" ] || { left settings "$f"; end; }
    [ "$by" = root ] || [ -z "$who" ] || [ "$who" = root ] || [ "$who" = "$by" ] || { left settings "$f"; end; }
    [ -n "$who" ] && [ "$by" = root ] || who=$by
    settings+=$(as "$by" timeout 10 head -c 262144 -- "$f" 2>/dev/null </dev/null)$'\n'
done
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
[[ $kind =~ ^mysqli?$ && $db =~ ^[A-Za-z0-9_-]{1,64}$ && $prefix =~ ^[A-Za-z0-9_]{0,32}$ && -n $user ]] || { left settings "$app"; end; }

client=
for f in /usr/bin/mariadb /usr/bin/mysql /usr/local/bin/mysql /usr/local/mysql/bin/mysql; do
    ! trusted "$f" || { client=$f; break; }
done
[ -n "$client" ] || { left settings "${f%/*}"; end; }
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
    [[ $port =~ ^[0-9]{1,5}$ ]] || { left settings "$app"; end; }
    way=(--host=127.0.0.1 --protocol=tcp "--port=$port")
    ;;
unix\(/*\)) at=${at#unix(} way=("--socket=${at%)}") ;;
*) left remote "$at"; end ;;
esac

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

mine="LOWER(SUBSTRING_INDEX(u.username, '@', -1)) IN ($list)"
[ "$panel" != directadmin ] || mine="($mine OR u.username = '$account')"
if [ "$part" = page ]; then
    [[ $after =~ ^[0-9]+$ && $limit =~ ^[0-9]+$ ]] || end
    # By its bytes: a collation takes a letter with an accent for the one without.
    mine="HEX(CONVERT(LOWER(u.username) USING utf8mb4)) = '$(printf '%s' "$login" | od -An -v -tx1 | tr -d ' \n')'"
fi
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
    rows=1
    if [ "$part" = whole ] && [ "$held" -gt "$room" ]; then
        rows=0
    else
        room=$((room - held)) ids+=${ids:+,}$id
    fi
    printf 'user\t%s\t%s\t%s\t%s\t%s\t%s\t%s\n' "$id" "$name" "$contacts" "$groups" "$identities" "$changed" "$rows"
done < <(printf '%s\n' "$users")
if [ "$part" != page ]; then
    [ "$others" = 0 ] || left others "$others"
    # Addresses that the webmail gathered by itself. Its versions before 1.5 have no such table.
    [ -z "$ids" ] || others=$(ask "SELECT COUNT(DISTINCT user_id) FROM ${p}collected_addresses WHERE user_id IN ($ids);")
    [ "${others:-0}" = 0 ] || [ -z "$ids" ] || left collected "$others"
fi
[ "$part" != count ] && [ -n "$ids" ] || end

hex() { printf "COALESCE(HEX(CONVERT(%s USING utf8mb4)), '')" "$1"; }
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
