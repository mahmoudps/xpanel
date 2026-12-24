#!/usr/bin/env bash
# xPanel in-place converter: turns a server that runs another control panel into an xPanel
# server, on the same machine. Steps:
#   survey   what is here and whether it can be converted; changes nothing
#   capture  each account's backup, taken as a transfer takes it and proved readable
#   convert  retire the old panel, install xPanel, import every account, compare
#   report   what happened, from the recorded state
#   forget   remove the conversion folder, once the result is accepted
# The old panel's folders, the accounts' data, the mail queues and the servers' logs are moved
# below /var/xpanel-conversion and stay there until `forget`. Packages are removed with the
# package manager, which deletes their caches and runtime files with them.
# docs/CONVERT.md is the operator's guide.
set -euo pipefail

# A fixture tree in tests: every path is read below it and its usr/bin comes first on PATH.
ROOT="${XPANEL_CONVERT_ROOT:-}"
export PATH="${ROOT:+$ROOT/usr/sbin:$ROOT/usr/bin:}/usr/sbin:/usr/bin:/sbin:/bin"
export LC_ALL=C DEBIAN_FRONTEND=noninteractive

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)"
INSTALLER="${XPANEL_CONVERT_INSTALLER:-$SCRIPT_DIR/install.sh}"
READER="${XPANEL_CONVERT_READER:-$SCRIPT_DIR/../rust/bin/xpanel-agent}"
WORK="$ROOT/var/xpanel-conversion"
WORK_DEVICE='' # the filesystem it is on, once a move asks
STATE="$WORK/state.json"
MOVED="$WORK/moved.tsv"
LOCK="$ROOT/run/xpanel-conversion.lock"
MOUNTS="$ROOT/proc/mounts"
XWHMAPI="$ROOT/usr/local/bin/xwhmapi"
XPANEL_INBOX="$ROOT/var/lib/xpanel/state/server/transfers/inbox"

say() { printf '%s\n' "$*"; }
note() { printf '  - %s\n' "$*"; }
die() { printf 'convert-server: %s\n' "$*" >&2; exit 1; }

# --- The panels ----------------------------------------------------------------------------------
#
# One table. `panel_<id>` sets every P_* fact; `<id>_accounts`, `<id>_facts`, `<id>_php` and
# `<id>_mysql` are the panel's own ways to list and read. P_EXPORT says how an account leaves:
# `stream`, the transfer's own export of it (stream_account), or `backup`, the panel's own
# backup tool (`<id>_backup`). Each list was read on a lab server of that panel (P_MEASURED
# says which); nothing here is guessed from another panel.

PANELS=(cpanel plesk hestia cyberpanel)
# Recognised and refused: no licensed server was there to read its layout from.
DIRECTADMIN=/usr/local/directadmin/directadmin

# What every panel brings and xPanel installs again from the system's own packages. A server
# keeps one web, mail, DNS, FTP and database stack: the old one goes before the new one comes.
STACK_SERVICES=(apache2 httpd nginx 'php*-fpm' mariadb mysql mysqld exim4 exim postfix dovecot
  named bind9 pdns vsftpd pure-ftpd pure-ftpd-mysql proftpd opendkim spamassassin spamd
  clamav-daemon clamav-freshclam)
STACK_PACKAGES_DEBIAN=(apache2 'apache2-*' 'libapache2-mod-*' nginx 'nginx-*' 'libnginx-mod-*'
  php 'php-*' 'php[0-9]*' mariadb-server 'mariadb-server-*' mariadb-client 'mariadb-client-*'
  mariadb-backup 'mariadb-plugin-*' 'mysql-server*' 'mysql-client*' exim4 'exim4-*' postfix
  'postfix-*' 'dovecot-*' bind9 'pdns-*' vsftpd pure-ftpd 'pure-ftpd-*' 'proftpd-*' opendkim
  opendkim-tools roundcube 'roundcube-*' phpmyadmin spamassassin clamav-daemon clamav-freshclam)
STACK_PACKAGES_RHEL=(httpd 'httpd-*' mod_ssl nginx 'nginx-*' php 'php-*' 'php[0-9]*' mariadb
  mariadb-server mariadb-server-utils mariadb-backup mariadb-errmsg mariadb-gssapi-server
  mariadb-common 'MariaDB-*' mysql-server exim postfix dovecot 'dovecot-*' bind bind-chroot
  pdns 'pdns-*' vsftpd pure-ftpd proftpd opendkim roundcubemail phpMyAdmin spamassassin clamd
  clamav-update)
STACK_CONFIG=(/etc/apache2 /etc/httpd /etc/nginx /etc/php /etc/php.d /etc/php-fpm.d /etc/php.ini
  /etc/mysql /etc/my.cnf /etc/my.cnf.d /etc/exim4 /etc/postfix /etc/dovecot /etc/bind
  /etc/named.conf /etc/powerdns /etc/pdns /etc/vsftpd.conf /etc/pure-ftpd /etc/proftpd
  /etc/opendkim /etc/opendkim.conf /etc/roundcube /etc/phpmyadmin /usr/share/phpmyadmin
  /etc/letsencrypt)
# Mail queues and logs of those servers. A package deletes them with itself when it is removed
# (read in the removal scripts on the lab servers), and a queue left in place would be taken up
# by the new mail server: they are moved aside before any package goes.
STACK_STATE=(/var/spool/postfix /var/spool/exim4 /var/spool/exim /var/log/exim4 /var/log/apache2
  /var/log/nginx /var/log/mysql '/var/log/mysql.*' /var/log/pure-ftpd /var/log/sw-cp-server)
# What serves or changes an account, stopped before the last backups are taken.
FREEZE_SERVICES=(apache2 httpd nginx lshttpd lsws openlitespeed exim4 exim postfix dovecot vsftpd
  pure-ftpd pure-ftpd-mysql proftpd cron crond)
# Server settings every capture keeps, beside the panel's own (P_SETTINGS).
COMMON_SETTINGS=(/etc/hostname /etc/hosts /etc/resolv.conf /etc/timezone /etc/sysctl.conf
  /etc/sysctl.d /etc/security/limits.conf /etc/security/limits.d /etc/iptables.rules
  /etc/iptables /etc/nftables.conf /etc/sysconfig/nftables.conf /etc/ufw /etc/firewalld
  /etc/fail2ban/jail.local /etc/fail2ban/jail.d)
# Database schemas that belong to a panel or to the database server, not to an account.
SYSTEM_SCHEMAS="'mysql','information_schema','performance_schema','sys','psa','apsc','cyberpanel','roundcube','roundcubemail','phpmyadmin','horde','leechprotect','cphulkd','eximstats','modsec','whmxfer'"
# What a backup's log says of a file that could not be put into it.
UNREAD_MARK='Permission denied|Cannot open|Cannot stat|Cannot read|file changed as we read it|Input/output error'

