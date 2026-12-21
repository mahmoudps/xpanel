#!/usr/bin/env bash
# xPanel in-place converter: turns a server that runs another control panel into an xPanel
# server, on the same machine. Steps, each safe to run again:
#   survey   what is here and whether it can be converted; changes nothing
#   capture  each account's backup, made by the old panel's own tool and proved readable
#   convert  retire the old panel, install xPanel, import every account, compare
#   report   what happened, from the recorded state
#   forget   remove the conversion folder, once the result is accepted
# Nothing of the old panel is deleted before `forget`: it is moved below /var/xpanel-conversion.
# docs/CONVERT.md is the operator's guide.
set -euo pipefail

# A fixture tree in tests: every path is read below it and its usr/bin comes first on PATH.
ROOT="${XPANEL_CONVERT_ROOT:-}"
export PATH="${ROOT:+$ROOT/usr/sbin:$ROOT/usr/bin:}/usr/sbin:/usr/bin:/sbin:/bin"
export LC_ALL=C DEBIAN_FRONTEND=noninteractive

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)"
INSTALLER="$SCRIPT_DIR/install.sh"
READER="${XPANEL_CONVERT_READER:-$SCRIPT_DIR/../rust/bin/xpanel-agent}"
WORK="$ROOT/var/xpanel-conversion"
STATE="$WORK/state.json"
MOVED="$WORK/moved.tsv"
XPANEL_INBOX="$ROOT/var/lib/xpanel/state/server/transfers/inbox"

say() { printf '%s\n' "$*"; }
note() { printf '  - %s\n' "$*"; }
die() { printf 'convert-server: %s\n' "$*" >&2; exit 1; }

# --- The panels ----------------------------------------------------------------------------------
#
# One table. `panel_<id>` sets every P_* fact; `<id>_accounts`, `<id>_facts`, `<id>_php`,
# `<id>_backup` and `<id>_mysql` are the panel's own ways to list and export. Each list was
# read on a lab server of that panel (P_MEASURED says which); nothing here is guessed from
# another panel.

PANELS=(cpanel plesk hestia cyberpanel directadmin)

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
# Server settings every capture keeps, beside the panel's own (P_SETTINGS).
COMMON_SETTINGS=(/etc/hostname /etc/hosts /etc/resolv.conf /etc/timezone /etc/sysctl.conf
  /etc/sysctl.d /etc/security/limits.conf /etc/security/limits.d /etc/iptables.rules
  /etc/iptables /etc/nftables.conf /etc/sysconfig/nftables.conf /etc/ufw /etc/firewalld
  /etc/fail2ban/jail.local /etc/fail2ban/jail.d)

