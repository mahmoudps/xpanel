# What the records of Virtualmin and of the services it writes to say, one a line: `record`, its
# kind and its words with TAB between them, `record TAB end` last. It comes before the answer of
# `generic.sh` and takes the same arguments. The files are read as they lie: Virtualmin's own program
# can write its files again when it only lists. No plain password of a record is printed.
virtualmin() (
set -uo pipefail
export LC_ALL=C PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin
part=$1 under=${2:-}
records=$under/etc/webmin/virtual-server
row() { local IFS=$'\t'; printf 'record\t%s\n' "${*//[$'\r\n']/?}"; }
# The settings of the files after the first two words, which are the kind of a row and the names to take.
settings() {
    local kind=$1 names=$2
    shift 2
    awk -v kind="$kind" -v names="$names" '
        BEGIN { split(names, all, " "); for (i in all) take[all[i]] = 1 }
        FNR == 1 { n = split(FILENAME, path, "/"); id = path[n] }
        { at = index($0, "="); name = substr($0, 1, at - 1) }
        at && name in take { sub(/\r$/, ""); print "record\t" kind "\t" id "\t" name "\t" substr($0, at + 1) }' "$@" 2>/dev/null
}
# The lines of a table of Postfix, each with its first word and the rest: a line that begins with a
# space goes on with the one before.
table() {
    awk -v kind="$1" '
        # The name of an alias is written with a backslash before its `@`.
        function said(at, name) {
            at = index(line, "\t"); name = substr(line, 1, at - 1); gsub(/\\@/, "@", name)
            if (line != "") print "record\t" kind "\t" (at ? name : "") substr(line, at)
            line = ""
        }
        /^[ \t]*(#|$)/ { next }
        /^[ \t]/ { sub(/^[ \t]+/, " "); gsub(/\t/, " "); line = line $0; next }
        { said(); line = $0; gsub(/\t/, " ", line)
          if (kind == "alias") sub(/[ ]*:[ ]*/, "\t", line); else sub(/ +/, "\t", line) }
        END { said() }' "$2"
}
row panel virtualmin
cd "$records/domains" || exit 0
files=()
for file in *; do
    case $file in *[!A-Za-z0-9_-]*) continue ;; esac
    [ ! -f "$file" ] || files+=("$file")
done
keys='dom user gid ugid home parent alias dns_subof plan public_html_path public_html_dir emailto email mail web
    virtualmin-nginx dns mysql postgres db_mysql db_postgres mysql_module mysql_user php_version php_fpm_version
    ssl_cert ssl_chain quota uquota bw_limit mailboxlimit aliaslimit dbslimit domslimit aliasdomslimit
    realdomslimit disabled'
[ "$part" != whole ] || keys+=' disabled_oldpass disabled_oldmysql'
if [ ${#files[@]} -gt 0 ]; then settings domain "$(printf '%s' "$keys" | tr '\n' ' ')" "${files[@]}"; fi
# The folders for programs that hold one beside the panel's own.
[ ${#files[@]} -eq 0 ] || sed -n 's/^home=//p' "${files[@]}" | sort -u | while IFS= read -r home; do
    found=$(find "$under$home/cgi-bin/" -mindepth 1 -maxdepth 1 ! -name autoconfig.cgi ! -name 'php*.cgi' -print -quit 2>/dev/null)
    [ -z "$found" ] || row programs "$home/cgi-bin"
done
if cd "$records/plans" 2>/dev/null; then
    plans=()
    for file in *; do case $file in *[!0-9]*) ;; *) plans+=("$file") ;; esac; done
    if [ ${#plans[@]} -gt 0 ]; then settings plan name "${plans[@]}"; fi
fi
settings module shell "$records/config"

# The logins of each server: Virtualmin gives them the group of the server they belong to.
cd "$records/domains" || exit 0
groups=$([ ${#files[@]} -eq 0 ] || sed -n 's/^u\{0,1\}gid=//p' "${files[@]}" | sort -u | tr '\n' ' ')
getent passwd | awk -F: -v groups="$groups" 'BEGIN { split(groups, all, " "); for (i in all) of[all[i]] = 1 } $4 in of' |
    while IFS=: read -r name _ uid gid _ home shell; do
        at=$(readlink -f -- "$under$home") && at=/${at#"$under"/} || at=$home
        hash=
        [ "$part" != whole ] || hash=$(getent shadow "$name" | cut -d: -f2)
        row login "$name" "$uid" "$gid" "$home" "$at" "$shell" "$hash"
        tasks=$(crontab -l -u "$name" 2>/dev/null | grep -cvE '^[[:space:]]*(#|$|[A-Za-z_]+[[:space:]]*=)') || :
        [ "${tasks:-0}" = 0 ] || row tasks "$name" "$tasks"
        [ ! -s "$under$at/.procmailrc" ] || row filters "$name"
    done
# In blocks of 1024 bytes: the hard limit, or the soft one where only that is set.
repquota -aun 2>/dev/null | awk '/^#[0-9]/ { n = $5 > 0 ? $5 : $4; if (n > 0) print "record\tspace\t" substr($1, 2) "\t" n }'

# Where mail goes and lies, by the mail server's own settings.
if command -v postconf >/dev/null; then
    row store "$(postconf -xh home_mailbox 2>/dev/null)" "$(doveconf -h mail_location 2>/dev/null)"
    for kind in virtual alias; do
        name=${kind}_maps
        [ $kind = alias ] || name=virtual_alias_maps
        for map in $(postconf -xh "$name" 2>/dev/null | tr ',' ' '); do
            case $map in
            hash:/*|btree:/*|lmdb:/*|cdb:/*|dbm:/*|texthash:/*)
                [ ! -f "$under${map#*:}" ] || table $kind "$under${map#*:}" ;;
            *) row table "$map" ;;
            esac
        done
    done
fi

# The zones the name server serves, each with its file.
value() { sed -n "s/^$1=//p" "$under/etc/webmin/bind8/config" 2>/dev/null | head -n 1; }
if command -v named-checkconf >/dev/null; then
    chroot=$(value chroot) conf=$(value named_conf)
    case $chroot in /) chroot= ;; esac
    named-checkconf -p ${chroot:+-t "$chroot"} ${conf:+"$conf"} 2>/dev/null | awk -v chroot="$chroot" '
        function said() {
            if (zone != "" && file != "" && type ~ /^(master|primary)$/)
                print "record\tzone\t" zone "\t" chroot (file ~ /^\// ? "" : folder "/") file
            zone = file = type = ""
        }
        function word(text) { gsub(/[";]/, "", text); return text }
        $1 == "directory" && folder == "" { folder = word($2) }
        $1 == "zone" { said(); zone = tolower(word($2)); next }
        $1 == "view" { said() }
        zone != "" && $1 == "type" && type == "" { type = word($2) }
        zone != "" && $1 == "file" && file == "" { file = $0; sub(/^[ \t]*file[ \t]+/, "", file); file = word(file) }
        END { said() }'
fi
if ps -A -o comm= | grep -E '^(proftpd|pure-ftpd|vsftpd)' >/dev/null; then row ftp yes; fi
row end
)
virtualmin "$@" </dev/null
under=${2:-}
database_login virtualmin