panel_cpanel() {
  P_LABEL="cPanel & WHM"
  P_MARKER=/usr/local/cpanel/cpanel
  P_VERSION_FILE=/usr/local/cpanel/version
  P_MEASURED="cPanel 11.138 on AlmaLinux 9.9"
  P_EXPORT=backup
  P_SERVICES=(cpanel cpanel-onboot cpanellogd cpdavd cpgreylistd cphulkd cpipv6 cpcleartaskqueue
    queueprocd tailwatchd dnsadmin p0f cpanel_php_fpm apache_php_fpm cpanelquotaonboot
    ipaliases securetmp smtpmailgidonly mailman fastmail comet-license-sync
    'ea-php*-php-fpm' 'imunify*' aibolit-resident 'wp-toolkit-*' sw-engine
    ea-podman-user-managers 'initialize_*_plugin')
  P_PACKAGES=('cpanel-*' 'ea-*' 'alt-*' 'imunify*' ai-bolit 'wp-toolkit*' 'sw-engine*'
    'plesk-lib*' plesk-lmlib)
  P_SOURCES=(/etc/yum.repos.d/EA4.repo /etc/yum.repos.d/cpanel-plugins.repo
    '/etc/yum.repos.d/MariaDB*.repo' '/etc/yum.repos.d/imunify*.repo'
    '/etc/yum.repos.d/alt-common-els*.repo' /etc/yum.repos.d/wp-toolkit-cpanel.repo)
  P_MOVE=(/usr/local/cpanel /var/cpanel /etc/cpanel /usr/local/apache /opt/cpanel /scripts
    /var/named /etc/exim.conf /etc/exim.conf.local /etc/exim.pl /etc/exim.pl.local
    /etc/valiases /etc/vdomainaliases /etc/vfilters /etc/localdomains /etc/remotedomains
    /etc/secondarymx /etc/userdomains /etc/trueuserdomains /etc/trueuserowners
    /etc/domainusers /etc/userdatadomains /etc/userdatadomains.json /etc/demousers
    /etc/chkserv.d /etc/wwwacct.conf /etc/cpupdate.conf /etc/cpspamd.conf
    '/etc/cron.d/cpanel*' /etc/cron.d/backup_jobs_helper '/etc/cron.d/comet_*'
    '/etc/cron.d/imunify-*' /etc/cron.d/wp-toolkit-update /etc/cron.d/mailman
    /etc/profile.d/cpanel-user-commands.sh /etc/profile.d/locallib.sh
    /etc/profile.d/locallib.csh /etc/sudoers.d/48-wp-toolkit
    '/etc/systemd/system/cpanel*.service' /etc/systemd/system/cpcleartaskqueue.service
    /etc/systemd/system/cpdavd.service /etc/systemd/system/cpgreylistd.service
    /etc/systemd/system/cphulkd.service /etc/systemd/system/cpipv6.service
    /etc/systemd/system/apache_php_fpm.service /etc/systemd/system/dnsadmin.service
    /etc/systemd/system/exim.service /etc/systemd/system/dovecot.service
    /etc/systemd/system/fastmail.service /etc/systemd/system/ipaliases.service
    /etc/systemd/system/mailman.service /etc/systemd/system/p0f.service
    /etc/systemd/system/queueprocd.service /etc/systemd/system/securetmp.service
    /etc/systemd/system/smtpmailgidonly.service /etc/systemd/system/spamd.service
    /etc/systemd/system/tailwatchd.service /etc/systemd/system/comet-license-sync.service
    '/etc/systemd/system/initialize_*_plugin.*' '/etc/logrotate.d/comet_*'
    /etc/logrotate.d/exim /etc/logrotate.d/modsecurity_logs /etc/logrotate.d/nscd_logs
    '/etc/logrotate.d/imunify*' '/etc/logrotate.d/wp-toolkit*' /etc/logrotate.d/sw-engine
    /etc/logrotate.d/webapp_health_sweep '/etc/logrotate.d/ea-php*' /opt/imunify360
    /var/imunify360 /home/virtfs)
  P_DATA=(/var/lib/mysql)
  P_USERS=(cpanel cpanelcabcache cpanellogin cpaneleximfilter cpaneleximscanner
    cpanelroundcube cpanelconnecttrack cpanelanalytics cpses cpanelphppgadmin
    cpanelphpmyadmin mailman mailnull wp-toolkit _imunify)
  P_SETTINGS=(/var/cpanel/cpanel.config /var/cpanel/packages /var/cpanel/features
    /var/cpanel/mainip /var/cpanel/resellers /var/cpanel/nameserverips.yaml
    /etc/wwwacct.conf /etc/exim.conf.localopts /etc/my.cnf /etc/ips /etc/nameserverips)
  P_UNMOUNT=/home/virtfs
  P_MONITOR=(tailwatchd) # its chkservd starts a stopped server again
  P_CRON_MARK='/usr/local/cpanel/|(^|[^[:alnum:]_./-])/scripts/|/var/cpanel/'
  P_MAILDIRS='/home/*/mail/*/*'
  P_MAILDIR_SUB=''
  P_FIREWALL_NOTE="cPanel's nftables tables that restrict outgoing mail are removed with it"
}
cpanel_accounts() {
  local f user
  for f in "$ROOT"/var/cpanel/users/*; do
    [[ -f "$f" ]] || continue
    user="${f##*/}"
    [[ "$user" == system ]] && continue
    printf '%s\t%s\t%s\n' "$user" "$user" "$(home_of "$user" "/home/$user")"
  done
}
cpanel_facts() {
  local user="$1" home f
  home="$(home_of "$user" "/home/$user")"
  sed -n 's/^DNS[0-9]*=\(.*\)$/domain\t\1/p' "$ROOT/var/cpanel/users/$user"
  for f in "$ROOT$home"/etc/*/passwd; do
    [[ -f "$f" ]] || continue
    f="${f%/passwd}"
    awk -F: -v d="${f##*/}" 'NF > 1 {print "mailbox\t" $1 "@" d}' "$f/passwd"
  done
  [[ -f "$ROOT/var/cpanel/databases/$user.json" ]] || return 0
  json_tool keys MYSQL/dbs < "$ROOT/var/cpanel/databases/$user.json" | sed 's/^/database\t/'
}
cpanel_php() { cat "$ROOT"/var/cpanel/userdata/*/* 2>/dev/null | grep -ao 'ea-php[0-9][0-9]' || true; }
cpanel_backup() { # pkgacct writes cpmove-<user>.tar.gz into the folder it is given.
  "$ROOT/usr/local/cpanel/scripts/pkgacct" --skipbwdata "$1" "$2" >&2 || return 1
  printf '%s\n' "$2/cpmove-$1.tar.gz"
}
cpanel_mysql() { "$(mysql_client)" --defaults-file="$ROOT/root/.my.cnf" "$@"; }
# cPanel keeps the system's own mail, FTP and PHP packages out of dnf with these names in the
# `exclude=` line of dnf.conf. They leave the line; what an administrator added to it stays.
CPANEL_DNF_EXCLUDES='bind-chroot dovecot* exim* filesystem p0f php* proftpd* pure-ftpd*'
cpanel_dnf_conf() { # the file given, without cPanel's names in its exclude= line
  awk -v own="$CPANEL_DNF_EXCLUDES" 'BEGIN {n = split(own, o, " "); for (i = 1; i <= n; i++) drop[o[i]] = 1}
    /^exclude=/ {
      sub(/^exclude=/, ""); kept = ""; n = split($0, t, /[ ,]+/)
      for (i = 1; i <= n; i++) if (t[i] != "" && !(t[i] in drop)) kept = kept (kept == "" ? "" : " ") t[i]
      if (kept != "") print "exclude=" kept
      next
    }
    {print}' "$1"
}
cpanel_dnf_conf_write() {
  local new
  new="$(cpanel_dnf_conf "$1")" || return 1
  cp -a -- "$1" "$1.bak.$(date -u +%Y%m%dT%H%M%SZ)" || return 1
  printf '%s\n' "$new" > "$1"
}
cpanel_retire() {
  local conf table
  for conf in /etc/dnf/dnf.conf /etc/yum.conf; do
    [[ -f "$ROOT$conf" && ! -L "$ROOT$conf" ]] || continue
    [[ "$(cpanel_dnf_conf "$ROOT$conf")" != "$(cat "$ROOT$conf")" ]] || continue
    run_step "let dnf install mail, FTP and PHP again: take cPanel's names out of exclude= in $conf (kept as it was in $conf.bak.<time>)" \
      cpanel_dnf_conf_write "$ROOT$conf"
  done
  for table in 'ip cpanel_smtp_restrict' 'ip6 cpanel_smtp_restrict'; do
    # shellcheck disable=SC2086
    nft list table $table > /dev/null 2>&1 || continue
    # shellcheck disable=SC2086
    run_step "remove cPanel's outgoing mail restriction ($table)" nft delete table $table
  done
}

panel_plesk() {
  P_LABEL="Plesk"
  P_MARKER=/usr/local/psa/version
  P_VERSION_FILE=/usr/local/psa/version
  P_MEASURED="Plesk Obsidian 18.0.83 on Ubuntu 24.04"
  P_EXPORT=stream
  P_SERVICES=(psa sw-cp-server sw-engine sw-collectd pc-remote plesk-task-manager
    plesk-web-socket plesk-ssh-terminal plesk-ext-monitoring-hcd 'plesk-php*-fpm'
    'imunify*' aibolit-resident fail2ban xinetd)
  P_PACKAGES=(plesk 'plesk-*' psa 'psa-*' 'sw-*' 'pp[0-9]*' 'imunify*' ai-bolit 'alt-*'
    'libplesk*' pum fail2ban)
  P_SOURCES=(/etc/apt/sources.list.d/plesk.list '/etc/apt/sources.list.d/plesk-*.list'
    '/etc/apt/sources.list.d/imunify*' /etc/apt/sources.list.d/alt-common-els.list
    '/etc/yum.repos.d/plesk*.repo' '/etc/yum.repos.d/imunify*.repo'
    '/etc/yum.repos.d/alt-common-els*.repo')
  P_MOVE=(/usr/local/psa /opt/psa /etc/psa /var/lib/psa /etc/sw /etc/sw-cp-server /etc/sw-engine
    /var/lib/plesk /opt/plesk /usr/lib/plesk-9.0 /var/named /etc/fail2ban /opt/imunify360
    /var/imunify360 '/etc/cron.d/plesk-*' '/etc/cron.d/imunify-*' /etc/logrotate.d/plesk
    '/etc/logrotate.d/plesk-*' '/etc/logrotate.d/sw-*' '/etc/logrotate.d/imunify*'
    /etc/logrotate.d/wp-toolkit-action-logs /etc/logrotate.d/mod_security
    /etc/logrotate.d/passenger /etc/profile.d/nodenv.sh /etc/profile.d/phpenv.sh)
  P_DATA=(/var/lib/mysql /var/www/vhosts /var/qmail)
  P_USERS=(psaadm sw-cp-server psaftp roundcube_sysuser plesk-ssh-terminal _imunify popuser
    mhandlers-user)
  P_SETTINGS=(/etc/psa/psa.conf /etc/sw-cp-server/conf.d /etc/mysql /etc/postfix/main.cf
    /etc/postfix/master.cf /etc/fail2ban/jail.local)
  P_UNMOUNT=''
  P_MONITOR=()
  P_CRON_MARK='/opt/psa/|/usr/local/psa/|imunify'
  P_MAILDIRS='/var/qmail/mailnames/*/*'
  P_MAILDIR_SUB='Maildir'
  P_FIREWALL_NOTE="Plesk's Fail2ban goes with it; its jails are kept in the server settings"
}
plesk_db() { "$ROOT/usr/sbin/plesk" db -Ne "$1"; }
plesk_accounts() {
  local rows name user
  rows="$("$ROOT/usr/sbin/plesk" bin subscription --list)" || return 1
  while IFS= read -r name; do
    [[ -n "$name" ]] || continue
    user="$(stat -c %U "$ROOT/var/www/vhosts/$name" 2>/dev/null || true)"
    printf '%s\t%s\t%s\n' "$name" "$user" "/var/www/vhosts/$name"
  done <<< "$rows"
}
plesk_facts() {
  local own="(select id from domains where name='$1')"
  plesk_db "select 'domain', name from domains where id=$own or webspace_id=$own"
  plesk_db "select 'database', db.name from data_bases db join domains d on d.id=db.dom_id where d.id=$own or d.webspace_id=$own"
  plesk_db "select 'mailbox', concat(m.mail_name,'@',d.name) from mail m join domains d on d.id=m.dom_id where m.postbox='true' and (d.id=$own or d.webspace_id=$own)"
}
plesk_php() { plesk_db "select distinct php_handler_id from hosting where php='true'" | grep -o 'php[0-9][0-9]' || true; }
plesk_mysql() { "$ROOT/usr/sbin/plesk" db "$@"; }

panel_hestia() {
  P_LABEL="HestiaCP"
  P_MARKER=/usr/local/hestia/conf/hestia.conf
  P_VERSION_FILE=/usr/local/hestia/conf/hestia.conf
  P_MEASURED="HestiaCP 1.10.11 on Ubuntu 22.04"
  P_EXPORT=stream
  P_SERVICES=(hestia hestia-iptables fail2ban)
  P_PACKAGES=(hestia 'hestia-*' fail2ban)
  P_SOURCES=(/etc/apt/sources.list.d/hestia.list /etc/apt/sources.list.d/apache2.list
    /etc/apt/sources.list.d/nginx.list /etc/apt/sources.list.d/php.list
    /etc/apt/sources.list.d/mariadb.list /etc/yum.repos.d/hestia.repo)
  P_MOVE=(/usr/local/hestia /etc/hestiacp /backup /etc/fail2ban /etc/profile.d/hestia.sh
    /etc/sudoers.d/hestiaweb /etc/logrotate.d/hestia
    '/etc/cron.d/hestia-*' /etc/iptables.rules /var/log/hestia)
  P_DATA=(/var/lib/mysql)
  P_USERS=(hestiaweb hestiamail)
  P_SETTINGS=(/usr/local/hestia/conf/hestia.conf /usr/local/hestia/data/packages
    /usr/local/hestia/data/firewall /usr/local/hestia/data/ips /etc/mysql
    /etc/exim4/exim4.conf.template /etc/exim4/smarthost.conf)
  P_UNMOUNT=''
  P_MONITOR=()
  P_CRON_MARK='/usr/local/hestia/'
  P_MAILDIRS='/home/*/mail/*/*'
  P_MAILDIR_SUB=''
  P_FIREWALL_NOTE="HestiaCP's iptables rules and Fail2ban go with it; its rule list is kept in the server settings"
}
hestia_accounts() {
  local d user
  for d in "$ROOT"/usr/local/hestia/data/users/*/; do
    [[ -f "${d}user.conf" ]] || continue
    d="${d%/}"
    user="${d##*/}"
    printf '%s\t%s\t%s\n' "$user" "$user" "$(home_of "$user" "/home/$user")"
  done
}
hestia_field() { sed -n "s/^.*\b$1='\([^']*\)'.*$/$2\t\1/p" "$3" 2>/dev/null || true; }
hestia_facts() {
  local base="$ROOT/usr/local/hestia/data/users/$1" f
  hestia_field DOMAIN domain "$base/web.conf"
  hestia_field DB database "$base/db.conf"
  for f in "$base"/mail/*.conf; do
    [[ -f "$f" ]] || continue
    f="${f##*/}"
    sed -n "s/^ACCOUNT='\([^']*\)'.*$/mailbox\t\1@${f%.conf}/p" "$base/mail/$f"
  done
}
hestia_php() { # A site's PHP is the version whose FPM holds its pool.
  local f
  for f in "$ROOT"/etc/php/*/fpm/pool.d/*.conf; do
    [[ -f "$f" && "${f##*/}" != www.conf && "${f##*/}" != dummy.conf ]] || continue
    f="${f#"$ROOT"/etc/php/}"
    printf 'php%s\n' "${f%%/*}"
  done
}
hestia_mysql() { "$(mysql_client)" --defaults-file="$ROOT/root/.my.cnf" "$@"; }