panel_cpanel() {
  P_LABEL="cPanel & WHM"
  P_MARKER=/usr/local/cpanel/cpanel
  P_VERSION_FILE=/usr/local/cpanel/version
  P_MEASURED="cPanel 11.138 on AlmaLinux 9.9"
  P_CONVERTS=1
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
  P_CRON_MARK='/usr/local/cpanel/|/scripts/|/var/cpanel/'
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
cpanel_retire() { # cPanel keeps the system's own mail, DNS and PHP packages out of dnf.
  local conf
  for conf in /etc/dnf/dnf.conf /etc/yum.conf; do
    [[ -f "$conf" && ! -L "$conf" ]] && grep -q '^exclude=.*exim' "$conf" || continue
    run_step "let dnf install mail and PHP again ($conf)" sed -i '/^exclude=.*exim/d' "$conf"
  done
  local table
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
  P_CONVERTS=1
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
plesk_backup() {
  "$ROOT/usr/sbin/plesk" bin pleskbackup --domains-name "$1" "--output-file=$2/plesk-$1.tar" >&2 || return 1
  printf '%s\n' "$2/plesk-$1.tar"
}
plesk_mysql() { "$ROOT/usr/sbin/plesk" db "$@"; }
plesk_retire() { :; }

panel_hestia() {
  P_LABEL="HestiaCP"
  P_MARKER=/usr/local/hestia/conf/hestia.conf
  P_VERSION_FILE=/usr/local/hestia/conf/hestia.conf
  P_MEASURED="HestiaCP 1.10.11 on Ubuntu 22.04"
  P_CONVERTS=1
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
hestia_backup() { # v-backup-user writes <user>.<date>.tar into its BACKUP folder.
  local dir conf made status=0
  dir="$ROOT$(sed -n "s/^BACKUP='\([^']*\)'.*$/\1/p" "$ROOT/usr/local/hestia/conf/hestia.conf")"
  [[ "$dir" != "$ROOT" ]] || dir="$ROOT/backup"
  conf="$ROOT/usr/local/hestia/data/users/$1/backup.conf"
  # At the account's limit HestiaCP deletes its oldest backups to make room for a new one. They
  # wait out of its sight while it runs, and its list goes back to what it was.
  hestia_backups_back "$1" "$dir" "$conf" # from a run that was cut short
  mkdir -p "$dir/.xpanel-kept-$1" || return 1
  find "$dir" -maxdepth 1 -type f -name "$1.[0-9]*.tar" -exec mv -t "$dir/.xpanel-kept-$1" -- {} +
  cat "$conf" 2>/dev/null > "$dir/.xpanel-kept-$1/backup.conf"
  HESTIA="$ROOT/usr/local/hestia" "$ROOT/usr/local/hestia/bin/v-backup-user" "$1" no >&2 || status=1
  made="$(find "$dir" -maxdepth 1 -type f -name "$1.[0-9]*.tar" | head -n 1)"
  [[ -z "$made" ]] || mv -- "$made" "$2/" || status=1
  hestia_backups_back "$1" "$dir" "$conf"
  ((status == 0)) || return 1
  [[ -n "$made" ]] || { say "HestiaCP made no backup of $1 (its package may allow none)" >&2; return 1; }
  printf '%s\n' "$2/${made##*/}"
}
hestia_backups_back() {
  local kept="$2/.xpanel-kept-$1"
  [[ -d "$kept" ]] || return 0
  find "$kept" -maxdepth 1 -type f -name "$1.[0-9]*.tar" -exec mv -t "$2" -- {} +
  if [[ -f "$kept/backup.conf" ]]; then
    [[ ! -f "$3" ]] || cat "$kept/backup.conf" > "$3"
    rm -f "$kept/backup.conf"
    HESTIA="$ROOT/usr/local/hestia" "$ROOT/usr/local/hestia/bin/v-update-user-counters" "$1" > /dev/null 2>&1 || true
  fi
  rmdir "$kept"
}
hestia_mysql() { "$(mysql_client)" --defaults-file="$ROOT/root/.my.cnf" "$@"; }
hestia_retire() { :; }

panel_cyberpanel() {
  P_LABEL="CyberPanel"
  P_MARKER=/usr/local/CyberCP/version.txt
  P_VERSION_FILE=/usr/local/CyberCP/version.txt
  P_MEASURED="CyberPanel 3.0 build 22 on Ubuntu 22.04"
  P_CONVERTS=1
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
cyberpanel_backup() { # createBackup writes backup-<domain>-<date>.tar.gz below the site's home.
  "$ROOT/usr/bin/cyberpanel" createBackup --domainName "$1" >&2 || return 1
  local made
  made="$(ls -1t "$ROOT/home/$1/backup/backup-$1-"*.tar.gz 2>/dev/null | head -1)"
  [[ -n "$made" ]] || { say "CyberPanel made no backup of $1" >&2; return 1; }
  mv -- "$made" "$2/"
  printf '%s\n' "$2/${made##*/}"
}
cyberpanel_mysql() { "$(mysql_client)" --defaults-file="$ROOT/root/.my.cnf" "$@"; }
cyberpanel_retire() { :; }

panel_directadmin() {
  P_LABEL="DirectAdmin"
  P_MARKER=/usr/local/directadmin/directadmin
  P_VERSION_FILE=''
  P_MEASURED="no licensed DirectAdmin server: the lists below are its documented layout, unverified"
  P_CONVERTS=0
  P_SERVICES=(directadmin da-popb4smtp)
  P_PACKAGES=()
  P_SOURCES=()
  P_MOVE=(/usr/local/directadmin /etc/virtual /etc/systemd/system/directadmin.service
    /etc/cron.d/directadmin_cron)
  P_DATA=(/var/lib/mysql)
  P_USERS=(diradmin)
  P_SETTINGS=(/usr/local/directadmin/conf/directadmin.conf /usr/local/directadmin/data/admin)
  P_UNMOUNT=''
  P_CRON_MARK='/usr/local/directadmin/'
  P_MAILDIRS='/home/*/imap/*/*'
  P_MAILDIR_SUB='Maildir'
  P_FIREWALL_NOTE="DirectAdmin's firewall is left as it is"
}
directadmin_accounts() {
  local d user
  for d in "$ROOT"/usr/local/directadmin/data/users/*/; do
    [[ -f "${d}user.conf" ]] || continue
    d="${d%/}"
    user="${d##*/}"
    printf '%s\t%s\t%s\n' "$user" "$user" "$(home_of "$user" "/home/$user")"
  done
}
directadmin_facts() {
  local base="$ROOT/usr/local/directadmin/data/users/$1" d
  [[ -f "$base/domains.list" ]] || return 0
  sed 's/^/domain\t/' "$base/domains.list"
  while IFS= read -r d; do
    [[ -f "$ROOT/etc/virtual/$d/passwd" ]] || continue
    awk -F: -v d="$d" 'NF > 1 {print "mailbox\t" $1 "@" d}' "$ROOT/etc/virtual/$d/passwd"
  done < "$base/domains.list"
}
directadmin_php() { sed -n 's/^php[1-4]_release=\([0-9]\)\.\([0-9]\).*$/php\1\2/p' "$ROOT/usr/local/directadmin/custombuild/options.conf" 2>/dev/null || true; }
directadmin_backup() { say "DirectAdmin is not converted" >&2; return 1; }
directadmin_mysql() { "$(mysql_client)" --defaults-file="$ROOT/usr/local/directadmin/conf/my.cnf" "$@"; }
directadmin_retire() { :; }

# --- Small tools ---------------------------------------------------------------------------------

# JSON is read and written by python3, which every supported system ships; the shell never
# parses it. Paths are keys joined by `/` (an account name may hold a dot).
JSON_TOOL='
import json, os, sys
def load(p):
    try:
        with open(p) as f: return json.load(f)
    except FileNotFoundError: return {}
def walk(d, path):
    for k in [k for k in path.split("/") if k]:
        d = d.get(k) if isinstance(d, dict) else None
        if d is None: return None
    return d
def show(v):
    if isinstance(v, bool): print("true" if v else "false")
    elif isinstance(v, (list, dict)):
        for x in v: print(x if isinstance(x, str) else json.dumps(x))
    elif v is not None: print(v)
def save(f, d):
    with open(f + ".new", "w") as o:
        json.dump(d, o, indent=1, sort_keys=True); o.write("\n"); o.flush(); os.fsync(o.fileno())
    os.replace(f + ".new", f)
def tsv(p):
    rows = {}
    try:
        for line in open(p):
            kind, name, *rest = (line.rstrip("\n").split("\t") + [""])[:4]
            rows[(kind, name.lower())] = " ".join(x for x in rest if x)
    except FileNotFoundError: pass
    return rows
cmd = sys.argv[1]
if cmd == "get": show(walk(load(sys.argv[2]), sys.argv[3]))
elif cmd == "pick": show(walk(json.load(sys.stdin), sys.argv[2]))
elif cmd == "json": print(json.dumps(walk(json.load(sys.stdin), sys.argv[2])))
elif cmd == "php":    # the PHP versions whose FPM is installed, as the server itself reports them
    for row in json.load(sys.stdin).get("versions") or []:
        if row.get("fpmInstalled"): print(row.get("version"))
elif cmd == "keys": show(walk(json.load(sys.stdin), sys.argv[2]) or {})
elif cmd == "domains":  # every domain of every account whose backup was read
    for a in (load(sys.argv[2]).get("accounts") or {}).values():
        show((a.get("read") or {}).get("domains") or [])
elif cmd == "set":
    f, path, kind = sys.argv[2:5]
    value = {"s": lambda: sys.argv[5], "j": lambda: json.loads(sys.argv[5]),
             "l": lambda: [x for x in sys.stdin.read().split("\n") if x]}[kind]()
    d = load(f); keys = [k for k in path.split("/") if k]; cur = d
    for k in keys[:-1]: cur = cur.setdefault(k, {})
    cur[keys[-1]] = value
    save(f, d)
elif cmd == "fields":  # several values below one path, each key=s:text or key=j:json
    f, base = sys.argv[2:4]; d = load(f); cur = d
    for k in [k for k in base.split("/") if k]: cur = cur.setdefault(k, {})
    for item in sys.argv[4:]:
        k, v = item.split("=", 1)
        cur[k] = json.loads(v[2:]) if v.startswith("j:") else v[2:]
    save(f, d)
elif cmd == "read":   # what the converter keeps of a backup the reader accepted
    r = json.load(sys.stdin); plan = r.get("plan") or {}
    print(json.dumps({
        "username": (plan.get("account") or {}).get("username"),
        "domains": [d.get("name") for d in plan.get("domains") or []],
        "php": sorted({d["phpVersion"] for d in plan.get("domains") or [] if d.get("phpVersion")}),
        "databases": len(plan.get("databases") or []), "mailboxes": len(plan.get("mailboxes") or []),
        "cleanup": len(plan.get("cleanup") or []), "mailRouting": bool(plan.get("mail")),
        "notices": [{k: u.get(k) for k in ("tag", "code", "message")} for u in r.get("unmapped") or []]}))
elif cmd == "record":  # one import record out of the list, by id
    for rec in json.load(sys.stdin).get("cpanelImports") or []:
        if rec.get("id") == sys.argv[2]:
            keep = {k: rec.get(k) for k in ("id", "state", "revision", "error", "conflicts", "unmapped")}
            keep["result"] = {k: v for k, v in (rec.get("result") or {}).items() if not k.startswith("_")}
            print(json.dumps(keep))
elif cmd == "report":
    state, work = load(sys.argv[2]), sys.argv[3]
    before, after = tsv(work + "/probe-before.tsv"), tsv(work + "/probe-after.tsv")
    # What was here before is what must be here now; what xPanel added is no difference.
    diff = [{"kind": k[0], "name": k[1], "before": before[k], "after": after.get(k)}
            for k in sorted(before) if after and before[k] != after.get(k)]
    accounts = state.get("accounts") or {}
    out = {"panel": state.get("panel"), "panelVersion": state.get("panelVersion"), "os": state.get("os"),
           "steps": state.get("steps") or {}, "php": state.get("php") or {},
           "notices": state.get("notices") or [], "differences": diff, "compared": bool(after),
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
            p("      NOT IN THE BACKUP: %s could not read some files (%d messages); they stay in the old home. See %s/accounts/%s.log"
              % (state.get("panelLabel") or "the old panel", a["unread"], work, n))
        for u in (a.get("importNotices") or r.get("notices") or []):
            p("      %s: %s" % (u.get("tag"), u.get("message")))
    if out["php"].get("replaced"):
        p("\nPHP versions this system cannot install")
        for old, new in sorted(out["php"]["replaced"].items()):
            p("  PHP %s is not installed: its sites run on PHP %s" % (old, new))
    if out["notices"]:
        p("\nNotices")
        for n in out["notices"]: p("  - %s" % n)
    p("\nComparison with the server before")
    if not after: p("  not compared: the import has not finished")
    elif not diff: p("  no difference in %d site answers, mailbox counts and database counts" % len(before))
    for d in diff:
        p("  DIFFERENT %s %s: before %s, now %s" % (d["kind"], d["name"], d["before"] or "absent", d["after"] or "absent"))
    p("\nWritten to %s/report.json" % work)
'
json_tool() { python3 -I -S -c "$JSON_TOOL" "$@"; }
state_get() { [[ -f "$STATE" ]] && json_tool get "$STATE" "$1" || true; }
state_set() { json_tool set "$STATE" "$1" s "$2"; }
state_json() { json_tool set "$STATE" "$1" j "$2"; }
state_list() { json_tool set "$STATE" "$1" l; }
state_fields() { json_tool fields "$STATE" "$@"; }
notice() { note "$1"; NOTICES+=("$1"); }
NOTICES=()

home_of() { local h; h="$(awk -F: -v u="$1" '$1 == u {print $6}' "$ROOT/etc/passwd" 2>/dev/null)"; printf '%s\n' "${h:-$2}"; }
mysql_client() { command -v mariadb || command -v mysql || die "no MariaDB client on this server"; }
exists_any() { local p; for p in "$@"; do [[ -e "$p" || -L "$p" ]] && return 0; done; return 1; }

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
# Service units present on this system that match the given names or patterns.
units() {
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
      [[ "$OS_VERSION" == 22.04 || "$OS_VERSION" == 24.04 ]] || OS_REFUSAL="xPanel installs on Ubuntu 22.04 and 24.04, not on ${OS_NAME:-Ubuntu $OS_VERSION}" ;;
    centos | almalinux | rocky)
      OS_FAMILY=rhel
      [[ "${OS_VERSION%%.*}" == 9 || "${OS_VERSION%%.*}" == 10 ]] || OS_REFUSAL="xPanel installs on Enterprise Linux 9 and 10, not on ${OS_NAME:-$OS_ID $OS_VERSION}" ;;
    *)
      OS_FAMILY=debian
      [[ -f "$ROOT/etc/debian_version" ]] || OS_FAMILY=rhel
      OS_REFUSAL="xPanel does not install on ${OS_NAME:-this system} (Ubuntu 22.04 and 24.04, AlmaLinux, Rocky Linux and CentOS Stream 9 and 10)" ;;
  esac
}
# PHP versions the system's package sources hold: what the survey says before xPanel is here.
# After the install the product's own list decides (xWHM, PHP versions).
php_installable() {
  if [[ "$OS_FAMILY" == debian ]]; then say 5.6 7.0 7.1 7.2 7.3 7.4 8.0 8.1 8.2 8.3 8.4 8.5 8.6
  else say 7.4 8.0 8.1 8.2 8.3 8.4 8.5 8.6; fi
}
# The version a site runs on when its own cannot be installed: the nearest one at or above
# it, else the newest.
php_nearest() {
  local want="$1" v best=''
  shift
  for v in "$@"; do
    [[ "$(printf '%s\n%s\n' "$want" "$v" | sort -V | head -1)" == "$want" ]] && { best="$v"; break; }
  done
  printf '%s\n' "${best:-${!#}}"
}