panel_cyberpanel() {
  P_LABEL="CyberPanel"
  P_MARKER=/usr/local/CyberCP/version.txt
  P_VERSION_FILE=/usr/local/CyberCP/version.txt
  P_MEASURED="CyberPanel 3.0 build 22 on Ubuntu 22.04"
  P_EXPORT=stream
  P_SERVICES=(lscpd lshttpd lsws openlitespeed fastapi_ssh_server gunicorn firewalld)
  P_PACKAGES=(openlitespeed 'lsphp*' 'ols-*' firewalld)
  P_SOURCES=(/etc/apt/sources.list.d/lst_debian_repo.list /etc/apt/sources.list.d/mariadb.sources
    /etc/apt/sources.list.d/mariadb.list /etc/yum.repos.d/litespeed.repo
    '/etc/yum.repos.d/MariaDB*.repo')
  P_MOVE=(/usr/local/CyberCP /usr/local/CyberPanel /usr/local/lsws /usr/local/lscp
    /etc/cyberpanel /usr/bin/cyberpanel '/etc/sudoers.d/cyberpanel-*'
    /etc/profile.d/cyberpanel.sh /etc/systemd/system/lscpd.service
    /etc/systemd/system/lshttpd.service /etc/systemd/system/lsws.service
    /etc/systemd/system/openlitespeed.service /etc/systemd/system/fastapi_ssh_server.service
    /root/.acme.sh /home/cyberpanel)
  P_DATA=(/var/lib/mysql /home/vmail)
  P_USERS=(cyberpanel lscpd lsadm vmail ftpuser)
  P_SETTINGS=(/etc/cyberpanel /usr/local/lsws/conf/httpd_config.conf /etc/mysql
    /etc/postfix/main.cf /etc/postfix/master.cf /etc/firewalld)
  P_UNMOUNT=''
  P_MONITOR=()
  P_CRON_MARK='/usr/local/CyberCP/|acme\.sh'
  P_MAILDIRS='/home/vmail/*/*'
  P_MAILDIR_SUB='Maildir'
  P_FIREWALL_NOTE="CyberPanel's firewalld is removed with it; its zones are kept in the server settings"
}
cyberpanel_db() { cyberpanel_mysql -Ne "$1" cyberpanel; }
cyberpanel_accounts() {
  local rows domain user
  rows="$(cyberpanel_db "select domain, externalApp from websiteFunctions_websites order by domain")" || return 1
  while IFS=$'\t' read -r domain user; do
    [[ -z "$domain" ]] || printf '%s\t%s\t%s\n' "$domain" "$user" "/home/$domain"
  done <<< "$rows"
}
cyberpanel_facts() {
  local own="(select id from websiteFunctions_websites where domain='$1')"
  say "domain	$1"
  cyberpanel_db "select 'domain', domain from websiteFunctions_childdomains where master_id=$own"
  cyberpanel_db "select 'database', dbName from databases_databases where website_id=$own"
  cyberpanel_db "select 'mailbox', u.email from e_users u join e_domains d on d.domain=u.emailOwner_id where d.domainOwner_id=$own"
}
cyberpanel_php() { cat "$ROOT"/usr/local/lsws/conf/vhosts/*/vhost.conf 2>/dev/null | grep -o 'lsphp[0-9][0-9]' || true; }
cyberpanel_mysql() { "$(mysql_client)" --defaults-file="$ROOT/root/.my.cnf" "$@"; }

# --- Small tools ---------------------------------------------------------------------------------

# JSON is read and written by python3, which every supported system ships; the shell never
# parses it. Paths are keys joined by `/` (an account name may hold a dot).
JSON_TOOL='
import json, os, sys
def load(p):
    try:
        with open(p) as f: d = json.load(f)
    except FileNotFoundError: return {}
    except ValueError: d = None
    if not isinstance(d, dict): sys.exit("convert-server: the conversion record %s cannot be read, and no step guesses what it held" % p)
    return d
def walk(d, path):  # the value at a path; * stands for every key, and gathers what is below each
    keys = [k for k in path.split("/") if k]
    for i, k in enumerate(keys):
        if k == "*":
            found = [walk(v, "/".join(keys[i + 1:])) for v in (d.values() if isinstance(d, dict) else [])]
            return [x for v in found if v is not None for x in (v if isinstance(v, list) else [v])]
        d = d.get(k) if isinstance(d, dict) else None
        if d is None: return None
    return d
def below(d, path):  # the object at a path, made on the way
    for k in [k for k in path.split("/") if k]: d = d.setdefault(k, {})
    return d
def text(v): return "" if v is None else "true" if v is True else "false" if v is False else str(v)
def show(v):
    if isinstance(v, (list, dict)):
        for x in v: print(x if isinstance(x, str) else json.dumps(x))
    elif v is not None: print(text(v))
def save(f, d):
    with open(f + ".new", "w") as o:
        json.dump(d, o, indent=1, sort_keys=True); o.write("\n"); o.flush(); os.fsync(o.fileno())
    os.replace(f + ".new", f)
def tsv(p):
    rows = {}
    try:
        for line in open(p):
            kind, name, *rest = (line.rstrip("\n").split("\t") + ["", ""])[:4]
            if kind: rows[(kind, name.lower())] = " ".join(x for x in rest if x)
    except FileNotFoundError: pass
    return rows
def compare(work):  # every answer taken before, beside the one taken after
    before, after = tsv(work + "/probe-before.tsv"), tsv(work + "/probe-after.tsv")
    return [{"kind": k[0], "name": k[1], "before": before[k], "after": after.get(k),
             "result": "not probed" if before[k] == "not probed" else "same" if before[k] == after.get(k) else "different"}
            for k in sorted(before)], os.path.exists(work + "/probe-after.tsv")
def summary(r):  # what the converter keeps of a backup the reader accepted
    plan = r.get("plan") or {}
    return {"username": (plan.get("account") or {}).get("username"),
            "domains": [d.get("name") for d in plan.get("domains") or []],
            "php": sorted({d["phpVersion"] for d in plan.get("domains") or [] if d.get("phpVersion")}),
            "databases": len(plan.get("databases") or []), "mailboxes": len(plan.get("mailboxes") or []),
            "cleanup": len(plan.get("cleanup") or []), "mailRouting": bool(plan.get("mail")),
            "notices": [{k: u.get(k) for k in ("tag", "code", "message")} for u in r.get("unmapped") or []]}
args = sys.argv[1:]
# `answer` first: standard input is what xwhmapi printed, and the command reads what the API
# returned, below "data". A refused or unanswered call ends here with the API own message.
answered = args[0] == "answer"
if answered: args = args[1:]
def given():
    if not answered: return json.load(sys.stdin)
    raw = sys.stdin.read()
    try: w = json.loads(raw)
    except ValueError: w = None
    if isinstance(w, dict) and "data" in w: return w["data"]
    e = w.get("error") if isinstance(w, dict) else None
    sys.exit((e.get("message") if isinstance(e, dict) else e) or raw.strip()[:300] or 1)
cmd, a = args[0], args[1:]
if cmd == "get": show(walk(load(a[0]), a[1]))
elif cmd == "pick":   # one value of the JSON given, or several on one line
    d = given()
    if len(a) == 1: show(walk(d, a[0]))
    else: print("\x1f".join(text(walk(d, k)) for k in a))
elif cmd == "keys": show(walk(given(), a[0]) or {})
elif cmd == "row":    # several values below one path of the record, on one line
    base = walk(load(a[0]), a[1]) or {}
    print("\x1f".join(text(walk(base, k)) for k in a[2:]))
elif cmd == "accounts":  # account, system user, home and backup file of every recorded account
    for n, v in sorted((load(a[0]).get("accounts") or {}).items()):
        print("\t".join([n, v.get("user") or "", v.get("home") or "", v.get("file") or ""]))
elif cmd == "set":
    d = load(a[0]); keys = [k for k in a[1].split("/") if k]
    below(d, "/".join(keys[:-1]))[keys[-1]] = a[2]
    save(a[0], d)
elif cmd == "fields":  # several values below one path: key=s:text, key=j:json, or key=r: for the
    d = load(a[0]); cur = below(d, a[1])  # summary of the reader answer on standard input
    for item in a[2:]:
        k, v = item.split("=", 1); keys = k.split("/")
        below(cur, "/".join(keys[:-1]))[keys[-1]] = summary(json.load(sys.stdin)) if v == "r:" else json.loads(v[2:]) if v.startswith("j:") else v[2:]
    save(a[0], d)
elif cmd == "add":    # more lines in a list, each once
    d = load(a[0]); keys = [k for k in a[1].split("/") if k]
    items = below(d, "/".join(keys[:-1])).setdefault(keys[-1], [])
    items.extend(v for v in a[2:] if v not in items)
    save(a[0], d)
elif cmd == "drop":
    d = load(a[0]); keys = [k for k in a[1].split("/") if k]
    (walk(d, "/".join(keys[:-1])) or {}).pop(keys[-1], None)
    save(a[0], d)
elif cmd == "php":    # what xPanel says of its PHP versions: state, revision, installed, installable
    v = given()
    print("\x1f".join([text(v.get("state")), text(v.get("revision")),
                       " ".join(r.get("version") or "" for r in v.get("versions") or [] if r.get("fpmInstalled")),
                       " ".join(v.get("installable") or [])]))
elif cmd == "record":  # one import record out of the list; nothing while it is in a state named
    for rec in given().get("cpanelImports") or []:
        if rec.get("id") != a[0]: continue
        if rec.get("state") not in a[1:]:  # its state and revision, then what is kept of it
            keep = {k: rec.get(k) for k in ("id", "state", "error", "unmapped")}
            keep["result"] = {k: v for k, v in (rec.get("result") or {}).items() if not k.startswith("_")}
            print("\x1f".join([text(rec.get("state")), text(rec.get("revision")), json.dumps(keep)]))
        break
    else: print("\x1f".join(["gone", "", "{}"]))
elif cmd == "imported":  # writes an import record that says the account arrived; else its reason, and 3
    rec = json.load(sys.stdin)
    if rec.get("state") != "imported":
        print(rec.get("error") or "xPanel left the import in the state %s" % rec.get("state")); sys.exit(3)
    d = load(a[0])
    below(d, "accounts/" + a[1]).update({"import": "done", "importReason": "", "result": rec.get("result"),
                                         "importNotices": rec.get("unmapped") or []})
    save(a[0], d)
elif cmd == "count-sql":  # one count a table. A name is data, never SQL: its backticks are doubled
    quote = lambda h: "`" + bytes.fromhex(h).decode(errors="replace").replace("`", "``") + "`"
    for line in sys.stdin:
        schema, _, table = line.rstrip("\n").partition("\t")
        if schema and table: print("select %s%s%s, count(*) from %s.%s;" % (chr(39), schema, chr(39), quote(schema), quote(table)))
elif cmd == "count-rows":  # T lines name each table, C lines hold one count: one row a database
    tables, counted, rows = {}, {}, {}
    for line in sys.stdin:
        tag, schema, value = (line.rstrip("\n").split("\t") + ["", ""])[:3]
        if not schema: continue
        if tag == "T": tables[schema] = tables.get(schema, 0) + bool(value)
        elif value.isdigit(): counted[schema] = counted.get(schema, 0) + 1; rows[schema] = rows.get(schema, 0) + int(value)
    for schema in sorted(tables):
        name = bytes.fromhex(schema).decode(errors="replace")
        # A table that could not be counted leaves no sum to compare.
        if counted.get(schema, 0) == tables[schema]: print("db\t%s\t%d tables\t%d rows" % (name, tables[schema], rows.get(schema, 0)))
        else: print("db\t%s\tnot probed" % name)
elif cmd == "differences":  # how many answers differ from before; the comparison step is recorded as that
    n = sum(r["result"] == "different" for r in compare(a[1])[0])
    d = load(a[0]); below(d, "steps")["probe"] = "differs" if n else "done"
    save(a[0], d); print(n)
elif cmd == "report":
    state, work = load(a[0]), a[1]
    rows, compared = compare(work)
    accounts = state.get("accounts") or {}
    out = {"panel": state.get("panel"), "panelVersion": state.get("panelVersion"), "os": state.get("os"),
           "steps": state.get("steps") or {}, "notices": state.get("notices") or [],
           "removedJobs": state.get("removedJobs") or [], "compared": compared,
           "differences": [r for r in rows if compared and r["result"] == "different"],
           "notProbed": [r for r in rows if r["result"] == "not probed"],
           "accounts": {n: {k: a.get(k) for k in ("capture", "file", "bytes", "reason", "unread", "import",
                                                   "importReason", "result", "importNotices", "read")}
                        for n, a in accounts.items()}}
    save(work + "/report.json", out)
    p = print
    p("xPanel conversion of %s %s on %s" % (state.get("panelLabel") or out["panel"], out["panelVersion"] or "", out["os"]))
    p("\nSteps")
    for s in ("survey", "capture", "retire", "update", "install", "tidy", "php", "import", "probe"):
        p("  %-8s %s" % (s, out["steps"].get(s, "not run")))
    p("\nAccounts")
    for n in sorted(accounts):
        a = accounts[n]; r = a.get("read") or {}
        p("  %-32s backup %-7s import %-8s %d domains, %d databases, %d mailboxes" % (
            n, a.get("capture", "none"), a.get("import", "not run"),
            len(r.get("domains") or []), r.get("databases") or 0, r.get("mailboxes") or 0))
        for why in (a.get("reason"), a.get("importReason")):
            if why: p("      reason: %s" % why)
        if a.get("unread"):
            p("      NOT IN THE BACKUP: some files could not be read (%d messages); they stay in the old home. See %s/accounts/%s.log"
              % (a["unread"], work, n))
        for u in (a.get("importNotices") or r.get("notices") or []):
            p("      %s: %s" % (u.get("tag"), u.get("message")))
    if out["removedJobs"]:
        p("\nTaken out of the schedule of root (the whole schedule as it was: %s/old-panel/root-crontab)" % work)
        for line in out["removedJobs"]: p("  %s" % line)
    if out["notices"]:
        p("\nNotices")
        for n in out["notices"]: p("  - %s" % n)
    p("\nComparison with the server before")
    if not compared: p("  not compared: the import has not finished")
    else:
        for kind, label in (("site", "site answers"), ("mail", "mailbox counts"), ("db", "database counts")):
            mine = [r["result"] for r in rows if r["kind"] == kind]
            p("  %-15s %d the same, %d different, %d not probed" % (label, mine.count("same"), mine.count("different"), mine.count("not probed")))
        for r in out["differences"]:
            p("  DIFFERENT %s %s: before %s, now %s" % (r["kind"], r["name"], r["before"] or "absent", r["after"] or "absent"))
    for r in out["notProbed"]:
        p("  NOT PROBED %s %s: the server before gave no answer to compare with" % (r["kind"], r["name"]))
    p("\nWritten to %s/report.json" % work)
'
json_tool() { python3 -I -S -c "$JSON_TOOL" "$@"; }
# The record of the conversion. A write that fails ends the run, and so does a record that
# cannot be read: each step reads it before it decides anything (`|| exit 1` where it does).
unwritten() { die "the conversion record could not be written ($STATE): nothing more was done"; }
state_get() { [[ ! -f "$STATE" ]] || json_tool get "$STATE" "$1"; }
state_set() { json_tool set "$STATE" "$1" "$2" || unwritten; }
state_fields() { json_tool fields "$STATE" "$@" || unwritten; }
# Said now and kept for the report, whenever that is printed.
notice() { local line; for line in "$@"; do note "$line"; done; json_tool add "$STATE" notices "$@" || unwritten; }

home_of() { local h; h="$(awk -F: -v u="$1" '$1 == u {print $6}' "$ROOT/etc/passwd" 2>/dev/null)"; printf '%s\n' "${h:-$2}"; }
mysql_client() { command -v mariadb || command -v mysql || die "no MariaDB client on this server"; }
present() { [[ -e "$1" || -L "$1" ]]; }

# Installed packages whose names match the given patterns, one a line.
installed() {
  (($# > 0)) || return 0
  if [[ "$OS_FAMILY" == debian ]]; then
    # The second letter is the state; the first is the wish (a panel may hold its packages: "hi").
    dpkg-query -W -f='${db:Status-Abbrev}\t${Package}\n' "$@" 2>/dev/null | awk 'substr($1, 2, 1) != "n" {print $2}' | sort -u
  else
    rpm -qa --qf '%{NAME}\n' "$@" 2>/dev/null | sort -u
  fi
}
# Service units present on this system that match the given names or patterns. No name, no
# unit: an empty list never means every service.
units() {
  (($# > 0)) || return 0
  local -a patterns=("${@/%/.service}")
  {
    systemctl list-unit-files --type=service --no-legend "${patterns[@]}" 2>/dev/null || true
    systemctl list-units --type=service --all --no-legend --plain "${patterns[@]}" 2>/dev/null || true
  } | awk '$1 ~ /\.service$/ && $2 != "alias" && $2 != "not-found" {print $1}' | sort -u
}
php_version() { sed -n 's/^.*\([5-9]\)\.\{0,1\}\([0-9]\)$/\1.\2/p' <<< "$1"; }

# --- What is here --------------------------------------------------------------------------------

OS_ID='' OS_VERSION='' OS_NAME='' OS_FAMILY='' OS_REFUSAL=''
read_os() {
  local k v
  while IFS='=' read -r k v; do
    v="${v%\"}"; v="${v#\"}"
    case "$k" in ID) OS_ID="$v" ;; VERSION_ID) OS_VERSION="$v" ;; PRETTY_NAME) OS_NAME="$v" ;; esac
  done < <(grep -E '^(ID|VERSION_ID|PRETTY_NAME)=' "$ROOT/etc/os-release" 2>/dev/null || true)
  # The systems scripts/install.sh installs on.
  case "$OS_ID" in
    ubuntu)
      OS_FAMILY=debian
      [[ "$OS_VERSION" == 22.04 || "$OS_VERSION" == 24.04 || "$OS_VERSION" == 26.04 ]] || OS_REFUSAL="xPanel installs on Ubuntu 22.04, 24.04 and 26.04, not on ${OS_NAME:-Ubuntu $OS_VERSION}" ;;
    debian)
      OS_FAMILY=debian
      [[ "$OS_VERSION" == 12 || "$OS_VERSION" == 13 ]] || OS_REFUSAL="xPanel installs on Debian 12 and 13, not on ${OS_NAME:-Debian $OS_VERSION}" ;;
    centos | almalinux | rocky)
      OS_FAMILY=rhel
      [[ "${OS_VERSION%%.*}" == 9 || "${OS_VERSION%%.*}" == 10 || ("${OS_VERSION%%.*}" == 8 && "$OS_ID" != centos) ]] || OS_REFUSAL="xPanel installs on Enterprise Linux 9 and 10, and on 8 of AlmaLinux and Rocky Linux, not on ${OS_NAME:-$OS_ID $OS_VERSION}" ;;
    *)
      OS_FAMILY=debian
      [[ -f "$ROOT/etc/debian_version" ]] || OS_FAMILY=rhel
      OS_REFUSAL="xPanel does not install on ${OS_NAME:-this system} (Ubuntu 22.04, 24.04 and 26.04, Debian 12 and 13, AlmaLinux and Rocky Linux 8, 9 and 10, CentOS Stream 9 and 10)" ;;
  esac
}

PANEL='' FOUND=()
detect_panel() {
  local p
  FOUND=()
  for p in "${PANELS[@]}"; do
    "panel_$p"
    [[ -e "$ROOT$P_MARKER" ]] && FOUND+=("$p")
  done
  [[ ! -e "$ROOT$DIRECTADMIN" ]] || FOUND+=(directadmin)
  PANEL="${FOUND[0]:-}"
  case "$PANEL" in
    '') ;;
    directadmin) P_LABEL=DirectAdmin ;;
    *) "panel_$PANEL" ;;
  esac
}
panel_version() {
  case "$PANEL" in
    hestia) sed -n "s/^VERSION='\([^']*\)'.*$/\1/p" "$ROOT$P_VERSION_FILE" ;;
    cyberpanel) json_tool pick version < "$ROOT$P_VERSION_FILE" 2>/dev/null || true ;;
    *) awk 'NR == 1 {print $1}' "$ROOT$P_VERSION_FILE" 2>/dev/null || true ;;
  esac
}

# Why this server cannot be converted, one reason a line; nothing when it can.
refusals() {
  [[ -n "$ROOT" || "$(id -u)" == 0 ]] || say "run this as root"
  command -v python3 > /dev/null || say "python3 is missing: install the system's python3 package"
  [[ ! -e "$ROOT/opt/xpanel/current" ]] || say "xPanel is already installed on this server"
  ((${#FOUND[@]} > 0)) || say "no control panel was found here: install xPanel with scripts/install.sh"
  ((${#FOUND[@]} < 2)) || say "more than one control panel is installed (${FOUND[*]}): remove the one that is not in use first"
  [[ -z "$OS_REFUSAL" ]] || say "$OS_REFUSAL"
  local virt
  virt="$(systemd-detect-virt --container 2>/dev/null || true)"
  [[ -z "$virt" || "$virt" == none ]] || say "this is a container ($virt): xPanel needs a machine or a virtual machine with its own kernel"
  [[ "$PANEL" != directadmin ]] || say "DirectAdmin is recognised and not converted: its layout was not read on a licensed server. Move its accounts to an xPanel server from xWHM (Transfers) instead"
}

ACCOUNTS=() # account <TAB> system user <TAB> home
# From the panel while it is here. A list that cannot be read is an error, never an empty server.
list_accounts() {
  local rows
  ACCOUNTS=()
  rows="$("${PANEL}_accounts" 2>/dev/null)" || return 1
  [[ -z "$rows" ]] || mapfile -t ACCOUNTS <<< "$rows"
}
# From the record once the panel is being retired.
recorded_accounts() {
  local rows
  ACCOUNTS=()
  rows="$(json_tool accounts "$STATE" | cut -f 1-3)" || return 1
  [[ -z "$rows" ]] || mapfile -t ACCOUNTS <<< "$rows"
}
is_account() { local line; for line in "${ACCOUNTS[@]}"; do [[ "${line%%$'\t'*}" != "$1" ]] || return 0; done; return 1; }
# What the panel says every account holds, as `kind <TAB> name` rows: domain, database, mailbox.
FACTS=''
read_facts() {
  local line
  FACTS="$(for line in "${ACCOUNTS[@]}"; do "${PANEL}_facts" "${line%%$'\t'*}" 2>/dev/null || exit 1; done)"
}
names() { awk -F'\t' -v kind="$1" '$1 == kind && !seen[$2]++ {print $2}' <<< "$FACTS"; }
nearest() { local p="$1"; while [[ ! -e "$p" ]]; do p="$(dirname "$p")"; done; printf '%s\n' "$p"; }
disk_kb() { (($# > 0)) || { echo 0; return 0; }; { du -sk "$@" 2>/dev/null || true; } | awk '{s += $1} END {print s + 0}'; }

# The system's own folders: never moved, whatever a panel's files or an account's home say.
system_path() {
  case "$1" in
    / | /bin | /boot | /dev | /etc | /home | /lib | /lib64 | /media | /mnt | /opt | /proc | /root | /run | /sbin | /snap | /srv | /sys | /tmp | /usr | /usr/bin | /usr/lib | /usr/lib64 | /usr/local | /usr/sbin | /usr/share | /var | /var/cache | /var/lib | /var/log | /var/mail | /var/spool | /var/www) return 0 ;;
  esac
  return 1
}
MOUNTED=() # every mount point, from the kernel's own list
read_mounts() { mapfile -t MOUNTED < <(awk '{m = $2; gsub(/\\040/, " ", m); print m}' "$MOUNTS" 2>/dev/null || true); }
# The mount points at a path or below it.
mounted_at() { local m; for m in "${MOUNTED[@]}"; do [[ "$m" != "$1" && "$m" != "$1"/* ]] || printf '%s\n' "$m"; done; }

# Why the conversion cannot start now, one reason a line: what it would move and who can sign
# in when the old panel's users are gone. Reads only; the survey and `convert` both ask.
obstacles() {
  local kind path m below me
  read_mounts
  while IFS=$'\t' read -r kind path; do
    if system_path "$path"; then
      say "$path would be moved with the old panel, and it is a folder of the system itself: correct what names it in $P_LABEL first"
      continue
    fi
    [[ -w "$ROOT${path%/*}/" ]] || say "$path cannot be moved aside: the filesystem it is on cannot be written"
    below=''
    while IFS= read -r m; do
      if [[ "$m" == "$ROOT$path" ]]; then
        say "$path is a mount point, and a mounted filesystem cannot be moved aside: unmount it for the conversion, or move the accounts to an xPanel server from xWHM (Transfers)"
      elif [[ -z "$P_UNMOUNT" || "$m" != "$ROOT$P_UNMOUNT"/* ]]; then
        below="$m" # what is below P_UNMOUNT the conversion unmounts itself
      fi
    done < <(mounted_at "$ROOT$path")
    [[ -z "$below" ]] || say "${below#"$ROOT"} is mounted below $path, which the conversion moves and 'forget' deletes: unmount it first"
  done < <(retire_paths)
  # Whoever starts this must still get in when the old panel's users are gone.
  me="${SUDO_USER:-$(logname 2>/dev/null || true)}"
  if [[ -n "$me" && "$me" != root ]]; then
    ! grep -qx "$me" <<< "$(retire_users)" \
      || say "you are signed in as $me, a user of the old panel that the conversion removes: sign in as root with a key"
  else
    # As root, or with nobody to name (a systemd unit): root itself must have a way back in.
    grep -qE '^[^#[:space:]]' "$ROOT/root/.ssh/authorized_keys" 2>/dev/null \
      || say "root has no key to sign in with (/root/.ssh/authorized_keys): the users of the old panel are removed, so put your key there first"
    [[ "$(sshd -T 2>/dev/null | awk '$1 == "permitrootlogin" {print $2}')" != no ]] \
      || say "root may not sign in over SSH here (PermitRootLogin no): allow it with a key for the conversion"
  fi
}

survey() {
  read_os
  detect_panel
  local refused version
  mapfile -t refused < <(refusals)
  say "Server    ${OS_NAME:-unknown system}"
  if [[ -z "$PANEL" ]]; then
    say "Panel     none found"
  elif [[ "$PANEL" == directadmin ]]; then
    say "Panel     $P_LABEL"
  else
    version="$(panel_version)"
    say "Panel     $P_LABEL ${version:-unknown version}"
    list_accounts || refused+=("the accounts of $P_LABEL could not be listed: its own tools do not answer")
    say ""
    say "Accounts (${#ACCOUNTS[@]})"
    printf '  %-32s %8s %10s %10s %10s\n' name domains databases mailboxes "disk MiB"
    local line name user home facts used=0 kb stage=0
    local -a dbs
    for line in "${ACCOUNTS[@]}"; do
      IFS=$'\t' read -r name user home <<< "$line"
      facts="$("${PANEL}_facts" "$name" 2>/dev/null || true)"
      mapfile -t dbs < <(sed -n "s|^database\t|$ROOT/var/lib/mysql/|p" <<< "$facts")
      kb="$(disk_kb "${dbs[@]}")"
      ((kb < stage)) || stage=$kb
      kb="$(disk_kb "$ROOT$home")"
      used=$((used + kb))
      printf '  %-32s %8s %10s %10s %10s\n' "$name" "$(grep -c '^domain' <<< "$facts" || true)" \
        "$(grep -c '^database' <<< "$facts" || true)" "$(grep -c '^mailbox' <<< "$facts" || true)" "$((kb / 1024))"
    done
    local data free need
    data="$(disk_kb "${P_DATA[@]/#/$ROOT}")"
    [[ "$PANEL" != plesk ]] || used=0 # its sites are inside P_DATA
    free="$(df -Pk "$(nearest "$WORK")" | awk 'NR == 2 {print $4}')"
    # Each account is on the disk three times while it is converted: as it was (kept until
    # `forget`), as its backup (one compressed archive) and as its new copy. While a backup is
    # taken, the dumps of that account's databases wait beside it: the largest account's count.
    need=$(((used + data) * 2 + stage))
    say ""
    say "Space     the accounts hold $(((used + data) / 1024)) MiB; their backups and new copies, with the database dumps of the largest, need about $((need / 1024)) MiB; $((free / 1024)) MiB are free"
    ((need < free)) || refused+=("not enough free space to convert in place: $((need / 1024)) MiB needed, $((free / 1024)) MiB free. Install xPanel on another server and move the accounts to it from xWHM (Transfers, server to server), which needs no room here")

    say ""
    say "PHP"
    local v
    local -a used_php
    mapfile -t used_php < <("${PANEL}_php" | while read -r v; do php_version "$v"; done | sort -uV)
    for v in "${used_php[@]}"; do note "PHP $v is in use"; done
    ((${#used_php[@]} > 0)) || note "no site names a PHP version"
    note "xPanel installs each version it builds for this system, once it is installed and can say which. The sites of any other version run on the nearest one, and the report names it"

    say ""
    say "Convert will stop and remove (kept in $WORK until 'forget')"
    local -a stop
    mapfile -t stop < <(units "${P_SERVICES[@]}" "${STACK_SERVICES[@]}")
    note "${#stop[@]} services: ${stop[*]%.service}"
    note "$(retire_packages | wc -l) packages of $P_LABEL and of its web, mail, DNS, FTP and database servers"
    note "$(retire_paths | wc -l) folders and files of the old panel and its servers, moved, never deleted"
    note "the accounts' homes, the database folder and the mail folders, moved, never deleted"
    note "$P_FIREWALL_NOTE"
    [[ "$(docker ps -q 2>/dev/null | wc -l)" == 0 ]] || note "containers run on this server: xPanel leaves them and their ports as they are"
    mapfile -t -O "${#refused[@]}" refused < <(obstacles)
    say ""
    say "Facts about $P_LABEL here come from: $P_MEASURED"
  fi
  say ""
  if ((${#refused[@]} > 0)); then
    say "This server cannot be converted:"
    local r
    for r in "${refused[@]}"; do note "$r"; done
    return 2
  fi
  say "This server can be converted. Take a snapshot of the machine first if its host offers one."
  say "Next: $0 capture"
}

# --- Capture -------------------------------------------------------------------------------------

# One step at a time. The step runs again under flock, which closes the lock before it starts
# the step (-o): nothing that the step starts can inherit the lock and hold it after the run.
RUN=()
alone() {
  [[ -z "${XPANEL_CONVERT_LOCKED:-}" ]] || return 0
  local status=0
  mkdir -p "${LOCK%/*}"
  XPANEL_CONVERT_LOCKED=1 flock -n -o -E 75 "$LOCK" bash "${BASH_SOURCE[0]}" "${RUN[@]}" || status=$?
  ((status != 75)) || die "another step of the conversion is running on this server: wait for it to end"
  exit "$status"
}

# Refuses unless the survey passes; sets the panel and the account list. Writes nothing.
check() {
  read_os
  detect_panel
  local refused
  mapfile -t refused < <(refusals)
  ((${#refused[@]} == 0)) || die "${refused[0]} (run '$0 survey' for the whole list)"
  [[ -x "$READER" ]] || die "the backup reader is missing: $READER. Run this script from an extracted xPanel release"
  list_accounts || die "the accounts of $P_LABEL could not be listed: its own tools do not answer"
}
ready() {
  check
  mkdir -p "$WORK/accounts" "$WORK/server" "$WORK/old-panel" "$WORK/data"
  chmod 700 "$WORK"
  state_fields / "panel=s:$PANEL" "panelLabel=s:$P_LABEL" "panelVersion=s:$(panel_version)" "os=s:${OS_NAME:-$OS_ID $OS_VERSION}" \
    steps/survey=s:done
}

# The transfer's own export of one account (xpanel-agent panel-stream-script), as a transfer runs
# it on a source server: one gzip tar of the account's settings in its panel's backup layout,
# fresh dumps of its databases with their routines and events, and its files as they lie. It
# takes what the panel's own backup leaves out (a suspended account, CyberPanel's forwarders,
# FTP accounts, jobs and child-domain mail) and stages only the settings and the dumps. Its
# private folder holds a database sign-in while it runs and goes with the run, however that
# ends. Its `log` is the account's log.
stream_account() ( # the account, the folder for its archive; prints the archive
  file="$2/$PANEL-$1.tar.gz"
  rm -rf -- "$WORK"/.stream.* # of a run that was killed; one step runs at a time
  dir="$(mktemp -d "$WORK/.stream.XXXXXX")" || exit 1
  trap 'cat -- "$dir/log" >&2 2>/dev/null; rm -rf -- "$dir" "$file.part"' EXIT
  trap 'exit 130' INT TERM HUP
  # Called where a failure is tested, so errexit is off here: each failure ends it in so many words.
  "$READER" panel-stream-script | nice -n 19 ionice -c 3 bash -s -- "$PANEL" "$1" "$dir" 0 > "$file.part" || exit 1
  mv -- "$file.part" "$file" || exit 1
  printf '%s\n' "$file"
)
capture_account() {
  local name="$1" user="$2" home="$3" file out unread earlier="${EARLIER[$1]:-}" take="${PANEL}_backup"
  [[ "$P_EXPORT" == backup ]] || take=stream_account
  say "Backing up $name"
  if ! file="$("$take" "$name" "$WORK/accounts" 2> "$WORK/accounts/$name.log")" || [[ ! -s "$file" ]]; then
    state_fields "accounts/$name" "user=s:$user" "home=s:$home" capture=s:failed \
      "reason=s:the backup could not be made: $(tail -n 1 "$WORK/accounts/$name.log" | cut -c1-300)"
    note "FAILED: see $WORK/accounts/$name.log"
    return 1
  fi
  chown 0:0 "$file" 2>/dev/null || true
  chmod 600 "$file"
  # The backup made before this one is the converter's own file, and this one takes its place.
  [[ -z "$earlier" || "$earlier" == "${file##*/}" ]] || rm -f -- "$WORK/accounts/$earlier"
  if ! out="$("$READER" read-backup "$file" 2>&1)"; then
    # One line: the reader may quote bytes of the archive after it.
    out="$(head -n 1 <<< "$out" | cut -c1-300)"
    state_fields "accounts/$name" "user=s:$user" "home=s:$home" capture=s:failed "file=s:${file##*/}" \
      "reason=s:the backup is not readable: $out"
    note "FAILED: the backup is not readable: $out"
    return 1
  fi
  # What the backup could not read is in no backup: say so, never pass it over.
  unread="$(grep -cE "$UNREAD_MARK" "$WORK/accounts/$name.log" || true)"
  state_fields "accounts/$name" "user=s:$user" "home=s:$home" capture=s:done reason=s: "unread=j:${unread:-0}" \
    "file=s:${file##*/}" "bytes=j:$(stat -c %s "$file")" read=r: <<< "$out"
  note "readable: ${file##*/}, $(($(stat -c %s "$file") / 1048576)) MiB"
  ((${unread:-0} == 0)) || note "NOT IN THE BACKUP: some files could not be read ($unread messages); see $WORK/accounts/$name.log"
}

capture_settings() {
  local dest="$WORK/server" p
  mkdir -p "$dest/files" "$dest/firewall"
  for p in "${COMMON_SETTINGS[@]}" "${P_SETTINGS[@]}"; do
    [[ -e "$ROOT$p" ]] && cp -a --parents "$ROOT$p" "$dest/files/" 2>/dev/null || true
  done
  crontab -l > "$dest/root-crontab" 2>/dev/null || true
  systemctl list-unit-files --type=service --state=enabled --no-legend > "$dest/enabled-services" 2>/dev/null || true
  if [[ "$OS_FAMILY" == debian ]]; then dpkg-query -W > "$dest/packages" 2>/dev/null || true
  else rpm -qa | sort > "$dest/packages" 2>/dev/null || true; fi
  iptables-save > "$dest/firewall/iptables" 2>/dev/null || true
  ip6tables-save > "$dest/firewall/ip6tables" 2>/dev/null || true
  nft list ruleset > "$dest/firewall/nftables" 2>/dev/null || true
  ufw status verbose > "$dest/firewall/ufw" 2>/dev/null || true
  firewall-cmd --list-all-zones > "$dest/firewall/firewalld" 2>/dev/null || true
  find "$dest" -type f -empty -delete
}

# Backs up every account, or the named ones, and keeps the server's settings. Fails when an
# account has no readable backup; WITHOUT says how many.
WITHOUT=0
declare -A EARLIER=() # the backup file the record holds for each account, from an earlier run
take_backups() {
  local line name user home
  WITHOUT=0
  EARLIER=()
  while IFS=$'\t' read -r name user home line; do
    [[ -z "$name" ]] || EARLIER[$name]="$line"
  done < <(json_tool accounts "$STATE")
  (($# > 0)) || state_set steps/capture running
  for line in "${ACCOUNTS[@]}"; do
    IFS=$'\t' read -r name user home <<< "$line"
    (($# == 0)) || [[ " $* " == *" $name "* ]] || continue
    capture_account "$name" "$user" "$home" || WITHOUT=$((WITHOUT + 1))
  done
  for name in "$@"; do
    is_account "$name" || { note "no account named $name on this server"; WITHOUT=$((WITHOUT + 1)); }
  done
  if (($# == 0)); then
    # An account that the panel no longer lists is never converted from a backup made earlier.
    for name in $(printf '%s\n' "${!EARLIER[@]}" | sort); do
      is_account "$name" && continue
      [[ -z "${EARLIER[$name]}" ]] || rm -f -- "$WORK/accounts/${EARLIER[$name]}"
      json_tool drop "$STATE" "accounts/$name" || unwritten
      notice "$name is no longer an account of $P_LABEL: it was taken out of the conversion, with the backup made of it earlier"
    done
    ((WITHOUT == 0)) && state_set steps/capture "done" || state_set steps/capture failed
  fi
  capture_settings
  ((WITHOUT == 0))
}

capture() {
  alone
  local retiring
  retiring="$(state_get steps/retire)" || exit 1
  [[ -z "$retiring" ]] || die "the old panel is already being retired: run '$0 convert' to go on"
  ready
  local complete=1
  take_backups "$@" || complete=0
  read_facts || die "what the accounts of $P_LABEL hold could not be listed: its own tools do not answer"
  probe_before_sites
  probe_before_data
  ((complete)) || die "$WITHOUT account(s) have no readable backup; nothing else was changed. Fix the cause and run capture again"
  say "Backups are in $WORK/accounts, the server's settings in $WORK/server."
}

# --- Comparison ----------------------------------------------------------------------------------
#
# One row a site, a mailbox and a database: `kind <TAB> name <TAB> answer`. Before, the lists
# hold what the panel says it serves; an answer that could not be taken is "not probed" and is
# reported as that, never passed off as no difference.

site_answer() {
  local address code=000
  # Some panels' web servers listen on the server's own address only: ask each in turn.
  for address in $(hostname -I 2>/dev/null || true) 127.0.0.1; do
    [[ "$address" != *:* ]] || continue
    code="$(curl -s -k -L --max-redirs 3 -o /dev/null --connect-timeout 5 -m 20 -w '%{http_code} after %{num_redirects} redirects' \
      --resolve "$1:80:$address" --resolve "$1:443:$address" "http://$1/" 2>/dev/null < /dev/null || true)"
    [[ "${code:=000}" == 000* ]] || break
  done
  printf '%s\n' "$code"
}
probe_sites() { # the domains on standard input, into the file given
  local domain
  while IFS= read -r domain; do
    [[ -z "$domain" ]] || printf 'site\t%s\t%s\n' "$domain" "$(site_answer "$domain")" >> "$1"
  done
}
probe_mail() { # $1 file, $2 the mailboxes' folders, $3 the folder below each that holds the mail
  local dir domain
  # shellcheck disable=SC2086
  for dir in $ROOT$2; do
    domain="${dir%/*}"
    domain="${domain##*/}"
    [[ -d "$dir/$3" && "$domain" == *.* ]] || continue
    printf 'mail\t%s@%s\t%s\n' "${dir##*/}" "$domain" \
      "$(find "$dir/$3" -type f \( -path '*/cur/*' -o -path '*/new/*' \) | wc -l)" >> "$1"
  done
}
probe_databases() { # $1 file; the rest is the database client with its sign-in
  local out="$1" tables counts
  shift
  tables="$("$@" -Ne "select hex(s.schema_name), hex(ifnull(t.table_name, '')) from information_schema.schemata s left join information_schema.tables t on t.table_schema = s.schema_name and t.table_type = 'BASE TABLE' where s.schema_name not in ($SYSTEM_SCHEMAS)" 2>/dev/null)" || return 0
  counts="$(json_tool count-sql <<< "$tables" | "$@" -N --force 2>/dev/null || true)"
  { sed 's/^/T\t/' <<< "$tables"; sed 's/^/C\t/' <<< "$counts"; } | json_tool count-rows >> "$out"
}
# A name the panel lists and the probe has no row for could not be asked: one row says so.
unanswered() { # $1 kind; the names on standard input
  local name
  while IFS= read -r name; do
    awk -F'\t' -v kind="$1" -v name="$name" 'BEGIN {name = tolower(name)} $1 == kind && tolower($2) == name {found = 1} END {exit !found}' "$WORK/probe-before.tsv" \
      || printf '%s\t%s\tnot probed\n' "$1" "$name" >> "$WORK/probe-before.tsv"
  done
}
probe_before_sites() { # while the old panel still serves them
  local before="$WORK/probe-before.tsv"
  : > "$before"
  names domain | probe_sites "$before"
  # A site that gave no answer has nothing to be compared with: a dead site before is not "the same" as a dead site after.
  sed -i 's/^\(site\t[^\t]*\t\)000.*$/\1not probed/' "$before"
}
probe_before_data() {
  probe_mail "$WORK/probe-before.tsv" "$P_MAILDIRS" "$P_MAILDIR_SUB"
  probe_databases "$WORK/probe-before.tsv" "${PANEL}_mysql"
  names mailbox | unanswered mail
  names database | unanswered db
}
probe_after() {
  local after="$WORK/probe-after.tsv"
  : > "$after"
  awk -F'\t' '$1 == "site" {print $2}' "$WORK/probe-before.tsv" | probe_sites "$after"
  probe_mail "$after" '/home/*/mail/*/*' ''
  probe_databases "$after" "$(mysql_client)" "--defaults-extra-file=$ROOT/etc/xpanel/mariadb-admin.cnf"
}

# --- Retire the old panel ------------------------------------------------------------------------

retire_packages() {
  if [[ "$OS_FAMILY" == debian ]]; then installed "${P_PACKAGES[@]}" "${STACK_PACKAGES_DEBIAN[@]}"
  else installed "${P_PACKAGES[@]}" "${STACK_PACKAGES_RHEL[@]}"; fi
}
# What the package manager says it would remove for those packages, and what it objects to.
purge_plan() {
  local -a packages
  mapfile -t packages < <(retire_packages)
  ((${#packages[@]} > 0)) || return 0
  if [[ "$OS_FAMILY" == debian ]]; then
    apt-get -s -q --allow-change-held-packages purge -- "${packages[@]}" 2>&1 \
      | sed -n 's/^Purg \([^ ]*\).*$/  would remove \1/p; s/^E: /  the package manager refuses: /p' || true
  else
    dnf remove --assumeno --noautoremove -- "${packages[@]}" 2>&1 \
      | awk '$1 !~ /:$/ && NF >= 5 && $3 ~ /^[0-9]/ {print "  would remove " $1} /^Error|^Problem/ {print "  the package manager refuses: " $0}' || true
  fi
}
# Paths of the old panel that exist, as `kind <TAB> path`: its own files, package sources,
# queues and logs go to old-panel/, the accounts' data to data/.
retire_paths() {
  local p match name line users
  for p in "${P_MOVE[@]}" "${P_SOURCES[@]}" "${STACK_CONFIG[@]}" "${STACK_STATE[@]}"; do
    # shellcheck disable=SC2086
    for match in $ROOT$p; do
      if present "$match"; then printf 'old-panel\t%s\n' "${match#"$ROOT"}"; fi
    done
  done | awk '!seen[$0]++'
  {
    for p in "${P_DATA[@]}"; do printf '%s\n' "$p"; done
    for line in "${ACCOUNTS[@]}"; do IFS=$'\t' read -r _ _ p <<< "$line"; printf '%s\n' "$p"; done
  } | while IFS= read -r p; do
    # A home is a folder of its own below another one, never a system folder.
    if [[ "$p" == /*/* ]] && present "$ROOT$p"; then printf 'data\t%s\n' "$p"; fi
  done | awk -F'\t' '{for (i in seen) if ($2 == seen[i] || index($2, seen[i] "/") == 1) next; seen[NR] = $2; print}'
  users="$(retire_users)"
  for p in /var/spool/cron/crontabs /var/spool/cron; do
    for name in $users; do
      if [[ -f "$ROOT$p/$name" ]]; then printf 'old-panel\t%s\n' "$p/$name"; fi
    done
  done
}
# Data, settings, queues and logs go before the packages, so that the package manager finds
# nothing of theirs to delete. A program folder goes after, so that each package's own removal
# script still finds its tools and only what no package owned is left to move.
moves_first() {
  local p
  [[ "$1" != data && "$2" != /etc/* ]] || return 0
  for p in "${STACK_STATE[@]}"; do
    # shellcheck disable=SC2053
    [[ "$2" != $p ]] || return 0
  done
  return 1
}
# The panel's own users and every user whose home is an account's home or inside one. Never
# root or another administrator (user id 0), whatever a panel's files say.
retire_users() {
  local line u home named='' homes=''
  for u in "${P_USERS[@]}"; do named+=":$u"; done
  for line in "${ACCOUNTS[@]}"; do
    IFS=$'\t' read -r _ u home <<< "$line"
    named+=":$u"
    [[ "$home" != /*/* ]] || homes+=":$home"
  done
  # Neither a name nor a home holds a colon: the user list itself is split on it.
  awk -F: -v named="$named" -v homes="$homes" '
    BEGIN { n = split(named, a, ":"); for (i = 1; i <= n; i++) if (a[i] != "") want[a[i]] = 1; m = split(homes, h, ":") }
    $3 != 0 {
      hit = ($1 in want)
      for (i = 1; i <= m; i++) if (h[i] != "" && ($6 == h[i] || index($6, h[i] "/") == 1)) hit = 1
      if (hit) print $1
    }' "$ROOT/etc/passwd" 2>/dev/null | sort -u || true
}

DRY=0
# Runs a command, or prints it in a dry run.
run_step() {
  local what="$1"
  shift
  if ((DRY)); then printf '  would %s: %s\n' "$what" "$*"; return 0; fi
  printf '  %s\n' "$what"
  "$@"
}
# Moves a path below the conversion folder, keeping its full path there. A path on another
# filesystem stays on its own (a rename, never a copy) in .xpanel-conversion at its mount point.
move_aside() {
  local kind="$1" path="$2" base="$WORK/$1" dest mount='' parent="$ROOT${2%/*}"
  present "$ROOT$path" || return 0
  ! system_path "$path" || die "refusing to move $path: it is the system's, not the old panel's"
  : "${WORK_DEVICE:=$(stat -c %d "$(nearest "$WORK")")}"
  if [[ "$(stat -c %d "${parent:-/}")" != "$WORK_DEVICE" ]]; then
    mount="$(df -P "${parent:-/}" | awk 'NR == 2 {print $6}')"
    base="$mount/.xpanel-conversion/$kind"
  fi
  dest="$base$path"
  if ((DRY)); then printf '  would move %s to %s\n' "$path" "$dest"; return 0; fi
  # As closed as the conversion folder itself: it holds the same homes, databases and mail.
  [[ -z "$mount" ]] || install -d -m 700 "$mount/.xpanel-conversion"
  [[ ! -e "$dest" ]] || dest="$dest.$(date -u +%Y%m%dT%H%M%SZ)"
  mkdir -p "${dest%/*}"
  mv -- "$ROOT$path" "$dest"
  printf '%s\t%s\n' "$path" "$dest" >> "$MOVED"
  printf '  moved %s\n' "$path"
}
# Mail that waited in the old servers' queues is kept, not sent: say how much.
queued_mail() {
  local dest count=0
  while IFS=$'\t' read -r _ dest; do
    count=$((count + $(find "$dest" -type f \( -path '*/deferred/*' -o -path '*/incoming/*' -o -path '*/active/*' \
      -o -path '*/hold/*' -o -path '*/maildrop/*' -o -path '*/input/*-H' \) 2>/dev/null | wc -l)))
  done < <(awk -F'\t' '$1 ~ /^\/var\/spool\/(postfix|exim4|exim)$/' "$MOVED" 2>/dev/null || true)
  ((count == 0)) || notice "$count message(s) waited in the old mail server's queue and were not sent: the queue is kept in the conversion folder (see moved.tsv)"
}

PURGE_PLAN='' # from purge_plan, asked once before anything changes
retire() {
  local -a services packages users
  local kind path u unit left jobs
  mapfile -t services < <(units "${P_SERVICES[@]}" "${STACK_SERVICES[@]}")
  mapfile -t packages < <(retire_packages)
  mapfile -t users < <(retire_users)

  say "1. Keep the user list and root's scheduled jobs"
  if ((!DRY)); then
    mkdir -p "$WORK/old-panel/etc"
    for path in passwd shadow group gshadow; do
      [[ -e "$WORK/old-panel/etc/$path" ]] || cp -a "$ROOT/etc/$path" "$WORK/old-panel/etc/$path"
    done
    [[ -e "$WORK/old-panel/root-crontab" ]] || crontab -l > "$WORK/old-panel/root-crontab" 2>/dev/null || true
  fi
  say "2. Stop and disable ${#services[@]} services"
  for unit in "${services[@]}"; do
    run_step "stop $unit" systemctl disable --now "$unit" || note "could not stop $unit; going on"
  done
  read_mounts
  if [[ -n "$P_UNMOUNT" && -n "$(mounted_at "$ROOT$P_UNMOUNT")" ]]; then
    say "   Unmount what is mounted below $P_UNMOUNT"
    while IFS= read -r path; do run_step "unmount ${path#"$ROOT"}" umount -l "$path"; done < <(mounted_at "$ROOT$P_UNMOUNT" | sort -r)
  fi
  ! declare -F "${PANEL}_retire" > /dev/null || "${PANEL}_retire"
  say "3. Move the accounts' data and the settings, mail queues and logs of the old panel and its servers"
  while IFS=$'\t' read -r kind path; do
    ! moves_first "$kind" "$path" || move_aside "$kind" "$path"
  done < <(retire_paths)
  ((DRY)) || queued_mail
  say "4. Remove ${#packages[@]} packages with the package manager"
  if ((${#packages[@]} > 0)); then
    if ((DRY)); then printf '%s\n' "$PURGE_PLAN"
    elif [[ "$OS_FAMILY" == debian ]]; then "${APT_GET[@]}" --allow-change-held-packages purge -- "${packages[@]}"
    else dnf -y -q remove --noautoremove -- "${packages[@]}"; fi
  fi
  say "5. Move what is left of the old panel's own folders"
  while IFS=$'\t' read -r kind path; do
    moves_first "$kind" "$path" || move_aside "$kind" "$path"
  done < <(retire_paths)
  # The settings folders were moved whole, so that the new servers start from their packages'
  # own files. A package that stays and kept a file in one gets that file back.
  if ((!DRY)); then
    local gone
    gone="$(awk -F'\t' '$2 ~ /old-panel\/etc\// {print $1}' "$MOVED" 2>/dev/null || true)"
    mapfile -t left < <(if [[ -z "$gone" ]]; then :
      elif [[ "$OS_FAMILY" == debian ]]; then
        # shellcheck disable=SC2086
        dpkg -S $gone 2>/dev/null | cut -d: -f1 | tr ',' '\n' | tr -d ' '
      else
        rpm -qa --qf '[%{NAME}\t%{FILENAMES}\n]' 2>/dev/null \
          | awk -F'\t' -v list="$gone" 'BEGIN {n = split(list, p, "\n")} {for (i = 1; i <= n; i++) if (index($2, p[i]) == 1) {print $1; next}}'
      fi | sort -u)
    if ((${#left[@]} > 0)); then
      say "   Give ${left[*]} their own settings files back"
      if [[ "$OS_FAMILY" == debian ]]; then "${APT_GET[@]}" install --reinstall -o Dpkg::Options::=--force-confmiss -- "${left[@]}" || true
      else dnf -y -q reinstall -- "${left[@]}" || true; fi
    fi
  fi
  say "6. Delete ${#users[@]} users of the old panel and its accounts (their files were moved, the list is kept)"
  for u in "${users[@]}"; do
    ((DRY)) || pkill -KILL -u "$u" 2>/dev/null || true
    run_step "delete user $u" userdel "$u" || note "could not delete user $u; going on"
  done
  say "7. Take the old panel's jobs out of root's schedule"
  jobs="$(crontab -l 2>/dev/null | grep -E "$P_CRON_MARK" || true)"
  if [[ -z "$jobs" ]]; then :
  elif ((DRY)); then sed 's/^/  would remove: /' <<< "$jobs"
  else
    # Read whole before it is written: the new schedule never depends on a half-read old one.
    path="$(crontab -l | grep -vE "$P_CRON_MARK" || true)"
    if printf '%s' "${path:+$path$'\n'}" | crontab -; then
      sed 's/^/  removed: /' <<< "$jobs"
      mapfile -t left <<< "$jobs"
      json_tool add "$STATE" removedJobs "${left[@]}" || unwritten
    else
      note "could not rewrite root's schedule; going on"
    fi
  fi
  ((DRY)) || systemctl daemon-reload
}

# --- Install and import --------------------------------------------------------------------------

# Waits for the package manager's lock instead of failing on it: an unattended upgrade may hold it.
APT_GET=(apt-get -y -q -o DPkg::Lock::Timeout=600)
INSTALL_ARGS=()
# The roles the old panel served, then what the operator added.
install_command() {
  local address
  address="$(ip -4 route get 1.1.1.1 2>/dev/null | sed -n 's/^.* src \([0-9.]*\).*$/\1/p' || true)"
  printf '%s\n' "$INSTALLER" --new-install --with-mail --with-ftp --with-mariadb
  [[ -z "$address" ]] || printf '%s\n' --with-dns "--dns-address=$address"
  ((${#INSTALL_ARGS[@]} == 0)) || printf '%s\n' "${INSTALL_ARGS[@]}"
}

# One call to xPanel's API: `api [how to read the answer] -- METHOD PATH [key=value ...]`.
# xwhmapi wraps every answer: {"status": N, "data": ...} when the call was accepted,
# {"status": N, "error": ...} when it was refused. Every answer is read here, below `data`, as
# the JSON tool's command named before `--` reads it. A refused or unanswered call fails with
# the API's own message on standard error.
api() {
  local out
  local -a reader=()
  while [[ "$1" != -- ]]; do reader+=("$1"); shift; done
  shift
  out="$("$XWHMAPI" "$@")" || true
  json_tool answer "${reader[@]}" <<< "$out"
}
POLL=5 # seconds between two looks at something xPanel is working on
# Waits at most `$1` seconds until the command that follows prints something. A command that
# keeps failing for five minutes (xPanel does not answer any more) ends the wait.
wait_for() {
  local deadline=$((SECONDS + $1)) got failing=0
  shift
  while ((SECONDS < deadline && failing < 300)); do
    if got="$("$@")"; then
      failing=0
      [[ -z "$got" ]] || { printf '%s\n' "$got"; return 0; }
    else
      failing=$((failing + POLL))
    fi
    sleep "$POLL"
  done
  return 1
}

job_end() { # the status of a job once it ended
  api pick job/status -- GET "/api/jobs/$1" 2> /dev/null | { grep -xE 'succeeded|failed|cancelled' || true; }
}
# Installs each PHP version the accounts' sites use, through the change that xWHM's own PHP page
# applies. xPanel says which versions it builds for this system; nothing here keeps a list. A
# version it cannot give is never an error: the import puts those sites on the nearest installed
# version and says which in each account's notices.
install_php() {
  local -a want
  local v view='' state revision have can job why nearest="its sites run on the nearest installed version, named in each account's notices"
  mapfile -t want < <(state_get 'accounts/*/read/php' | sort -uV)
  for v in "${want[@]}"; do
    if [[ -z "$view" ]]; then
      view="$(api php -- GET /api/server/php/manage 2>&1)" || die "xPanel did not list its PHP versions: $view. Run '$0 convert' again: it goes on from here"
      IFS=$'\x1f' read -r state revision have can <<< "$view"
    fi
    if [[ "$state" != read ]]; then
      notice "The installed PHP versions could not be read, so none was installed: each site runs on the nearest installed version, named in its account's notices"
      return 0
    fi
    if [[ " $have " == *" $v "* ]]; then
      note "PHP $v is installed"
    elif [[ " $can " != *" $v "* ]]; then
      notice "PHP $v is not built for this system: $nearest"
    else
      say "Installing PHP $v"
      why=''
      if ! job="$(api pick job/id -- POST /api/server/php/manage/apply "expectedRevision=$revision" "version=$v" operation=install-version --no-wait 2>&1)"; then
        why="$job"
      elif [[ -z "$job" ]]; then
        why='xPanel started no install job'
      else
        job="$(wait_for 1800 job_end "$job" || true)"
        [[ "$job" == succeeded ]] || why="its install job ${job:-did not end in 30 minutes}"
      fi
      if [[ -z "$why" ]]; then note "PHP $v is installed"
      else notice "PHP $v could not be installed ($why): $nearest"; fi
      view='' # an install changes the revision that the next one is bound to
    fi
  done
}

# The import record once it left the states named after its id.
record_past() { api record "$@" -- GET /api/transfers/cpanel-imports 2> /dev/null; }
import_account() {
  local name="$1" file id imported cleanup routing rec state revision indices='' i
  IFS=$'\x1f' read -r file id imported cleanup routing \
    <<< "$(json_tool row "$STATE" "accounts/$name" file importId import read/cleanup read/mailRouting)"
  [[ "$imported" != "done" ]] || return 0
  if [[ -z "$id" ]]; then
    # The import takes the file out of the inbox with a rename: no second copy on the disk. The
    # record's id is written down before its job ends, so a run stopped meanwhile finds it again.
    mkdir -p "$XPANEL_INBOX"
    chmod 700 "$XPANEL_INBOX"
    [[ -e "$XPANEL_INBOX/$file" ]] || mv -- "$WORK/accounts/$file" "$XPANEL_INBOX/$file"
    id="$(api pick cpanelImport/id -- POST /api/transfers/cpanel-imports "filename=$file" inbox:=true --no-wait 2>&1)" || { import_failed "$name" "$id"; return 1; }
    [[ -n "$id" ]] || { import_failed "$name" "xPanel gave the backup no import record"; return 1; }
    state_set "accounts/$name/importId" "$id"
  fi
  rec="$(wait_for 86400 record_past "$id" queued fetching inspecting uploading)" || { import_failed "$name" "xPanel did not finish reading the backup"; return 1; }
  IFS=$'\x1f' read -r state revision rec <<< "$rec"
  if [[ "$state" == gone ]]; then
    import_failed "$name" "xPanel no longer lists the import record $id of this account" \
      "Its backup went with that record; the account's files, databases and mail are in $WORK/data and in the old database folder there"
    return 1
  fi
  if [[ "$state" == review ]]; then
    for ((i = 0; i < ${cleanup:-0}; i++)); do indices+="${indices:+,}$i"; done
    state="$(api pick cpanelImport/state -- PATCH "/api/transfers/cpanel-imports/$id" action=import "expectedRevision=$revision" planFromSource:=true \
      "cleanup:=[$indices]" "importMailRouting:=${routing:-false}" 2>&1)" || { import_failed "$name" "$state"; return 1; }
    state=importing
  fi
  if [[ "$state" == importing ]]; then # also the import that an earlier run started
    rec="$(wait_for 86400 record_past "$id" review importing)" || { import_failed "$name" "xPanel did not finish the import"; return 1; }
    rec="${rec#*$'\x1f'*$'\x1f'}"
  fi
  # Written when the record says the account arrived; otherwise the record's own reason.
  rec="$(json_tool imported "$STATE" "$name" <<< "$rec")" || {
    (($? == 3)) || unwritten
    import_failed "$name" "$rec"
    return 1
  }
  note "imported $name"
}
import_failed() { # the account, why, and where its backup is now when that is not what the record says
  local where="${3:-}"
  if [[ -n "$where" ]]; then :
  elif [[ -z "$(state_get "accounts/$1/importId")" ]]; then
    where="Its backup waits in xPanel's inbox ($XPANEL_INBOX): run '$0 convert' again, or take it in xWHM, Transfers"
  else
    where="Its backup is kept with its import record: finish it in xWHM, Transfers, then run '$0 convert' again"
  fi
  state_fields "accounts/$1" import=s:failed "importReason=s:${2:-xPanel gave no reason}. $where"
  note "FAILED $1: ${2:-xPanel gave no reason}"
}

# --- Convert -------------------------------------------------------------------------------------

STOPPED=() # what this run stopped for the last backups
# A run that ends before the retire step leaves the server serving, as it found it.
unfreeze() {
  ((${#STOPPED[@]} > 0)) || return 0
  say "Starting what was stopped for the backups again: nothing was removed"
  systemctl start "${STOPPED[@]}" || say "convert-server: could not start ${STOPPED[*]}: start them by hand" >&2
  STOPPED=()
}

# What stands in the way that only the package manager and the release can tell, one reason a
# line. It refreshes the package manager's lists and changes nothing else.
release_obstacles() {
  local out name
  if [[ "$OS_FAMILY" == debian ]]; then
    "${APT_GET[@]}" update > /dev/null 2>&1 || say "the package manager cannot read its sources (apt-get update fails): repair them first, the conversion upgrades and installs from them"
  else
    dnf -q makecache > /dev/null 2>&1 || say "the package manager cannot read its sources (dnf makecache fails): repair them first, the conversion upgrades and installs from them"
  fi
  sed -n 's/^  the package manager refuses: /the package manager refuses to remove the old panel: /p' <<< "$PURGE_PLAN"
  # A database server that would stay keeps the port and the data folder of xPanel's own.
  while IFS= read -r name; do
    say "the database server package $name is installed and the conversion would not remove it: no list of $P_LABEL holds it, so xPanel's MariaDB could not be installed beside it. Move the accounts to an xPanel server from xWHM (Transfers) instead"
  done < <(comm -23 <(installed '*mysql*server*' '*mariadb*server*' '*MariaDB-server*' '*ercona*erver*') \
    <({ retire_packages || true; sed -n 's/^  would remove //p' <<< "$PURGE_PLAN"; } | sort -u))
  out="$(bash "$@" --dry-run 2>&1)" || say "the installer refuses the release in its own dry run: $(tail -n 1 <<< "$out")"
  ((DRY)) || printf '%s\n' "$out" > "$WORK/install-plan.log"
}

convert() {
  local yes=0 here=0 tidy=0 name answer tool failed=0 differences unit upgrade='dnf upgrade'
  local was retiring updated installed tidied php # the panel and the steps in the record when this run began
  local -a command blocked=()
  while (($# > 0)); do
    case "$1" in
      --yes) yes=1 ;;
      --dry-run) DRY=1 ;;
      --this-terminal) here=1 ;;
      --autoremove) tidy=1 ;;
      --) shift; INSTALL_ARGS=("$@"); break ;;
      *) die "unknown option $1 (the installer's own options go after --)" ;;
    esac
    shift
  done
  [[ -f "$INSTALLER" ]] || die "scripts/install.sh is missing beside this script: run it from an extracted xPanel release"
  if ((!DRY)); then
    # Until a whole conversion has passed on a real server, one runs on a machine that may be lost only.
    [[ "${XPANEL_CONVERSION_TRIAL:-}" == 1 ]] \
      || die "converting a server has not passed on a real server yet, so this release only plans it: add --dry-run. Set XPANEL_CONVERSION_TRIAL=1 on a test machine you can lose. Nothing was changed"
    # A fixture tree is converted with its own stand-ins only: never with a tool of this machine.
    for tool in ${ROOT:+systemctl apt-get dnf userdel pkill crontab umount nft}; do
      [[ "$(command -v "$tool" || true)" == "$ROOT"/* ]] || die "the fixture tree has no $tool of its own"
    done
    [[ -z "$ROOT" || ("$INSTALLER" == "$ROOT"/* && -x "$XWHMAPI") ]] || die "the fixture tree has no installer or xwhmapi of its own"
    ((here)) || [[ -n "${TMUX:-}${STY:-}${INVOCATION_ID:-}" ]] \
      || die "run this inside tmux, screen or a systemd unit (systemd-run --wait --collect): a connection that drops would end the conversion half way. Where none of that can happen, or under sudo, which hides tmux and screen, add --this-terminal"
    alone
  fi

  answer="$(json_tool row "$STATE" / panel steps/retire steps/update steps/install steps/tidy steps/php)" || exit 1
  IFS=$'\x1f' read -r was retiring updated installed tidied php <<< "$answer"
  if [[ -n "$retiring" ]]; then
    ((!DRY)) || die "the conversion has already begun on this server, so there is nothing left to plan: '$0 report' says how far it got"
    # The panel is gone or going: its table and the accounts come from the record.
    read_os
    PANEL="$was"
    "panel_$PANEL"
    recorded_accounts || die "the accounts could not be read from the conversion record"
  elif ((DRY)); then
    check
  else
    ((yes)) || [[ -t 0 ]] || die "there is no terminal to ask on: run this in one, or add --yes"
    ready
  fi
  [[ "$OS_FAMILY" != debian ]] || upgrade='apt-get dist-upgrade'
  mapfile -t command < <(install_command)
  ((${#command[@]} > 0)) || die "the installer's command could not be put together"

  if [[ -z "$retiring" ]]; then
    read_facts || die "what the accounts of $P_LABEL hold could not be listed: its own tools do not answer"
    say "Checking this server, the package manager and the xPanel release before anything changes"
    PURGE_PLAN="$(purge_plan)"
    mapfile -t blocked < <(obstacles; release_obstacles "${command[@]}")
  fi

  if ((DRY)); then
    say "Plan for $P_LABEL on ${OS_NAME:-this system}. A dry run changes nothing on this server; it only"
    say "refreshes the package manager's lists, to prove that its sources answer."
    say ""
    if ((${#blocked[@]} == 0)); then
      say "A. Checks before anything changes: passed (what would be moved, the sign-in afterwards, the"
      say "   package manager, the installer's own dry run: bash ${command[*]} --dry-run)"
    else
      say "A. Checks before anything changes: REFUSED. Convert stops here until these are solved:"
      for name in "${blocked[@]}"; do note "$name"; done
    fi
    say "B. Ask every one of $(names domain | wc -l) sites for its answer, stop the sites, mail and scheduled jobs, take"
    say "   the last backup of each of ${#ACCOUNTS[@]} accounts and prove it readable, count the mail and the database rows"
    say "C. Retire $P_LABEL"
    retire
    say "D. Update every package of the system ($upgrade)"
    say "E. Install xPanel:"
    say "   bash ${command[*]}"
    if ((tidy)); then say "F. Remove the packages nothing needs any more"
    else say "F. Leave the packages nothing needs any more, and say how to list them (--autoremove removes them)"; fi
    say "G. Install the PHP versions the sites use that xPanel builds for this system; report the others"
    say "H. Import every account from its backup: user name, passwords, domains, databases, mail, DNS, certificates"
    say "I. Ask the sites and count again, compare with before, and report"
    ((${#blocked[@]} == 0)) || return 2
    return 0
  fi

  if [[ -z "$retiring" ]]; then
    if ((${#blocked[@]} > 0)); then
      say "This server cannot be converted yet:" >&2
      for name in "${blocked[@]}"; do note "$name" >&2; done
      die "nothing was changed"
    fi
    if ((!yes)); then
      say "This converts the server to xPanel now."
      say "  Server:   $P_LABEL $(panel_version) with ${#ACCOUNTS[@]} account(s) and $(names domain | wc -l) site(s)."
      say "  Effect:   $P_LABEL and its web, mail, DNS, FTP and database servers are stopped and removed. Every"
      say "            site, mailbox and database is offline from now until its account is imported again:"
      say "            for the time of the last backups, of the install and of the import."
      say "  Upgrade:  every package of the system is upgraded to its newest version ($upgrade)."
      ((!tidy)) || say "            The packages nothing needs any more are removed after the install."
      say "  Kept:     the old panel's folders and the accounts' files, databases and mail are moved to"
      say "            $WORK, not deleted, until you run 'forget'."
      say "  Undo:     there is none from here. Only a snapshot of the machine brings the server back as it"
      if [[ "$P_EXPORT" == backup ]]; then
        say "            is now. Without one: reinstall $P_LABEL and restore each account with its own restore"
        say "            tool from its backup, in $WORK/accounts until xPanel takes it, then in xPanel's"
        say "            import records."
      else
        say "            is now. Without one: reinstall $P_LABEL and put back by hand what $WORK/moved.tsv"
        say "            lists. The accounts' backups are xPanel's own archives, which $P_LABEL cannot restore."
      fi
      read -r -p "Convert this server now? [y/N] " answer || answer=''
      [[ "$answer" == y || "$answer" == Y ]] || die "not converted; nothing was changed"
    fi
    trap unfreeze EXIT
    trap 'exit 130' INT TERM HUP
    say "Asking every site for its answer"
    probe_before_sites
    say "Stopping the sites, mail and scheduled jobs so that the last backups are complete"
    for unit in $(units "${P_MONITOR[@]}") $(units "${FREEZE_SERVICES[@]}"); do
      systemctl is-active -q "$unit" || continue
      systemctl stop "$unit" || die "$unit could not be stopped: the last backups would not be complete"
      STOPPED+=("$unit")
    done
    take_backups || die "$WITHOUT account(s) have no readable last backup (named above): nothing was removed"
    probe_before_data
  fi

  if [[ "$retiring" != "done" ]]; then
    state_set steps/retire running
    STOPPED=() # from here on nothing is started again: the old panel goes
    say "Retiring $P_LABEL"
    retire
    systemctl start cron 2>/dev/null || systemctl start crond 2>/dev/null || true
    state_set steps/retire "done"
  fi
  if [[ "$updated" != "done" ]]; then
    state_set steps/update running
    say "Updating the system's packages"
    if [[ "$OS_FAMILY" == debian ]]; then "${APT_GET[@]}" update && "${APT_GET[@]}" -o Dpkg::Options::=--force-confold dist-upgrade
    else dnf -y -q upgrade --refresh; fi || die "the system's packages could not be updated. Fix the package sources and run '$0 convert' again: it goes on from here"
    state_set steps/update "done"
  fi
  if [[ "$installed" != "done" ]]; then
    state_set steps/install running
    say "Installing xPanel"
    bash "${command[@]}" || { state_set steps/install failed; die "the xPanel installer failed. Fix the cause it names and run '$0 convert' again: it goes on from here"; }
    state_set steps/install "done"
  fi
  if [[ "$tidied" == "done" ]]; then :
  elif ((tidy)); then
    # After the install, so that what xPanel uses is no longer an orphan of the old panel.
    say "Removing the packages nothing needs any more"
    if [[ "$OS_FAMILY" == debian ]]; then "${APT_GET[@]}" autoremove --purge
    else dnf -y -q autoremove; fi > "$WORK/tidy.log" 2>&1 && state_set steps/tidy "done" \
      || notice "The packages nothing needs any more could not be removed: see $WORK/tidy.log"
  elif [[ "$tidied" != skipped ]]; then
    state_set steps/tidy skipped
    if [[ "$OS_FAMILY" == debian ]]; then name='apt-get -s autoremove --purge'; else name='dnf autoremove --assumeno'; fi
    notice "Packages that only the old panel needed may still be installed. '$name' lists them; remove them when you have read the list, or run '$0 convert --autoremove'"
  fi
  if [[ "$php" != "done" ]]; then
    state_set steps/php running
    install_php
    state_set steps/php "done"
  fi
  state_set steps/import running
  say "Importing the accounts"
  for name in "${ACCOUNTS[@]}"; do
    import_account "${name%%$'\t'*}" || failed=$((failed + 1))
  done
  ((failed > 0)) && state_set steps/import failed || state_set steps/import "done"
  say "Comparing with the server before"
  probe_after
  differences="$(json_tool differences "$STATE" "$WORK")" || unwritten
  notice "$P_FIREWALL_NOTE. Set the firewall in xWHM; the old rules are in $WORK/server/firewall" \
    "The old server's settings are kept in $WORK/server and are not applied by themselves: review PHP, MariaDB and mail settings there" \
    "A new kernel or system library may wait for a restart: restart the server once the sites are checked"
  report
  ((failed == 0 && differences == 0)) || die "$failed account(s) were not imported and $differences answer(s) differ from the server before: see the report above. The accounts that were imported are live; 'forget' refuses until both are 0"
}

report() {
  [[ -f "$STATE" ]] || die "no conversion was started here: run '$0 survey'"
  json_tool report "$STATE" "$WORK"
}

forget() {
  local yes=0 accept=0 answer name dest unread retiring installed compared
  local -a folders=("$WORK") lost=()
  while (($# > 0)); do
    case "$1" in
      --yes) yes=1 ;;
      --accept-loss) accept=1 ;;
      *) die "unknown option $1" ;;
    esac
    shift
  done
  [[ -d "$WORK" ]] || die "there is no conversion folder on this server"
  alone
  answer="$(json_tool row "$STATE" / steps/retire steps/install steps/probe)" || exit 1
  IFS=$'\x1f' read -r retiring installed compared <<< "$answer"
  while IFS=$'\t' read -r _ dest; do
    dest="${dest%%/.xpanel-conversion/*}/.xpanel-conversion"
    [[ "$dest" == "$WORK"* || " ${folders[*]} " == *" $dest "* ]] || folders+=("$dest")
  done < <(grep -F '/.xpanel-conversion/' "$MOVED" 2>/dev/null || true)
  # Deleting a folder deletes what is mounted inside it too.
  read_mounts
  for dest in "${folders[@]}"; do
    # All of them, then the first: `| head -n 1` would break the pipe of a long list and end the script unsaid.
    name="$(mounted_at "$dest")"
    [[ -z "$name" ]] || die "${name%%$'\n'*} is mounted below $dest, which this step deletes with everything in it: unmount it first"
  done
  if [[ -n "$retiring" ]]; then
    [[ "$installed" == "done" ]] \
      || die "the conversion is not finished: the old panel's data in $WORK is the only copy until xPanel is installed and the accounts are imported. Run '$0 convert' to go on"
    # From here the folder may hold the only copy of something. Name it, and delete it only
    # when told to in so many words.
    for name in $(state_get accounts); do
      IFS=$'\x1f' read -r answer unread <<< "$(json_tool row "$STATE" "accounts/$name" import unread)"
      [[ "$answer" == "done" ]] || lost+=("NOT IMPORTED: $name. Its files, databases and mail exist only in the conversion folder")
      ((${unread:-0} == 0)) || while IFS= read -r dest; do
        lost+=("IN NO BACKUP, of $name: $dest")
      done < <(grep -E "$UNREAD_MARK" "$WORK/accounts/$name.log" 2>/dev/null || say "$unread file(s) the backup could not read; their list ($WORK/accounts/$name.log) is gone")
    done
    [[ "$compared" == "done" ]] || lost+=("NOT PROVED: the comparison with the server before is ${compared:-not run}; '$0 report' lists what differs")
    if ((${#lost[@]} > 0)); then
      say "What exists only in the conversion folder, or is not proved to have arrived:"
      for name in "${lost[@]}"; do note "$name"; done
      ((accept)) || die "nothing was deleted. Finish the imports (run '$0 convert' again, or xWHM, Transfers), copy the files named above out of $WORK/data, and run '$0 convert' again for the comparison. To delete all the same: forget --accept-loss"
    fi
  fi
  if ((!yes)); then
    [[ -t 0 ]] || die "there is no terminal to ask on: run this in one, or add --yes"
    say "This deletes $WORK and what was moved out of the old panel's way: the old panel's"
    say "files, the accounts' old homes, the old database folder, the old mail folders and queues and the"
    say "backups that xPanel did not take. It cannot be undone."
    read -r -p "Delete them now? [y/N] " answer || answer=''
    [[ "$answer" == y || "$answer" == Y ]] || die "nothing was deleted"
  fi
  for dest in "${folders[@]}"; do rm -rf -- "$dest"; done
  say "The conversion folder is gone."
}

usage() {
  cat << EOF
Usage: $0 <step>
  survey                       what is on this server and whether it can be converted
  capture [account ...]        back up every account (or the named ones) and prove each backup readable
  convert [--dry-run] [--yes] [--this-terminal] [--autoremove] -- <options of scripts/install.sh>
                               retire the old panel, install xPanel, import the accounts, compare
      --dry-run                the checks and the whole plan; changes nothing
      --yes                    do not ask before the conversion starts
      --this-terminal          run outside tmux, screen and systemd units
      --autoremove             remove the packages nothing needs any more after the install
  report                       what happened
  forget [--yes] [--accept-loss]
                               delete the conversion folder when the result is accepted
      --accept-loss            also when an account is not imported, a file is in no backup or the
                               comparison with the server before did not pass
EOF
}

main() {
  local step="${1:-}"
  RUN=("$@")
  (($# == 0)) || shift
  case "$step" in
    survey) survey ;;
    capture) capture "$@" ;;
    convert) convert "$@" ;;
    report) report ;;
    forget) forget "$@" ;;
    *) usage; [[ "$step" == --help || "$step" == -h ]] || exit 1 ;;
  esac
}

[[ "${BASH_SOURCE[0]}" != "$0" ]] || main "$@"