PANEL='' FOUND=()
detect_panel() {
  local p
  FOUND=()
  for p in "${PANELS[@]}"; do
    "panel_$p"
    [[ -e "$ROOT$P_MARKER" ]] && FOUND+=("$p")
  done
  PANEL="${FOUND[0]:-}"
  [[ -z "$PANEL" ]] || "panel_$PANEL"
}
panel_version() {
  case "$PANEL" in
    hestia) sed -n "s/^VERSION='\([^']*\)'.*$/\1/p" "$ROOT$P_VERSION_FILE" ;;
    cyberpanel) json_tool pick version < "$ROOT$P_VERSION_FILE" 2>/dev/null || true ;;
    directadmin) "$ROOT$P_MARKER" v 2>/dev/null | awk '{print $NF}' || true ;;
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
  [[ -z "$PANEL" ]] || ((P_CONVERTS)) || say "$P_LABEL is surveyed and not converted: its conversion is not verified against a licensed server yet. Move its accounts to an xPanel server from xWHM (Transfers) instead"
}

ACCOUNTS=() # account <TAB> system user <TAB> home
# From the panel while it is here; from the record once it is being retired. A list that
# cannot be read is an error, never an empty server.
list_accounts() {
  local rows name
  ACCOUNTS=()
  if [[ -n "$(state_get steps/retire)" ]]; then
    for name in $(state_get accounts); do
      ACCOUNTS+=("$name	$(state_get "accounts/$name/user")	$(state_get "accounts/$name/home")")
    done
    return 0
  fi
  rows="$("${PANEL}_accounts" 2>/dev/null)" || return 1
  [[ -z "$rows" ]] || mapfile -t ACCOUNTS <<< "$rows"
}
nearest() { local p="$1"; while [[ ! -e "$p" ]]; do p="$(dirname "$p")"; done; printf '%s\n' "$p"; }
disk_kb() { { du -sk "$@" 2>/dev/null || true; } | awk '{s += $1} END {print s + 0}'; }

survey() {
  read_os
  detect_panel
  local refused version
  mapfile -t refused < <(refusals)
  say "Server    ${OS_NAME:-unknown system}"
  if [[ -z "$PANEL" ]]; then
    say "Panel     none found"
  else
    version="$(panel_version)"
    say "Panel     $P_LABEL ${version:-unknown version}"
    list_accounts || refused+=("the accounts of $P_LABEL could not be listed: its own tools do not answer")
    say ""
    say "Accounts (${#ACCOUNTS[@]})"
    printf '  %-32s %8s %10s %10s %10s\n' name domains databases mailboxes "disk MiB"
    local line name user home facts used=0 kb
    for line in "${ACCOUNTS[@]}"; do
      IFS=$'\t' read -r name user home <<< "$line"
      facts="$("${PANEL}_facts" "$name" 2>/dev/null || true)"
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
    # `forget`), as its backup and as its new copy.
    need=$(((used + data) * 2))
    say ""
    say "Space     the accounts hold $(((used + data) / 1024)) MiB; their backups and new copies need about $((need / 1024)) MiB; $((free / 1024)) MiB are free"
    ((need < free)) || refused+=("not enough free space to convert in place: $((need / 1024)) MiB needed, $((free / 1024)) MiB free. Install xPanel on another server and move the accounts to it from xWHM (Transfers, server to server), which needs no room here")

    say ""
    say "PHP"
    local -a can used_php
    read -ra can <<< "$(php_installable)"
    mapfile -t used_php < <("${PANEL}_php" | while read -r v; do php_version "$v"; done | sort -uV)
    local v
    for v in "${used_php[@]}"; do
      if [[ " ${can[*]} " == *" $v "* ]]; then note "PHP $v is in use and can be installed here"
      else note "PHP $v is in use and is not packaged for this system: its sites will run on PHP $(php_nearest "$v" "${can[@]}"), with a notice"; fi
    done
    ((${#used_php[@]} > 0)) || note "no site names a PHP version"

    say ""
    say "Convert will stop and remove (kept in $WORK until 'forget')"
    local -a stop
    mapfile -t stop < <(units "${P_SERVICES[@]}" "${STACK_SERVICES[@]}")
    note "${#stop[@]} services: ${stop[*]%.service}"
    note "$(retire_packages | wc -l) packages of $P_LABEL and of its web, mail, DNS, FTP and database servers"
    note "$(retire_paths | wc -l) folders and files of the old panel, moved, never deleted"
    note "the accounts' homes, the database folder and the mail folders, moved, never deleted"
    note "$P_FIREWALL_NOTE"
    [[ "$(docker ps -q 2>/dev/null | wc -l)" == 0 ]] || note "containers run on this server: xPanel leaves them and their ports as they are"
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
  state_fields / "panel=s:$PANEL" "panelLabel=s:$P_LABEL" "panelVersion=s:$(panel_version)" "os=s:${OS_NAME:-$OS_ID $OS_VERSION}"
}

capture_account() {
  local name="$1" user="$2" home="$3" file out unread
  say "Backing up $name with $P_LABEL's own tool"
  if ! file="$("${PANEL}_backup" "$name" "$WORK/accounts" 2> "$WORK/accounts/$name.log")" || [[ ! -s "$file" ]]; then
    state_fields "accounts/$name" "user=s:$user" "home=s:$home" capture=s:failed \
      "reason=s:the panel's backup tool failed: $(tail -n 1 "$WORK/accounts/$name.log" | cut -c1-300)"
    note "FAILED: see $WORK/accounts/$name.log"
    return 1
  fi
  chown 0:0 "$file" 2>/dev/null || true
  chmod 600 "$file"
  if ! out="$("$READER" read-backup "$file" 2>&1)"; then
    # One line: the reader may quote bytes of the archive after it.
    out="$(head -n 1 <<< "$out" | cut -c1-300)"
    state_fields "accounts/$name" "user=s:$user" "home=s:$home" capture=s:failed \
      "reason=s:the backup is not readable: $out"
    note "FAILED: the backup is not readable: $out"
    return 1
  fi
  # What the panel's tool could not read is in no backup: say so, never pass it over.
  unread="$(grep -cE 'Permission denied|Cannot open|Cannot stat|Cannot read|file changed as we read it|Input/output error' "$WORK/accounts/$name.log" || true)"
  state_fields "accounts/$name" "user=s:$user" "home=s:$home" capture=s:done reason=s: "unread=j:${unread:-0}" \
    "file=s:${file##*/}" "bytes=j:$(stat -c %s "$file")" "read=j:$(json_tool read <<< "$out")"
  note "readable: ${file##*/}, $(($(stat -c %s "$file") / 1048576)) MiB"
  ((${unread:-0} == 0)) || note "NOT IN THE BACKUP: $P_LABEL could not read some files ($unread messages); see $WORK/accounts/$name.log"
}

# Site answers, mailbox message counts and database table and row counts, as plain rows.
probe_sites() {
  local out="$1" domain address addresses code
  : > "$out"
  command -v curl > /dev/null || return 0
  # Some panels' web servers listen on the server's own address only: ask each in turn.
  addresses="$(hostname -I 2>/dev/null || true) 127.0.0.1"
  for domain in $(json_tool domains "$STATE"); do
    code=000
    for address in $addresses; do
      [[ "$address" != *:* ]] || continue
      code="$(curl -s -k -L --max-redirs 3 -o /dev/null --connect-timeout 5 -m 20 -w '%{http_code} after %{num_redirects} redirects' \
        --resolve "$domain:80:$address" --resolve "$domain:443:$address" "http://$domain/" || true)"
      [[ "$code" == 000* ]] || break
    done
    printf 'site\t%s\t%s\n' "$domain" "$code" >> "$out"
  done
}
probe_data() {
  local out="$1" mysql_run="$2" dirs="$3" sub="$4" dir db
  # shellcheck disable=SC2086
  for dir in $ROOT$dirs; do
    [[ -d "$dir/$sub" && "$(basename "$(dirname "$dir")")" == *.* ]] || continue
    printf 'mail\t%s@%s\t%s\n' "${dir##*/}" "$(basename "$(dirname "$dir")")" \
      "$(find "$dir/$sub" -type f \( -path '*/cur/*' -o -path '*/new/*' \) | wc -l)" >> "$out"
  done
  while IFS= read -r db; do
    [[ -n "$db" ]] || continue
    $mysql_run -Ne "set session group_concat_max_len=16777216; select concat('select ', quote(table_schema), ', count(*), sum(c) from (', group_concat(concat('select count(*) c from \`', table_schema, '\`.\`', table_name, '\`') separator ' union all '), ') t') from information_schema.tables where table_schema='$db' and table_type='BASE TABLE' group by table_schema" 2>/dev/null \
      | $mysql_run -N 2>/dev/null | awk -F'\t' '{print "db\t" $1 "\t" $2 " tables\t" $3 " rows"}' >> "$out" || true
  done < <($mysql_run -Ne "select schema_name from information_schema.schemata where schema_name not in ('mysql','information_schema','performance_schema','sys','psa','apsc','cyberpanel','roundcube','roundcubemail','phpmyadmin','horde','leechprotect','cphulkd','eximstats','modsec','whmxfer')" 2>/dev/null || true)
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

capture() {
  ready
  [[ -z "$(state_get steps/retire)" ]] || die "the old panel is already being retired: run '$0 convert' to go on"
  local line name user home failed=0 wanted=("$@")
  state_set steps/survey "done"
  state_set steps/capture running
  for line in "${ACCOUNTS[@]}"; do
    IFS=$'\t' read -r name user home <<< "$line"
    ((${#wanted[@]} == 0)) || [[ " ${wanted[*]} " == *" $name "* ]] || continue
    # A backup that is already here and was read stays; `convert` takes the last ones itself.
    if [[ "${FRESH:-0}" == 0 && "$(state_get "accounts/$name/capture")" == "done" && -s "$WORK/accounts/$(state_get "accounts/$name/file")" ]]; then
      say "Kept the backup of $name made earlier"
      continue
    fi
    capture_account "$name" "$user" "$home" || failed=$((failed + 1))
  done
  for name in "${wanted[@]}"; do
    grep -q "^$name	" <<< "$(printf '%s\n' "${ACCOUNTS[@]}")" || { note "no account named $name on this server"; failed=$((failed + 1)); }
  done
  capture_settings
  # `convert` asks the sites before it stops them, and counts mail and rows after.
  [[ "${FRESH:-0}" == 1 ]] || probe_sites "$WORK/probe-before.tsv"
  probe_data "$WORK/probe-before.tsv" "${PANEL}_mysql" "$P_MAILDIRS" "$P_MAILDIR_SUB"
  if ((failed > 0)); then
    state_set steps/capture failed
    die "$failed account(s) have no readable backup; nothing else was changed. Fix the cause and run capture again"
  fi
  ((${#wanted[@]} > 0)) && state_set steps/capture partial || state_set steps/capture "done"
  say "Backups are in $WORK/accounts, the server's settings in $WORK/server."
}

# --- Retire the old panel ------------------------------------------------------------------------

retire_packages() {
  if [[ "$OS_FAMILY" == debian ]]; then installed "${P_PACKAGES[@]}" "${STACK_PACKAGES_DEBIAN[@]}"
  else installed "${P_PACKAGES[@]}" "${STACK_PACKAGES_RHEL[@]}"; fi
}
# Paths of the old panel that exist, as `kind <TAB> path`: its own files and package sources go
# to old-panel/, data to data/.
retire_paths() {
  local p match name line
  for p in "${P_MOVE[@]}" "${P_SOURCES[@]}" "${STACK_CONFIG[@]}"; do
    # shellcheck disable=SC2086
    for match in $ROOT$p; do
      if exists_any "$match"; then printf 'old-panel\t%s\n' "${match#"$ROOT"}"; fi
    done
  done | awk '!seen[$0]++'
  {
    for p in "${P_DATA[@]}"; do printf '%s\n' "$p"; done
    for line in "${ACCOUNTS[@]}"; do IFS=$'\t' read -r _ _ p <<< "$line"; printf '%s\n' "$p"; done
  } | while IFS= read -r p; do
    # A home is a folder of its own below another one, never a system folder.
    if [[ "$p" == /*/* ]] && exists_any "$ROOT$p"; then printf 'data\t%s\n' "$p"; fi
  done | awk -F'\t' '{for (i in seen) if ($2 == seen[i] || index($2, seen[i] "/") == 1) next; seen[NR] = $2; print}'
  for p in /var/spool/cron/crontabs /var/spool/cron; do
    for name in $(retire_users); do
      if [[ -f "$ROOT$p/$name" ]]; then printf 'old-panel\t%s\n' "$p/$name"; fi
    done
  done
}
# The panel's own users and every user whose home is an account's home or inside one.
retire_users() {
  local line home u
  {
    for u in "${P_USERS[@]}"; do printf '%s\n' "$u"; done
    for line in "${ACCOUNTS[@]}"; do
      IFS=$'\t' read -r _ u home <<< "$line"
      printf '%s\n' "$u"
      [[ "$home" == /*/* ]] && awk -F: -v h="$home" '$6 == h || index($6, h "/") == 1 {print $1}' "$ROOT/etc/passwd"
    done
  } | sort -u | while IFS= read -r u; do
    # Never root or another administrator, whatever a panel's files say.
    [[ -n "$u" ]] && awk -F: -v u="$u" '$1 == u && $3 != 0 {found = 1} END {exit !found}' "$ROOT/etc/passwd" && printf '%s\n' "$u"
  done
  return 0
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
  local kind="$1" path="$2" base="$WORK/$1" dest
  [[ -e "$ROOT$path" || -L "$ROOT$path" ]] || return 0
  case "$path" in
    / | /bin | /boot | /dev | /etc | /home | /lib | /lib64 | /opt | /proc | /root | /run | /sbin | /srv | /sys | /tmp | /usr | /usr/local | /var | /var/lib | /var/www)
      die "refusing to move $path: it is the system's, not the old panel's" ;;
  esac
  if [[ "$(stat -c %d "$(dirname "$ROOT$path")")" != "$(stat -c %d "$(nearest "$WORK")")" ]]; then
    base="$(df -P "$(dirname "$ROOT$path")" | awk 'NR == 2 {print $6}')/.xpanel-conversion/$kind"
  fi
  dest="$base$path"
  if ((DRY)); then printf '  would move %s to %s\n' "$path" "$dest"; return 0; fi
  [[ ! -e "$dest" ]] || dest="$dest.$(date -u +%Y%m%dT%H%M%SZ)"
  mkdir -p "$(dirname "$dest")"
  mv -- "$ROOT$path" "$dest"
  printf '%s\t%s\n' "$path" "$dest" >> "$MOVED"
  printf '  moved %s\n' "$path"
}

retire() {
  local -a services packages users
  local kind path u unit left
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
  if [[ -n "$P_UNMOUNT" ]] && grep -q " $P_UNMOUNT/" /proc/mounts 2>/dev/null; then
    say "   Unmount what is mounted below $P_UNMOUNT"
    while read -r path; do run_step "unmount $path" umount -l "$path"; done \
      < <(awk -v p="$P_UNMOUNT/" 'index($2, p) == 1 {print $2}' /proc/mounts | sort -r)
  fi
  "${PANEL}_retire"
  # Settings folders go before their packages, so that the package manager finds nothing of
  # theirs to delete; program folders go after, so that each package's own removal script
  # still finds its tools and only what no package owned is left to move.
  say "3. Move the accounts' data and the settings of the old panel and its servers"
  while IFS=$'\t' read -r kind path; do
    [[ "$kind" == data || "$path" == /etc/* ]] && move_aside "$kind" "$path"
  done < <(retire_paths)
  say "4. Remove ${#packages[@]} packages with the package manager"
  if ((${#packages[@]} > 0)); then
    if ((DRY)); then
      if [[ "$OS_FAMILY" == debian ]]; then apt-get -s -q --allow-change-held-packages purge -- "${packages[@]}" 2>&1 | sed -n 's/^Purg \([^ ]*\).*$/  would remove \1/p; s/^E: /  the package manager refuses: /p' || true
      else dnf remove --assumeno --noautoremove -- "${packages[@]}" 2>&1 | awk '$1 !~ /:$/ && NF >= 5 && $3 ~ /^[0-9]/ {print "  would remove " $1} /^Error|^Problem/ {print "  the package manager refuses: " $0}' || true; fi
    elif [[ "$OS_FAMILY" == debian ]]; then apt-get -y -q --allow-change-held-packages purge -- "${packages[@]}"
    else dnf -y -q remove --noautoremove -- "${packages[@]}"; fi
  fi
  say "5. Move what is left of the old panel's own folders"
  while IFS=$'\t' read -r kind path; do
    [[ "$kind" == data || "$path" == /etc/* ]] || move_aside "$kind" "$path"
  done < <(retire_paths)
  # A package that stays (a shared library's settings) gets back the files it kept in a moved folder.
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
      if [[ "$OS_FAMILY" == debian ]]; then apt-get -y -q install --reinstall -o Dpkg::Options::=--force-confmiss -- "${left[@]}" || true
      else dnf -y -q reinstall -- "${left[@]}" || true; fi
    fi
  fi
  say "6. Delete ${#users[@]} users of the old panel and its accounts (their files were moved, the list is kept)"
  for u in "${users[@]}"; do
    ((DRY)) || pkill -KILL -u "$u" 2>/dev/null || true
    run_step "delete user $u" userdel "$u" || note "could not delete user $u; going on"
  done
  say "7. Take the old panel's jobs out of root's schedule"
  if ((DRY)); then
    crontab -l 2>/dev/null | grep -E "$P_CRON_MARK" | sed 's/^/  would remove: /' || true
  elif crontab -l > /dev/null 2>&1; then
    crontab -l | grep -vE "$P_CRON_MARK" | crontab - || true
  fi
  ((DRY)) || systemctl daemon-reload
}

# --- Install and import --------------------------------------------------------------------------

INSTALL_ARGS=()
# The roles the old panel served, then what the operator added.
install_command() {
  local address
  address="$(ip -4 route get 1.1.1.1 2>/dev/null | sed -n 's/^.* src \([0-9.]*\).*$/\1/p')"
  printf '%s\n' "$INSTALLER" --new-install --with-mail --with-ftp --with-mariadb
  [[ -z "$address" ]] || printf '%s\n' --with-dns "--dns-address=$address"
  ((${#INSTALL_ARGS[@]} == 0)) || printf '%s\n' "${INSTALL_ARGS[@]}"
}

api() { /usr/local/bin/xwhmapi "$@"; }
# Waits at most `$1` seconds until the command that follows prints something.
wait_for() {
  local deadline=$((SECONDS + $1)) got
  shift
  while ((SECONDS < deadline)); do
    got="$("$@" || true)"
    [[ -z "$got" ]] || { printf '%s\n' "$got"; return 0; }
    sleep 5
  done
  return 1
}

install_php() {
  local -a want can replaced=()
  local v view fallback
  mapfile -t want < <(for v in $(state_get accounts); do state_get "accounts/$v/read/php"; done | sort -uV)
  view="$(api GET /api/server/php/manage)"
  mapfile -t can < <(json_tool pick installable <<< "$view" | sort -V)
  for v in "${want[@]}"; do
    if grep -qx "$v" <<< "$(json_tool php <<< "$view")"; then
      note "PHP $v is installed"
    elif [[ " ${can[*]} " == *" $v "* ]]; then
      say "Installing PHP $v"
      api POST /api/server/php/manage/apply "expectedRevision=$(json_tool pick revision <<< "$view")" "version=$v" operation=install-version > /dev/null \
        && wait_for 1800 php_ready "$v" > /dev/null || { notice "PHP $v could not be installed: its sites run on the default PHP version"; continue; }
      view="$(api GET /api/server/php/manage)"
    else
      fallback="$(php_nearest "$v" "${can[@]:-$v}")"
      notice "PHP $v cannot be installed on this system: its sites run on another version, named on each account"
      replaced+=("\"$v\": \"$fallback\"")
    fi
  done
  local IFS=,
  state_json php/replaced "{${replaced[*]}}"
}
php_ready() { api GET /api/server/php/manage | json_tool php | grep -x "$1" || true; }

record_of() { api GET /api/transfers/cpanel-imports | json_tool record "$1"; }
record_in() { # the record once it left the given states
  local rec
  rec="$(record_of "$1")"
  [[ -z "$rec" || " $2 " == *" $(json_tool pick state <<< "$rec") "* ]] || printf '%s\n' "$rec"
}

import_account() {
  local name="$1" file id rec state indices i
  file="$(state_get "accounts/$name/file")"
  id="$(state_get "accounts/$name/importId")"
  if [[ -z "$id" ]]; then
    # The import takes the file out of the inbox with a rename: no second copy on the disk.
    mkdir -p "$XPANEL_INBOX"
    chmod 700 "$XPANEL_INBOX"
    [[ -e "$XPANEL_INBOX/$file" ]] || mv -- "$WORK/accounts/$file" "$XPANEL_INBOX/$file"
    id="$(api POST /api/transfers/cpanel-imports "filename=$file" inbox:=true | json_tool pick cpanelImport/id)"
    [[ -n "$id" ]] || { import_failed "$name" "xPanel did not take the backup from its inbox"; return 1; }
    state_set "accounts/$name/importId" "$id"
  fi
  rec="$(wait_for 86400 record_in "$id" "fetching inspecting uploading")" || { import_failed "$name" "reading the backup did not finish"; return 1; }
  state="$(json_tool pick state <<< "$rec")"
  if [[ "$state" == review ]]; then
    indices=''
    for ((i = 0; i < $(state_get "accounts/$name/read/cleanup"); i++)); do indices+="${indices:+,}$i"; done
    api PATCH "/api/transfers/cpanel-imports/$id" action=import "expectedRevision=$(json_tool pick revision <<< "$rec")" \
      planFromSource:=true "cleanup:=[$indices]" "importMailRouting:=$(state_get "accounts/$name/read/mailRouting")" > "$WORK/accounts/$name.import.log" 2>&1 \
      || { import_failed "$name" "$(json_tool pick message < "$WORK/accounts/$name.import.log" 2>/dev/null || tail -c 300 "$WORK/accounts/$name.import.log")"; return 1; }
    rec="$(wait_for 86400 record_in "$id" "review importing")" || { import_failed "$name" "the import did not finish"; return 1; }
    state="$(json_tool pick state <<< "$rec")"
  fi
  if [[ "$state" != imported ]]; then
    import_failed "$name" "$(json_tool pick error <<< "$rec")"
    return 1
  fi
  state_json "accounts/$name/result" "$(json_tool json result <<< "$rec")"
  state_json "accounts/$name/importNotices" "$(json_tool json unmapped <<< "$rec")"
  state_set "accounts/$name/importReason" ""
  state_set "accounts/$name/import" "done"
  rm -f "$WORK/accounts/$name.import.log"
  note "imported $name"
}
import_failed() {
  state_set "accounts/$1/import" failed
  state_set "accounts/$1/importReason" "${2:-unknown}. Its backup is kept in xPanel's import records: finish it in xWHM, Transfers"
  note "FAILED $1: ${2:-unknown}"
}

# --- Convert -------------------------------------------------------------------------------------

step_done() { [[ "$(state_get "steps/$1")" == "done" ]]; }

convert() {
  local yes=0 name answer failed=0 unit
  local -a command stopped=()
  while (($# > 0)); do
    case "$1" in
      --yes) yes=1 ;;
      --dry-run) DRY=1 ;;
      --) shift; INSTALL_ARGS=("$@"); break ;;
      *) die "unknown option $1 (the installer's own options go after --)" ;;
    esac
    shift
  done
  ((DRY)) || [[ -z "$ROOT" ]] || die "a fixture tree can only be planned: add --dry-run"
  [[ -f "$INSTALLER" ]] || die "scripts/install.sh is missing beside this script: run it from an extracted xPanel release"

  if [[ -n "$(state_get steps/retire)" ]]; then
    # The panel is gone or going: its table and the accounts come from the record.
    read_os
    PANEL="$(state_get panel)"
    "panel_$PANEL"
    list_accounts
  elif ((DRY)); then
    check
  else
    ready
  fi
  mapfile -t command < <(install_command)
  # Whoever runs this must still be able to sign in when the old panel's users are gone.
  local me="${SUDO_USER:-$(logname 2>/dev/null || true)}"
  [[ -z "$me" || "$me" == root ]] || ! grep -qx "$me" <<< "$(retire_users)" \
    || die "you are signed in as $me, a user of the old panel that the conversion removes: sign in as root with a key"

  if ((DRY)); then
    say "Plan for $P_LABEL on ${OS_NAME:-this system}. A dry run changes nothing."
    say ""
    say "A. Check the xPanel release with the installer's own dry run:"
    say "   bash ${command[*]} --dry-run"
    say "B. Ask every site for its answer, stop the sites and mail, take the last backup of each of"
    say "   ${#ACCOUNTS[@]} accounts and prove it readable, count the mail and the database rows"
    say "C. Retire $P_LABEL"
    retire
    say "D. Update the system's packages"
    say "E. Install xPanel:"
    say "   bash ${command[*]}"
    say "F. Remove the packages nothing needs any more"
    say "G. Install the PHP versions the sites use, where this system has them; say which it has not"
    say "H. Import every account from its backup: user name, passwords, domains, databases, mail, DNS, certificates"
    say "I. Ask the sites and count again, compare with before, and report"
    return 0
  fi

  if [[ -z "$(state_get steps/retire)" ]]; then
    say "Checking the xPanel release before anything changes"
    bash "${command[@]}" --dry-run > "$WORK/install-plan.log" 2>&1 \
      || die "the installer refused its dry run; nothing was changed. See $WORK/install-plan.log: $(tail -n 1 "$WORK/install-plan.log")"
    if ((!yes)); then
      say "This converts the server to xPanel now."
      say "  Effect: $P_LABEL is stopped and removed. Every site, mailbox and database on this server is"
      say "          offline until its account is imported again."
      say "  Kept:   the old panel, the accounts' files, databases and mail are moved to $WORK, not deleted."
      say "  Undo:   restore the machine's snapshot. Without one: reinstall $P_LABEL and restore each account"
      say "          from its backup with its own restore tool. The backups are in $WORK/accounts, and"
      say "          with xPanel's import records (xWHM, Transfers) once xPanel has taken them."
      read -r -p "Convert this server now? [y/N] " answer
      [[ "$answer" == y || "$answer" == Y ]] || die "not converted; nothing was changed"
    fi
    probe_sites "$WORK/probe-before.tsv"
    say "Stopping the sites and mail so that the last backups are complete"
    for unit in $(units apache2 httpd nginx lshttpd lsws openlitespeed exim4 exim postfix vsftpd pure-ftpd pure-ftpd-mysql proftpd cron crond); do
      systemctl is-active -q "$unit" && systemctl stop "$unit" && stopped+=("$unit")
    done
    # Its own shell: a backup that fails ends the capture, and the sites come back.
    if ! (FRESH=1 capture); then
      ((${#stopped[@]} == 0)) || systemctl start "${stopped[@]}" || true
      die "the last backups are not complete: the sites run again and nothing was removed"
    fi
  fi

  if ! step_done retire; then
    state_set steps/retire running
    list_accounts
    say "Retiring $P_LABEL"
    retire
    systemctl start cron 2>/dev/null || systemctl start crond 2>/dev/null || true
    state_set steps/retire "done"
  fi
  if ! step_done update; then
    state_set steps/update running
    say "Updating the system's packages"
    if [[ "$OS_FAMILY" == debian ]]; then apt-get -q update && apt-get -y -q -o Dpkg::Options::=--force-confold dist-upgrade
    else dnf -y -q upgrade --refresh; fi || die "the system's packages could not be updated. Fix the package sources and run '$0 convert' again: it goes on from here"
    state_set steps/update "done"
  fi
  if ! step_done install; then
    state_set steps/install running
    say "Installing xPanel"
    bash "${command[@]}" || { state_set steps/install failed; die "the xPanel installer failed. Fix the cause it names and run '$0 convert' again: it goes on from here"; }
    state_set steps/install "done"
  fi
  if ! step_done tidy; then
    # After the install, so that what xPanel uses is no longer an orphan of the old panel.
    say "Removing the packages nothing needs any more"
    if [[ "$OS_FAMILY" == debian ]]; then apt-get -y -q autoremove --purge
    else dnf -y -q autoremove; fi > "$WORK/tidy.log" 2>&1 \
      || notice "The packages nothing needs any more could not be removed: see $WORK/tidy.log"
    state_set steps/tidy "done"
  fi
  if ! step_done php; then
    state_set steps/php running
    install_php
    state_set steps/php "done"
  fi
  state_set steps/import running
  say "Importing the accounts"
  for name in $(state_get accounts); do
    [[ "$(state_get "accounts/$name/import")" == "done" ]] && continue
    import_account "$name" || failed=$((failed + 1))
  done
  ((failed > 0)) && state_set steps/import failed || state_set steps/import "done"
  say "Comparing with the server before"
  probe_sites "$WORK/probe-after.tsv"
  probe_data "$WORK/probe-after.tsv" "$(mysql_client) --defaults-extra-file=/etc/xpanel/mariadb-admin.cnf" '/home/*/mail/*/*' ''
  state_set steps/probe "done"
  notice "$P_FIREWALL_NOTE. Set the firewall in xWHM; the old rules are in $WORK/server/firewall"
  notice "The old server's settings are kept in $WORK/server and are not applied by themselves: review PHP, MariaDB and mail settings there"
  notice "A new kernel or system library may wait for a restart: restart the server once the sites are checked"
  printf '%s\n' "$(state_get notices)" "${NOTICES[@]}" | sort -u | state_list notices
  report
  ((failed == 0)) || die "$failed account(s) were not imported; the others are live. Their backups are kept"
}

report() {
  [[ -f "$STATE" ]] || die "no conversion was started here: run '$0 survey'"
  json_tool report "$STATE" "$WORK"
}

forget() {
  [[ -d "$WORK" ]] || die "there is no conversion folder on this server"
  local answer name dest missing=()
  [[ -z "$(state_get steps/retire)" ]] || step_done install \
    || die "the conversion is not finished: the old panel's data in $WORK is the only copy until xPanel is installed and the accounts are imported"
  for name in $(state_get accounts); do
    [[ -z "$(state_get steps/retire)" || "$(state_get "accounts/$name/import")" == "done" ]] || missing+=("$name")
  done
  if [[ "${1:-}" != --yes ]]; then
    say "This deletes $WORK and what was moved out of the old panel's way: the old panel's"
    say "files, the accounts' old homes, the old database folder, the old mail folders and the backups"
    say "that xPanel did not take. It cannot be undone."
    ((${#missing[@]} == 0)) || say "NOT IMPORTED, and lost with it unless finished in xWHM first: ${missing[*]}"
    read -r -p "Delete them now? [y/N] " answer
    [[ "$answer" == y || "$answer" == Y ]] || die "nothing was deleted"
  fi
  while IFS=$'\t' read -r _ dest; do
    [[ "$dest" != */.xpanel-conversion/* ]] || rm -rf -- "${dest%%/.xpanel-conversion/*}/.xpanel-conversion"
  done < <(cat "$MOVED" 2>/dev/null || true)
  rm -rf -- "$WORK"
  say "The conversion folder is gone."
}

usage() {
  cat << EOF
Usage: $0 <step>
  survey                       what is on this server and whether it can be converted
  capture [account ...]        back up every account (or the named ones) and prove each backup readable
  convert [--dry-run] [--yes] -- <options of scripts/install.sh: --artifact=... and the rest>
                               retire the old panel, install xPanel, import the accounts, compare
  report                       what happened
  forget [--yes]               delete the conversion folder when the result is accepted
EOF
}

main() {
  local step="${1:-}"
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
