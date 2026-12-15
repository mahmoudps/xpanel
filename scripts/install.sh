#!/usr/bin/env bash
# xPanel Bootstrap Installer & Dry-Run Verifier
# Distribution package plans (live installation qualification is still required):
#   - Ubuntu 22.04 LTS (jammy) & Ubuntu 24.04 LTS (noble) via apt-get
#   - CentOS Stream 9/10, AlmaLinux 9, Rocky Linux 9 via dnf
set -euo pipefail
# Retain the local runtime for text-only cross-platform dry-run before fixing the host PATH.
UNIT_RENDER_NODE="${XPANEL_NODE_BIN:-$(command -v node || true)}"
export PATH=/usr/sbin:/usr/bin:/sbin:/bin
unset NODE_OPTIONS NODE_PATH

DRY_RUN=0
EL_SOURCE_BUILD=""
OS_RELEASE_FILE="${XPANEL_OS_RELEASE:-/etc/os-release}"
ENGINE="apache"
PHP_VERSION="8.3"
APACHE_MPM=""
WITH_MAIL=0
WITH_DNS=0
WITH_FTP=0
WITH_MARIADB=0
WITH_MODSECURITY=0
INSTALL_ROOT="/opt/xpanel"
INSTALL_SOURCE_ROOT="$INSTALL_ROOT"
PROGRAM_ROOT="$INSTALL_ROOT"
NEW_INSTALL=0
RESUME_PREPARED=0
RESUME_DNS_BINDING=""
KERNEL_SNAPSHOT=""
NEW_INSTALL_ARGS=()
DNS_ADDRESS=""
FRESH_DNS=0
FRESH_MARIADB=0
INSTALL_JOURNAL="/var/lib/xpanel/install-journal.json"
SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)"
PINNED_NODE_VERSION="$(tr -d '\r\n' < "$SCRIPT_DIR/../.node-version")"
NODE_BIN="${XPANEL_NODE_BIN:-/usr/bin/node}"
AGENT_GID="ALLOCATED_AT_INSTALL"
BACKUP_STAMP="$(date -u +%Y%m%dT%H%M%SZ).$$"
MANAGEMENT_TLS_ARGS=()

for arg in "$@"; do
  case "$arg" in
    --dry-run)
      DRY_RUN=1
      ;;
    --el-source-build=*)
      EL_SOURCE_BUILD="${arg#*=}"
      ;;
    --new-install)
      [[ "$NEW_INSTALL" -eq 0 ]] || { echo "ERROR: Select exactly one installation mode." >&2; exit 1; }
      NEW_INSTALL=1
      PROGRAM_ROOT=/opt/xpanel/current
      ;;
    --resume-prepared)
      [[ "$NEW_INSTALL" -eq 0 ]] || { echo "ERROR: Select exactly one installation mode." >&2; exit 1; }
      NEW_INSTALL=1
      RESUME_PREPARED=1
      PROGRAM_ROOT=/opt/xpanel/current
      ;;
    --kernel-snapshot=*)
      [[ -z "$KERNEL_SNAPSHOT" ]] || { echo "ERROR: Duplicate kernel snapshot." >&2; exit 1; }
      KERNEL_SNAPSHOT="${arg#*=}"
      [[ "$KERNEL_SNAPSHOT" =~ ^[0-9]{8}T[0-9]{6}Z$ ]] || { echo "ERROR: Kernel snapshot must be a UTC timestamp." >&2; exit 1; }
      ;;
    --artifact=*|--artifact-sha256=*|--release-trust-file=*|--release-keys-file=*)
      NEW_INSTALL_ARGS+=("$arg")
      ;;
    --dns-address=*)
      DNS_ADDRESS="${arg#*=}"
      ;;
    --os-release=*)
      OS_RELEASE_FILE="${arg#*=}"
      ;;
    --engine=*)
      ENGINE="${arg#*=}"
      ;;
    --php=*)
      PHP_VERSION="${arg#*=}"
      ;;
    --apache-mpm=*)
      APACHE_MPM="${arg#*=}"
      ;;
    --with-mail)
      WITH_MAIL=1
      ;;
    --without-mail)
      WITH_MAIL=0
      ;;
    --with-dns)
      WITH_DNS=1
      ;;
    --without-dns)
      WITH_DNS=0
      ;;
    --with-ftp)
      WITH_FTP=1
      ;;
    --without-ftp)
      WITH_FTP=0
      ;;
    --with-mariadb)
      WITH_MARIADB=1
      ;;
    --without-mariadb)
      WITH_MARIADB=0
      ;;
    --with-modsecurity)
      WITH_MODSECURITY=1
      ;;
    --management-hostname=*|--management-address=*|--acme-email=*|--accept-acme-terms)
      MANAGEMENT_TLS_ARGS+=("$arg")
      ;;
    --help|-h)
      echo "Usage: $0 [--dry-run] [--new-install|--resume-prepared --artifact=FILE --artifact-sha256=HEX --release-trust-file=FILE --release-keys-file=FILE] [--kernel-snapshot=YYYYMMDDTHHMMSSZ] [--os-release=/etc/os-release] [--engine=apache|openlitespeed] [--php=8.3] [--apache-mpm=itk] [--with-mail] [--with-dns --dns-address=IP] [--with-ftp] [--with-mariadb] [--with-modsecurity] [--management-hostname=NAME --management-address=IP --acme-email=EMAIL --accept-acme-terms]"
      echo "Prepared recovery with DNS requires an empty Ubuntu 24.04 amd64 vendor BIND package, inactive or awaiting a verified failed restart."
      exit 0
      ;;
    *)
      echo "Unknown option: $arg" >&2
      exit 1
      ;;
  esac
done

if [[ "$NEW_INSTALL" -eq 0 && ( ${#NEW_INSTALL_ARGS[@]} -gt 0 || -n "$DNS_ADDRESS" || -n "$KERNEL_SNAPSHOT" ) ]]; then
  echo "ERROR: Explicit release trust and DNS address options require --new-install." >&2
  exit 1
fi
if [[ "$NEW_INSTALL" -eq 1 && "$DRY_RUN" -eq 1 ]]; then
  "$NODE_BIN" "$SCRIPT_DIR/install-bootstrap.mjs" plan "${NEW_INSTALL_ARGS[@]}" > /dev/null
fi

if [[ ! -f "$OS_RELEASE_FILE" ]]; then
  echo "ERROR: OS release file not found at $OS_RELEASE_FILE" >&2
  exit 1
fi

if [[ ! "$PINNED_NODE_VERSION" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
  echo "ERROR: .node-version must contain one exact stable Node version." >&2
  exit 1
fi

# TLS is an explicit complete option bundle. Planning validates it without DNS,
# issuance, privileged files or service changes; no partial settings are adopted.
if ((${#MANAGEMENT_TLS_ARGS[@]})); then
  [[ "$("$NODE_BIN" --version)" == "v$PINNED_NODE_VERSION" ]] || { echo "ERROR: Management TLS requires the pinned Node runtime." >&2; exit 1; }
  "$NODE_BIN" "$SCRIPT_DIR/management-tls.mjs" plan "${MANAGEMENT_TLS_ARGS[@]}" > /dev/null
fi

# Parse os-release safely without executing arbitrary shell code
OS_ID=""
OS_VERSION_ID=""
OS_PRETTY_NAME=""
OS_CODENAME=""
while IFS='=' read -r k v; do
  v="${v%\"}"
  v="${v#\"}"
  case "$k" in
    ID) OS_ID="$v" ;;
    VERSION_ID) OS_VERSION_ID="$v" ;;
    PRETTY_NAME) OS_PRETTY_NAME="$v" ;;
    VERSION_CODENAME) OS_CODENAME="$v" ;;
  esac
done < <(grep -E '^(ID|VERSION_ID|PRETTY_NAME|VERSION_CODENAME)=' "$OS_RELEASE_FILE" || true)

OS_FAMILY=""
PKG_MGR=""
OS_MAJOR="${OS_VERSION_ID%%.*}"

case "$OS_ID" in
  ubuntu)
    if [[ "$OS_VERSION_ID" != "22.04" && "$OS_VERSION_ID" != "24.04" ]]; then
      echo "ERROR: Unsupported Ubuntu version '$OS_VERSION_ID' (supported: 22.04, 24.04)" >&2
      exit 1
    fi
    OS_FAMILY="debian"
    PKG_MGR="apt-get"
    [[ -z "$APACHE_MPM" ]] && APACHE_MPM="itk"
    ;;
  centos|almalinux|rocky)
    if [[ "$OS_MAJOR" != "9" && "$OS_MAJOR" != "10" ]]; then
      echo "ERROR: Unsupported Enterprise Linux version '$OS_VERSION_ID' for '$OS_ID' (supported: 9, 10)" >&2
      exit 1
    fi
    OS_FAMILY="rhel"
    PKG_MGR="dnf"
    # EL builds mpm-itk from pinned source; prefork is refused like everywhere else.
    [[ -z "$APACHE_MPM" ]] && APACHE_MPM="itk"
    ;;
  *)
    echo "ERROR: Unsupported distribution ID='$OS_ID' VERSION_ID='$OS_VERSION_ID'" >&2
    exit 1
    ;;
esac

if [[ -n "$KERNEL_SNAPSHOT" && "$OS_ID" != ubuntu ]]; then
  echo "ERROR: Historical kernel snapshots are supported only for Ubuntu." >&2
  exit 1
fi

PHP_COMPACT="${PHP_VERSION//./}"
if [[ "$OS_FAMILY" == "debian" ]]; then
  BOOTSTRAP_PACKAGES=(software-properties-common ca-certificates curl gnupg adduser acl openssl zstd logrotate python3)
  REPOSITORY_SOURCES=(universe ppa:ondrej/php)
  REPOSITORY_PACKAGES=()
  PHP_JSON_PACKAGE="php7.4-json"
  PACKAGES=(
    nginx
    acl
    apache2
    libapache2-mpm-itk
    apache2-suexec-custom
    libapache2-mod-fcgid
    postgresql
    redis-server
    openssh-server
    sudo
    nftables
    quota
    certbot
    lighttpd
    lighttpd-mod-webdav
    python3-radicale
    git
    gcc
    libc6-dev
    "php${PHP_VERSION}-fpm"
    "php${PHP_VERSION}-cgi"
    "php${PHP_VERSION}-cli"
    "php${PHP_VERSION}-common"
    "php${PHP_VERSION}-mysql"
    "php${PHP_VERSION}-pgsql"
    "php${PHP_VERSION}-curl"
    "php${PHP_VERSION}-gd"
    "php${PHP_VERSION}-mbstring"
    "php${PHP_VERSION}-xml"
    "php${PHP_VERSION}-intl"
    "php${PHP_VERSION}-bcmath"
    "php${PHP_VERSION}-soap"
    "php${PHP_VERSION}-opcache"
    "php${PHP_VERSION}-zip"
    "php${PHP_VERSION}-readline"
    "php${PHP_VERSION}-sqlite3"
    php-pear
    awstats
    webalizer
    libgeoip2-perl
  )
  [[ "$WITH_MARIADB" -eq 1 ]] && PACKAGES+=(mariadb-server)
  [[ "$WITH_MAIL" -eq 1 ]] && PACKAGES+=(postfix opendkim dovecot-core dovecot-imapd dovecot-pop3d dovecot-lmtpd dovecot-sieve dovecot-managesieved dovecot-fts-xapian)
  [[ "$WITH_DNS" -eq 1 ]] && PACKAGES+=(pdns-server pdns-backend-bind bind9-utils dnsutils)
  [[ "$WITH_FTP" -eq 1 ]] && PACKAGES+=(pure-ftpd)
  [[ "$WITH_MODSECURITY" -eq 1 ]] && PACKAGES+=(libapache2-mod-security2 modsecurity-crs)
else
  # EL 9 and 10 ship dnf 4; its post-transaction-actions plugin re-applies Compiler Access after compiler updates.
  BOOTSTRAP_PACKAGES=(dnf-plugins-core acl policycoreutils-python-utils openssl zstd python3-dnf-plugin-post-transaction-actions logrotate)
  REPOSITORY_SOURCES=(crb)
  EPEL_PACKAGES=(epel-release)
  if [[ "$OS_ID" == "centos" ]]; then
    EPEL_PACKAGES=("https://dl.fedoraproject.org/pub/epel/epel-release-latest-${OS_MAJOR}.noarch.rpm")
    [[ "$OS_MAJOR" -eq 9 ]] && EPEL_PACKAGES+=(https://dl.fedoraproject.org/pub/epel/epel-next-release-latest-9.noarch.rpm)
  fi
  REMI_RELEASE_PACKAGE="https://rpms.remirepo.net/enterprise/remi-release-${OS_MAJOR}.rpm"
  REPOSITORY_PACKAGES=("${EPEL_PACKAGES[@]}" "$REMI_RELEASE_PACKAGE")
  PHP_JSON_PACKAGE="php74-php-json"
  REDIS_PKG="redis"
  if [[ "$OS_MAJOR" -ge 10 ]]; then
    REDIS_PKG="valkey"
  fi
  PACKAGES=(
    nginx
    acl
    httpd
    mod_ssl
    mod_fcgid
    php-fpm
    "php${PHP_COMPACT}-php-fpm"
    "php${PHP_COMPACT}-php-cli"
    "php${PHP_COMPACT}-php-common"
    "php${PHP_COMPACT}-php-mysqlnd"
    "php${PHP_COMPACT}-php-pdo"
    "php${PHP_COMPACT}-php-gd"
    "php${PHP_COMPACT}-php-mbstring"
    "php${PHP_COMPACT}-php-xml"
    "php${PHP_COMPACT}-php-intl"
    "php${PHP_COMPACT}-php-bcmath"
    "php${PHP_COMPACT}-php-soap"
    "php${PHP_COMPACT}-php-opcache"
    "php${PHP_COMPACT}-php-process"
    "php${PHP_COMPACT}-php-pecl-zip"
    "php${PHP_COMPACT}-php-sodium"
    "php${PHP_COMPACT}-php-pear"
    postgresql-server
    "$REDIS_PKG"
    openssh-server
    sudo
    nftables
    quota
    certbot
    lighttpd
    lighttpd-mod_webdav
    python3-radicale3
    git
    gcc
    glibc-devel
  )
  # No EL release ships Webalizer and EPEL ships AWStats only for EL 9: install_el_webalizer and install_el_awstats build them from these inputs.
  PACKAGES+=(perl-GeoIP2 gd-devel libpng-devel zlib-devel make)
  if [[ "$OS_MAJOR" -eq 9 ]]; then
    PACKAGES+=(awstats)
  else
    PACKAGES+=(perl-interpreter perl-vars perl-Time-Local perl-Socket perl-Encode perl-PathTools perl-JSON-XS perl-Try-Tiny)
  fi
  [[ "$WITH_MARIADB" -eq 1 ]] && PACKAGES+=(mariadb-server)
  [[ "$WITH_MAIL" -eq 1 ]] && PACKAGES+=(postfix opendkim dovecot dovecot-pigeonhole)
  # No EL repository ships dovecot-fts-xapian: install_el_fts_xapian builds it from these inputs, the two -devel packages of Dovecot and Xapian from CRB.
  [[ "$WITH_MAIL" -eq 1 ]] && PACKAGES+=(dovecot-devel xapian-core-devel libicu-devel sqlite-devel gcc-c++ make autoconf automake libtool)
  # EPEL pdns contains the BIND backend; no separate pdns-backend-bind RPM exists.
  [[ "$WITH_DNS" -eq 1 ]] && PACKAGES+=(pdns bind-utils)
  [[ "$WITH_FTP" -eq 1 ]] && PACKAGES+=(pure-ftpd)
  [[ "$WITH_MODSECURITY" -eq 1 ]] && PACKAGES+=(mod_security mod_security_crs)
fi

[[ "$PHP_VERSION" == "7.4" ]] && PACKAGES+=("$PHP_JSON_PACKAGE")

if [[ "$OS_FAMILY" == "rhel" && "$APACHE_MPM" == "itk" ]]; then
  # EL and EPEL ship no mpm-itk; install_el_mpm_itk builds it with apxs from these inputs.
  PACKAGES+=(httpd-devel libcap-devel redhat-rpm-config make)
fi

XPANEL_DIRS=(
  "/var/lib/xpanel/state"
  "/var/lib/xpanel/generations"
  "/var/log/xpanel"
  "/etc/xpanel/userdata"
  "/etc/xpanel"
  "/run/xpanel"
  "/opt/xpanel/bin"
)

SYSCTL_CONF="/etc/sysctl.d/99-xpanel-symlink-protection.conf"
JAILSHELL_BIN="/opt/xpanel/bin/jailshell"
JAILSHELL_LINK="/usr/local/bin/xpanel-jailshell"
TERMINAL_PTY_BIN="/opt/xpanel/bin/xpanel-terminal-pty"
ACCOUNT_FILES_BIN="/opt/xpanel/bin/xpanel-account-files"
PEER_IDENTITY_ADDON="/opt/xpanel/bin/xpanel-peer-identity.node"
CLI_API_COMMANDS=(xuapi xwhmapi)
SLICE_UNIT="/etc/systemd/system/xpanel.slice"
AGENT_UNIT="/etc/systemd/system/xpanel-agent.service"
API_UNIT="/etc/systemd/system/xpanel-api.service"
RUNTIME_ENV="/etc/xpanel/runtime.env"
API_ENV="/etc/xpanel/api.env"
TMPFILES_CONF="/etc/tmpfiles.d/xpanel.conf"
PDNS_DNSSEC_DB="/var/lib/powerdns/dnssec/bind-dnssec-db.sqlite3"

die() {
  echo "ERROR: $*" >&2
  exit 1
}

assert_root_owned_path() {
  local path="$1" mode
  while true; do
    [[ -d "$path" && ! -L "$path" ]] || die "Trusted directory is missing or symbolic: $path"
    [[ "$(stat -c %u -- "$path")" == 0 ]] || die "Trusted directory is not root-owned: $path"
    mode="$(stat -c %a -- "$path")"
    (( (8#$mode & 0022) == 0 )) || die "Trusted directory is writable by a non-root identity: $path"
    [[ "$path" != "/" ]] || break
    path="$(dirname -- "$path")"
  done
}

assert_root_file() {
  local path="$1" mode
  [[ -f "$path" && ! -L "$path" ]] || die "Trusted regular file is missing or symbolic: $path"
  [[ "$(stat -c %u -- "$path")" == 0 ]] || die "Trusted file is not root-owned: $path"
  mode="$(stat -c %a -- "$path")"
  (( (8#$mode & 06022) == 0 )) || die "Trusted file is writable by a non-root identity or has set-ID bits: $path"
  assert_root_owned_path "$(dirname -- "$path")"
}

prepare_agent_state_directories() {
  local directory
  for directory in /var/lib/xpanel-agent /var/lib/xpanel-agent/host-operations /var/lib/xpanel-agent/operation-audit /var/lib/xpanel-agent/file-worker-incidents; do
    assert_root_owned_path "$(dirname -- "$directory")"
    if [[ -e "$directory" || -L "$directory" ]]; then
      assert_root_owned_path "$directory"
      [[ "$(stat -c %g -- "$directory")" == 0 ]] || die "Agent state directory has an unexpected group: $directory"
    fi
    # install -d assigns 0755 to implicit parents; every private level is explicit.
    install -d -o root -g root -m 0700 "$directory"
  done
}

assert_pinned_runtime() {
  [[ "$NODE_BIN" =~ ^/[A-Za-z0-9_./-]+$ ]] || die "XPANEL_NODE_BIN must be an absolute executable path safe for systemd."
  assert_root_file "$NODE_BIN"
  [[ -x "$NODE_BIN" ]] || die "The pinned Node executable is not executable."
  [[ "$("$NODE_BIN" --version)" == "v$PINNED_NODE_VERSION" ]] || die "Install the verified Node $PINNED_NODE_VERSION runtime before provisioning."
  for file in .node-version package.json apps/api/src/main.ts apps/agent/src/main.ts scripts/managed-units.mjs rust/bin/xpanel-api rust/bin/xpanel-agent; do
    assert_root_file "$INSTALL_SOURCE_ROOT/$file"
  done
  for binary in rust/bin/xpanel-api rust/bin/xpanel-agent; do
    [[ -x "$INSTALL_SOURCE_ROOT/$binary" ]] || die "The compiled $binary executable is not executable."
  done
  [[ "$(tr -d '\r\n' < "$INSTALL_SOURCE_ROOT/.node-version")" == "$PINNED_NODE_VERSION" ]] || die "Installer and installed artifact runtime pins differ."
  [[ -d "$INSTALL_SOURCE_ROOT/node_modules" ]] || die "Install the artifact's locked workspace dependencies before provisioning."
}

assert_cgroup_and_quota_preflight() {
  [[ -f /sys/fs/cgroup/cgroup.controllers ]] || die "cgroup v2 unified hierarchy (/sys/fs/cgroup/cgroup.controllers) is required."
  local controllers controller
  controllers="$(< /sys/fs/cgroup/cgroup.controllers)"
  for controller in cpu memory io pids; do
    [[ " $controllers " == *" $controller "* ]] || die "Missing required cgroup v2 controller: $controller"
  done
}

record_install_phase() {
  local phase="$1" status="$2" detail="${3:-}"
  if [[ -d /var/lib/xpanel ]]; then
    "$NODE_BIN" --input-type=module - "$INSTALL_JOURNAL" "$phase" "$status" "$OS_ID" "$OS_VERSION_ID" "$detail" <<'NODE'
import { existsSync, readFileSync, writeFileSync } from 'node:fs'
const [journalPath, phase, status, osId, osVersionId, detail] = process.argv.slice(2)
const now = new Date().toISOString()
let state = { schemaVersion: 1, startedAt: now, updatedAt: now, osId, osVersionId, completedPhases: [], lastFailedPhase: null, entries: [] }
if (existsSync(journalPath)) {
  try { state = JSON.parse(readFileSync(journalPath, 'utf8')) } catch {}
}
state.updatedAt = now
state.entries.push({ phase, status, at: now, detail: detail || null })
if (status === 'completed' && !state.completedPhases.includes(phase)) state.completedPhases.push(phase)
if (status === 'failed') state.lastFailedPhase = phase
writeFileSync(journalPath, JSON.stringify(state, null, 2) + '\n', { mode: 0o640 })
NODE
  fi
}

backup_config() {
  local target="$1"
  if [[ -e "$target" || -L "$target" ]]; then
    [[ ! -e "$target.bak.$BACKUP_STAMP" && ! -L "$target.bak.$BACKUP_STAMP" ]] || die "Backup target already exists."
    cp -a -- "$target" "$target.bak.$BACKUP_STAMP"
  fi
}

write_config() {
  local target="$1" renderer="$2" mode="${3:-0644}" group="${4:-root}" temporary
  assert_root_owned_path "$(dirname -- "$target")"
  if [[ -e "$target" || -L "$target" ]]; then assert_root_file "$target"; fi
  backup_config "$target"
  temporary="$(mktemp "$target.tmp.XXXXXXXX")"
  if ! "$renderer" > "$temporary"; then rm -f -- "$temporary"; die "Cannot render $target"; fi
  chown "root:$group" "$temporary"
  chmod "$mode" "$temporary"
  mv -fT -- "$temporary" "$target"
}

render_fresh_pdns() {
  cat <<EOF
# Managed by xPanel fresh BIND installation v1.
launch=bind
bind-config=/etc/powerdns/named.conf.xpanel-zones
local-address=$DNS_ADDRESS,127.0.0.1
local-port=53
allow-axfr-ips=127.0.0.1
setuid=pdns
setgid=pdns
security-poll-suffix=
EOF
  # The BIND backend keeps DNSSEC keys in this SQLite store; it exists only when pdnsutil could create it.
  if [[ -s "$PDNS_DNSSEC_DB" ]]; then printf 'bind-dnssec-db=%s
' "$PDNS_DNSSEC_DB"; fi
}

# A minimal configuration lets pdnsutil create the store before xPanel's own pdns.conf exists. A build without
# SQLite support cannot create it; DNSSEC then reports the missing key store instead of breaking the daemon.
create_pdns_dnssec_db() {
  local scratch
  install -d -o pdns -g pdns -m 0750 "${PDNS_DNSSEC_DB%/*}"
  if [[ ! -e "$PDNS_DNSSEC_DB" && ! -L "$PDNS_DNSSEC_DB" ]]; then
    scratch="$(mktemp -d)"
    printf 'launch=
' > "$scratch/pdns.conf"
    if ! pdnsutil --config-dir="$scratch" create-bind-db "$PDNS_DNSSEC_DB" > /dev/null 2>&1; then
      rm -f -- "$PDNS_DNSSEC_DB"
      echo "WARNING: PowerDNS cannot create its DNSSEC key store; DNSSEC stays unavailable." >&2
    fi
    rm -rf -- "$scratch"
  fi
  [[ ! -L "$PDNS_DNSSEC_DB" ]] || die "The DNSSEC key store is a symbolic link; preserved for review."
  if [[ -e "$PDNS_DNSSEC_DB" ]]; then chown pdns:pdns "$PDNS_DNSSEC_DB"; chmod 0640 "$PDNS_DNSSEC_DB"; fi
}

# Byte-identical to the agent's empty catalog (apps/agent/src/services/dns.ts renderNamedZonesConfig([])), which
# the first account generation accepts as the reviewed empty bootstrap.
render_empty_named_catalog() {
  printf '# Generated by xPanel (pdns-backend-bind). Manual edits are overwritten.\n'
}

verify_fresh_pdns_vendor() {
  local config="$1" package expected actual algorithm
  assert_root_file "$config"
  if [[ "$OS_FAMILY" == debian ]]; then
    [[ "$(dpkg-query -S -- "$config")" == "pdns-server: $config" ]] || die "The new PowerDNS configuration is not owned by the expected package; preserved."
    expected="$(dpkg-query -W -f='${Conffiles}\n' pdns-server | awk -v target="$config" '$1 == target { print $2 }')"
    [[ "$expected" =~ ^[a-f0-9]{32}$ ]] || die "PowerDNS package conffile metadata is unavailable; preserved."
    actual="$(md5sum -- "$config" | cut -d' ' -f1)"
  else
    package="$(rpm -qf --qf '%{NAME}' -- "$config")"
    [[ "$package" == pdns ]] || die "The new PowerDNS configuration is not owned by the expected package; preserved."
    algorithm="$(rpm -qf --qf '%{FILEDIGESTALGO}' -- "$config")"
    [[ "$algorithm" == 8 ]] || die "PowerDNS package SHA256 metadata is unavailable; preserved."
    expected="$(rpm -qf --qf '[%{FILENAMES} %{FILEDIGESTS}\n]' -- "$config" | awk -v target="$config" '$1 == target { print $2 }')"
    [[ "$expected" =~ ^[a-f0-9]{64}$ ]] || die "PowerDNS package file metadata is unavailable; preserved."
    actual="$(sha256sum -- "$config" | cut -d' ' -f1)"
  fi
  [[ "$actual" == "$expected" ]] || die "The freshly installed PowerDNS configuration differs from package metadata; preserved for review."
  record_install_phase dns-vendor completed "$(sha256sum -- "$config" | cut -d' ' -f1)"
}

# Only the newer authenticated installer contains this verifier when resuming an older prepared payload.
verify_resumed_dns() {
  local step="$1" helper="$SCRIPT_DIR/install-dns-resume.mjs" proof
  assert_root_file "$helper"
  assert_root_file "$SCRIPT_DIR/lifecycle-ownership.mjs"
  case "$step" in
    inspect)
      [[ -z "$RESUME_DNS_BINDING" ]] || die "Prepared DNS admission already exists."
      proof="$("$NODE_BIN" "$helper" inspect)" || die "The existing DNS package state requires reviewed migration."
      [[ "$proof" =~ ^xpanel-pdns-vendor-inspected-v2\ ([a-f0-9]{64})$ ]] || die "The prepared DNS source binding is invalid."
      RESUME_DNS_BINDING="${BASH_REMATCH[1]}"
      ;;
    quiesce)
      [[ "$RESUME_DNS_BINDING" =~ ^[a-f0-9]{64}$ ]] || die "The prepared DNS source was not inspected."
      proof="$("$NODE_BIN" "$helper" quiesce "$RESUME_DNS_BINDING")" || die "The DNS service requires reviewed recovery."
      [[ "$proof" == xpanel-pdns-vendor-pristine-v1 ]] || die "The prepared DNS service is not quiescent."
      ;;
    *) die "Unknown prepared DNS admission step." ;;
  esac
}

provision_fresh_dns() {
  [[ "$FRESH_DNS" -eq 1 ]] || die "DNS backend migration is not admitted by this fresh installer."
  local directory=/etc/powerdns config=/etc/powerdns/pdns.conf
  if [[ "$OS_FAMILY" == rhel ]]; then directory=/etc/pdns; config=/etc/pdns/pdns.conf; fi
  assert_root_owned_path "$directory"
  [[ "$(id -u pdns)" != 0 ]] || die "PowerDNS requires its own unprivileged daemon identity."
  if [[ "$RESUME_PREPARED" -eq 1 ]]; then verify_resumed_dns quiesce; fi
  verify_fresh_pdns_vendor "$config"
  install -d -o root -g root -m 0755 /etc/powerdns /var/lib/powerdns /var/lib/powerdns/zones
  create_pdns_dnssec_db
  # configure_selinux made /var/lib/powerdns equivalent to EL's /var/lib/pdns; zone files the agent adds inherit it.
  if selinuxenabled 2> /dev/null; then restorecon -R /var/lib/powerdns; fi
  write_config "$config" render_fresh_pdns 0644 root
  [[ ! -e /etc/powerdns/named.conf.xpanel-zones && ! -L /etc/powerdns/named.conf.xpanel-zones ]] || die "An unexpected DNS catalog appeared; preserved for review."
  write_config /etc/powerdns/named.conf.xpanel-zones render_empty_named_catalog 0644 root
  pdns_server --config=check > /dev/null
  systemctl enable pdns.service
  systemctl restart pdns.service
  systemctl is-active --quiet pdns.service || die "The new BIND backend is not active; preserve its configuration for review."
}

provision_mariadb_admin() {
  local admin=/etc/xpanel/mariadb-admin.cnf socket=/run/mysqld/mysqld.sock observed
  [[ "$OS_FAMILY" != rhel ]] || socket=/var/lib/mysql/mysql.sock
  if [[ "$FRESH_MARIADB" -eq 1 ]]; then
    systemctl enable mariadb.service
    systemctl start mariadb.service
  fi
  systemctl is-active --quiet mariadb.service || die "Existing MariaDB was preserved; a running verified local administrator service is required."
  if [[ -e "$admin" || -L "$admin" ]]; then
    assert_root_file "$admin"
    [[ "$(stat -c '%U:%G:%a:%h' -- "$admin")" == root:root:600:1 ]] || die "Existing MariaDB administrator file requires root:root 0600 single-link protection; preserved."
    observed="$(mariadb --defaults-extra-file="$admin" --protocol=SOCKET --socket="$socket" --batch --skip-column-names --execute='SELECT @@socket' 2>/dev/null)" || die "Existing local MariaDB administrator access is unavailable; credentials were preserved."
  else
    observed="$(mariadb --no-defaults --protocol=SOCKET --socket="$socket" --user=root --batch --skip-column-names --execute='SELECT @@socket' 2>/dev/null)" || die "Local root socket authentication is unavailable; provide a protected administrator configuration without resetting credentials."
    [[ "$observed" == "$socket" ]] || die "MariaDB reported another socket; no administrator configuration was created."
    assert_root_owned_path /etc/xpanel
    (umask 0077; set -o noclobber; printf '[client]\nuser=root\nprotocol=SOCKET\nsocket=%s\n' "$socket" > "$admin")
    [[ "$(stat -c '%U:%G:%a:%h' -- "$admin")" == root:root:600:1 ]] || die "MariaDB administrator file protection could not be verified."
  fi
  [[ "$observed" == "$socket" ]] || die "MariaDB reported another socket; the existing administrator configuration was preserved."
  [[ "$(mariadb --defaults-extra-file="$admin" --protocol=SOCKET --socket="$socket" --batch --skip-column-names --execute='SELECT 1' 2>/dev/null)" == 1 ]] || die "MariaDB local administrator health is unverified."
}

provision_credential() {
  local target="$1"
  assert_root_owned_path "$(dirname -- "$target")"
  if [[ -e "$target" || -L "$target" ]]; then
    assert_root_file "$target"
    [[ "$(stat -c %g -- "$target")" == "$(getent group xpanel | cut -d: -f3)" ]] || die "Credential has an unexpected reader group: $target"
    "$NODE_BIN" --input-type=module - "$target" <<'NODE'
import { constants, openSync, fstatSync, readFileSync, closeSync } from 'node:fs'
const fd = openSync(process.argv[2], constants.O_RDONLY | constants.O_NOFOLLOW)
try {
  const st = fstatSync(fd)
  if (!st.isFile() || st.uid !== 0 || (st.mode & 0o7777) !== 0o640 || st.size > 65 || !/^[a-f0-9]{64}\n?$/.test(readFileSync(fd, 'utf8'))) throw new Error('Invalid shared credential: root:xpanel mode 0640 is required for the API reader')
} finally { closeSync(fd) }
NODE
    return
  fi
  # The protected parent is not writable by API or tenant identities. Noclobber preserves existing credentials.
  (umask 0077; set -o noclobber; "$NODE_BIN" --input-type=module -e 'import { randomBytes } from "node:crypto"; process.stdout.write(randomBytes(32).toString("hex") + "\n")' > "$target")
  chown root:xpanel "$target"
  chmod 0640 "$target"
}

render_dovecot_auth() {
  cat <<'EOF'
# managed by xPanel: disable the distribution PAM passdb
# Mailbox passdb and userdb are owned by conf.d/11-xpanel-mailboxes.conf.
disable_plaintext_auth = yes
auth_mechanisms = plain login
auth_username_format = %Lu
auth_username_chars = abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ01234567890.-_@
EOF
}

render_dovecot_mailboxes() {
  cat <<'EOF'
# managed by xPanel: per-domain passwd-file, Postfix SASL, and LMTP delivery
first_valid_uid = 1000
last_valid_uid = 60000
first_valid_gid = 1000
last_valid_gid = 60000

passdb {
  driver = passwd-file
  args = username_format=%Lu /etc/dovecot/xpanel/domains/%Ld.passwd
  result_success = return-ok
}

userdb {
  driver = passwd-file
  args = username_format=%Lu /etc/dovecot/xpanel/domains/%Ld.passwd
}

service auth {
  unix_listener /var/spool/postfix/private/auth {
    mode = 0660
    user = postfix
    group = postfix
  }
}

service lmtp {
  vsz_limit = 0
  unix_listener /var/spool/postfix/private/dovecot-lmtp {
    mode = 0600
    user = postfix
    group = postfix
  }
}

protocol lmtp {
  postmaster_address = postmaster@localhost.localdomain
}
EOF
}

render_main_block() {
  cat <<'EOF'
virtual_mailbox_domains = texthash:/etc/postfix/xpanel/virtual_domains
virtual_mailbox_maps = texthash:/etc/postfix/xpanel/virtual_mailboxes
virtual_alias_maps = texthash:/etc/postfix/xpanel/virtual_aliases
virtual_transport = lmtp:unix:private/dovecot-lmtp
transport_maps = texthash:/etc/postfix/xpanel/transport
smtpd_sasl_auth_enable = no
smtpd_sasl_type = dovecot
smtpd_sasl_path = private/auth
smtpd_sender_login_maps = texthash:/etc/postfix/xpanel/sender_logins
smtpd_recipient_restrictions = check_recipient_access texthash:/etc/postfix/xpanel/recipient_access
EOF
}

render_master_block() {
  cat <<'EOF'
127.0.0.1:587 inet n - n - - smtpd
  -o syslog_name=postfix/submission
  -o smtpd_tls_security_level=may
  -o smtpd_tls_auth_only=yes
  -o smtpd_sasl_auth_enable=yes
  -o smtpd_sasl_type=dovecot
  -o smtpd_sasl_path=private/auth
  -o smtpd_sender_login_maps=texthash:/etc/postfix/xpanel/sender_logins
  -o smtpd_sender_restrictions=reject_sender_login_mismatch
  -o smtpd_relay_restrictions=permit_sasl_authenticated,reject
  -o smtpd_client_restrictions=permit_sasl_authenticated,reject
EOF
}

apply_managed_block() {
  local target="$1" renderer="$2" body_file
  [[ ! -L "$target" ]] || die "Refusing to update symbolic link: $target"
  body_file="$(mktemp)"
  if ! "$renderer" > "$body_file"; then rm -f -- "$body_file"; die "Cannot render $target"; fi
  backup_config "$target"
  if [[ -e "$target" ]]; then assert_root_file "$target"; fi
  "$NODE_BIN" --input-type=module - "$target" "$body_file" <<'NODE'
import { closeSync, constants, fstatSync, openSync, readFileSync, writeFileSync } from 'node:fs'
const target = process.argv[2]
const body = readFileSync(process.argv[3], 'utf8').trimEnd()
const begin = '# xpanel-managed-begin'
const end = '# xpanel-managed-end'
const block = `${begin}\n${body}\n${end}\n`
let existing = ''
try { existing = readFileSync(target, 'utf8') } catch { /* a new main.cf or master.cf starts empty */ }
const pattern = new RegExp(`${begin}[\\s\\S]*?${end}\\n?`)
const next = pattern.test(existing)
  ? existing.replace(pattern, block)
  : `${existing.length === 0 || existing.endsWith('\n') ? existing : `${existing}\n`}${block}`
const fd = openSync(target, constants.O_WRONLY | constants.O_CREAT | constants.O_TRUNC | constants.O_NOFOLLOW, 0o644)
try {
  const st = fstatSync(fd)
  if (!st.isFile() || st.uid !== 0) throw new Error(`refusing to update ${target}`)
  writeFileSync(fd, next)
} finally { closeSync(fd) }
NODE
  rm -f -- "$body_file"
  chown root:root "$target"
  chmod 0644 "$target"
}

install_local_mail() {
  install -d -o root -g root -m 0755 /etc/dovecot/conf.d /etc/dovecot/xpanel /etc/postfix/xpanel
  # Postfix's own layout (postfix-files): its daemons bind sockets here as the postfix user. Dovecot adds its
  # auth and LMTP listeners, so on EL, where Postfix has not started yet, the directory is created here.
  install -d -o postfix -g root -m 0700 /var/spool/postfix/private
  install -d -o root -g dovecot -m 0750 /etc/dovecot/xpanel/domains
  write_config /etc/dovecot/conf.d/10-auth.conf render_dovecot_auth 0644 root
  write_config /etc/dovecot/conf.d/11-xpanel-mailboxes.conf render_dovecot_mailboxes 0644 root
  local spec file what path
  for spec in \
    "virtual_domains:virtual mailbox domains" \
    "virtual_mailboxes:virtual mailboxes" \
    "virtual_aliases:forwarders and default addresses" \
    "sender_logins:sender login ownership" \
    "transport:transports" \
    "recipient_access:suspended and deferred recipients"
  do
    file="${spec%%:*}"
    what="${spec#*:}"
    path="/etc/postfix/xpanel/${file}"
    if [[ ! -e "$path" && ! -L "$path" ]]; then
      MAP_WHAT="$what" write_config "$path" render_map_header 0640 postfix
    fi
  done
  apply_managed_block /etc/postfix/main.cf render_main_block
  postconf -c /etc/postfix -e 'inet_interfaces=all'
  apply_managed_block /etc/postfix/master.cf render_master_block
  if systemctl is-active --quiet postfix; then systemctl reload postfix; fi
  if systemctl is-active --quiet dovecot; then systemctl reload dovecot; fi
}

render_map_header() {
  printf '# managed by xPanel: %s\n' "$MAP_WHAT"
}

render_runtime_env() {
  cat <<EOF
XPANEL_AGENT_GID=$AGENT_GID
XPANEL_DB_PATH=/var/lib/xpanel/control.db
XPANEL_STATE_DIR=/var/lib/xpanel/state
XPANEL_AGENT_SOCKET=/run/xpanel/agent.sock
XPANEL_AGENT_TOKEN_FILE=/etc/xpanel/agent.token
EOF
}

render_api_env() {
  cat <<'EOF'
# Configure all exact public HTTPS origins, including their required ports, before starting.
# Example: https://panel.example.test:2083 / https://whm.panel.example.test:2087 / https://mail.panel.example.test:2096
XPANEL_PANEL_PUBLIC_ORIGIN=
XPANEL_WHM_PUBLIC_ORIGIN=
XPANEL_MAIL_PUBLIC_ORIGIN=
# Fixed private loopback backends; the public HTTPS ports belong to the TLS ingress.
XPANEL_HOST=127.0.0.1
XPANEL_PANEL_PORT=12083
XPANEL_WHM_PORT=12087
XPANEL_MAIL_PORT=12096
XPANEL_SERVER_SECRET_FILE=/etc/xpanel/server.secret
XPANEL_INGRESS_SECRET_FILE=/etc/xpanel/ingress.secret
EOF
}

render_tmpfiles_conf() {
  printf 'd /run/xpanel 0750 root xpanel-agent -\n'
  if [[ "$NEW_INSTALL" -eq 1 ]]; then
    printf 'd /run/xpanel/lifecycle-agent 0700 root root -\nd /run/xpanel/lifecycle-api 0700 xpanel xpanel -\n'
  fi
}

assert_service_groups() {
  local group gid members username _password uid user_gid _rest member
  local -a declared_members=()
  for group in xpanel xpanel-agent; do
    gid="$(getent group "$group" | cut -d: -f3)"
    [[ "$gid" =~ ^[1-9][0-9]*$ ]] || die "Service group must have a non-root numeric GID: $group"
    members="$(getent group "$group" | cut -d: -f4)"
    IFS=',' read -r -a declared_members <<< "$members"
    for member in "${declared_members[@]}"; do
      [[ -z "$member" || "$member" == xpanel || "$member" == root ]] || die "Unexpected member in private service group: $group"
    done
    while IFS=: read -r username _password uid user_gid _rest; do
      if [[ "$user_gid" == "$gid" && "$username" != xpanel && "$uid" != 0 ]]; then
        die "A tenant or other identity uses the private service group: $group"
      fi
    done < <(getent passwd)
  done
}

render_sysctl_conf() {
  cat <<'EOF'
# Generated by xPanel: kernel symlink, hardlink, FIFO, and ptrace isolation.
fs.protected_symlinks = 1
fs.protected_hardlinks = 1
fs.protected_fifos = 2
fs.protected_regular = 2
kernel.yama.ptrace_scope = 2
kernel.dmesg_restrict = 1
kernel.kptr_restrict = 2
EOF
}

# Pins and builds of what EL repositories lack; the agent runs the same file to rebuild them after a distribution update.
# shellcheck source=scripts/el-source-builds.sh
source "$SCRIPT_DIR/el-source-builds.sh"

# SELinux stays enforcing on EL. These are the settings xPanel's own services need beyond the distribution
# policy: nginx binds the management ports and proxies to local backends, and OpenDKIM keeps its milter
# socket inside the Postfix spool, created here so it carries the milter type from the start.
selinux_http_port() {
  semanage port -a -t http_port_t -p tcp "$1" 2> /dev/null || semanage port -m -t http_port_t -p tcp "$1" \
    || die "SELinux refused to label TCP port $1 for the management ingress."
}

configure_selinux() {
  local port runtime_dir
  for port in 2078 2080 2083 2087 2096; do selinux_http_port "$port"; done
  setsebool -P httpd_can_network_connect 1 || die "SELinux refused httpd_can_network_connect."
  # Apache, nginx and PHP-FPM write the per-domain logs under /var/log/xpanel; directories created there later
  # inherit the type, so the tree is typed once here.
  semanage fcontext -a -t httpd_log_t '/var/log/xpanel(/.*)?' 2> /dev/null \
    || semanage fcontext -m -t httpd_log_t '/var/log/xpanel(/.*)?' || die "SELinux refused the xPanel log context."
  restorecon -R /var/log/xpanel
  bash "$INSTALL_SOURCE_ROOT/scripts/selinux-account-homes.sh" || die "SELinux refused the account home policy."
  # Account provisioning holds a probe request on a socket the agent opens under /run/xpanel-account-probe, and
  # nginx proxies to it alongside Web Disk, CalDAV, PHP-FPM, and customer app sockets.
  for runtime_dir in xpanel-account-probe xpanel-webdisk xpanel-webdiskd xpanel-webdisk-state xpanel-caldav xpanel-app-proxy xpanel-apps xpanel-fpm; do
    semanage fcontext -a -t httpd_var_run_t "/var/run/${runtime_dir}(/.*)?" 2> /dev/null \
      || semanage fcontext -m -t httpd_var_run_t "/var/run/${runtime_dir}(/.*)?" || die "SELinux refused the ${runtime_dir} context."
  done
  write_config /etc/tmpfiles.d/xpanel-account-probe.conf render_account_probe_tmpfiles 0644
  systemd-tmpfiles --create /etc/tmpfiles.d/xpanel-account-probe.conf || die "The account probe runtime directory could not be created."
  restorecon -R /run/xpanel-account-probe
  write_config /etc/xpanel/xpanel_account_probe.cil render_account_probe_selinux_module 0644
  semodule -i /etc/xpanel/xpanel_account_probe.cil || die "SELinux refused the account probe connection rule."
  if [[ "$WITH_DNS" -eq 1 ]]; then
    # xPanel keeps zones in Debian's /var/lib/powerdns; EL's policy types only /var/lib/pdns for the daemon.
    semanage fcontext -a -e /var/lib/pdns /var/lib/powerdns 2> /dev/null \
      || semanage fcontext -m -e /var/lib/pdns /var/lib/powerdns || die "SELinux refused the PowerDNS zone directory equivalence."
  fi
  if [[ "$WITH_MAIL" -eq 1 ]]; then
    semanage fcontext -a -t dkim_milter_data_t '/var/spool/postfix/opendkim(/.*)?' 2> /dev/null \
      || semanage fcontext -m -t dkim_milter_data_t '/var/spool/postfix/opendkim(/.*)?' || die "SELinux refused the OpenDKIM socket context."
    install -d -o opendkim -g postfix -m 0750 /var/spool/postfix/opendkim
    restorecon -R /var/spool/postfix/opendkim
    # No boolean lets the milter reach a directory inside the Postfix spool: one reviewed rule allows only
    # the path lookup (search) through /var/spool/postfix itself.
    write_config /etc/xpanel/xpanel_opendkim.cil render_opendkim_selinux_module 0644
    semodule -i /etc/xpanel/xpanel_opendkim.cil || die "SELinux refused the OpenDKIM spool lookup rule."
  fi
}

render_account_probe_tmpfiles() {
  printf '%s\n' '# Managed by xPanel: account provisioning probe sockets (the agent adds one directory per account).' \
    'd /run/xpanel-account-probe 0711 root root -'
}

render_account_probe_selinux_module() {
  printf '%s\n' \
    '; Managed by xPanel: nginx forwards held account probe, Web Disk, CalDAV, and app-proxy requests over systemd sockets.' \
    '(allow httpd_t unconfined_service_t (unix_stream_socket (connectto)))' \
    '(allow httpd_t systemd_socket_proxyd_t (unix_stream_socket (connectto)))' \
    '(allow init_t systemd_socket_proxyd_t (process2 (nnp_transition)))' \
    '(allow systemd_socket_proxyd_t httpd_var_run_t (dir (search getattr)))' \
    '(allow systemd_socket_proxyd_t httpd_var_run_t (sock_file (write getattr)))' \
    '(allow systemd_socket_proxyd_t httpd_t (unix_stream_socket (connectto)))' \
    '(allow systemd_socket_proxyd_t unconfined_service_t (unix_stream_socket (connectto)))' \
    '(allow systemd_socket_proxyd_t init_t (unix_stream_socket (connectto)))' \
    '(allow httpd_t tmpfs_t (dir (search getattr)))' \
    '(allow httpd_t tmpfs_t (file (read open getattr)))' \
    '(typetransition unconfined_service_t user_home_dir_t dir "domains" httpd_sys_rw_content_t)' \
    '(typetransition unconfined_t user_home_dir_t dir "domains" httpd_sys_rw_content_t)' \
    '(optional xpanel_account_redis' \
    '  (allow init_t redis_t (process2 (nnp_transition)))' \
    '  (allow redis_t tmpfs_t (dir (search getattr)))' \
    '  (allow redis_t home_root_t (dir (search getattr)))' \
    '  (allow redis_t user_home_dir_t (dir (search getattr)))' \
    '  (allow redis_t user_home_t (dir (getattr search open read write add_name remove_name)))' \
    '  (allow redis_t user_home_t (file (getattr open read write create unlink rename append lock)))' \
    '  (allow redis_t user_home_t (sock_file (getattr create setattr write unlink)))' \
    '  (allow httpd_t redis_t (unix_stream_socket (connectto)))' \
    '  (allow unconfined_service_t redis_t (unix_stream_socket (connectto))))' \
    '(optional xpanel_account_memcached' \
    '  (allow init_t memcached_t (process2 (nnp_transition)))' \
    '  (allow memcached_t tmpfs_t (dir (search getattr)))' \
    '  (allow memcached_t home_root_t (dir (search getattr)))' \
    '  (allow memcached_t user_home_dir_t (dir (search getattr)))' \
    '  (allow memcached_t user_home_t (dir (getattr search open read write add_name remove_name)))' \
    '  (allow memcached_t user_home_t (file (getattr open read write create unlink rename append lock)))' \
    '  (allow memcached_t user_home_t (sock_file (getattr create setattr write unlink)))' \
    '  (allow httpd_t memcached_t (unix_stream_socket (connectto)))' \
    '  (allow unconfined_service_t memcached_t (unix_stream_socket (connectto))))'
}

render_opendkim_selinux_module() {
  printf '%s\n' '; Managed by xPanel: OpenDKIM reaches its milter socket in /var/spool/postfix/opendkim.' \
    '(allow dkim_milter_t postfix_spool_t (dir (search getattr)))'
}

# The default site answers TLS for names no account has bound (packages/render DEFAULT_TLS). An existing pair is
# kept; a new one is a ten-year self-signed P-256 certificate that no client is expected to trust.
DEFAULT_TLS_DIR=/etc/xpanel/ssl/default
ensure_default_certificate() {
  [[ -s "$DEFAULT_TLS_DIR/fullchain.pem" && -s "$DEFAULT_TLS_DIR/privkey.pem" ]] && return 0
  install -d -o root -g root -m 0755 /etc/xpanel/ssl "$DEFAULT_TLS_DIR"
  (umask 077; openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes -days 3650 \
    -subj "/CN=xpanel-default" -keyout "$DEFAULT_TLS_DIR/privkey.pem" -out "$DEFAULT_TLS_DIR/fullchain.pem" > /dev/null 2>&1) \
    || die "The self-signed default certificate could not be created."
  chmod 0600 "$DEFAULT_TLS_DIR/privkey.pem"
  chmod 0644 "$DEFAULT_TLS_DIR/fullchain.pem"
}

OS_FILE_SOURCE=""
render_os_file() { cat -- "$OS_FILE_SOURCE"; }

# The post-package part of the packages/os install bundle, in plan order: web server base files without the
# distribution's Listen 80/443, Apache MPM and modules, the distribution FPM master off, service enablement,
# and PostgreSQL initdb on EL.
apply_os_configuration() {
  local handover kind first second third fourth
  local -a argv
  handover="$(mktemp -d)"
  mkdir -- "$handover/files"
  if ! "$NODE_BIN" "$INSTALL_SOURCE_ROOT/scripts/install-os-configuration.mjs" "$handover/files" /etc/os-release "$APACHE_MPM" "$PHP_VERSION" \
      "$WITH_MAIL" "$WITH_DNS" "$WITH_FTP" "$WITH_MARIADB" "$WITH_MODSECURITY" > "$handover/steps"; then
    rm -rf -- "$handover"
    die "The OS profile configuration could not be rendered."
  fi
  while IFS=$'\t' read -r kind first second third fourth; do
    case "$kind" in
      file)
        OS_FILE_SOURCE="$handover/files/file-$first"
        write_config "$second" render_os_file "$third" "$fourth"
        ;;
      exec)
        if [[ "$second" != "-" && -e "$second" ]]; then continue; fi
        mapfile -d '' -t argv < "$handover/files/exec-$first"
        "${argv[@]}" || die "OS profile step failed: ${argv[*]}"
        ;;
      systemd) systemctl "$first" "$second" ;;
      *) die "Unknown OS profile step: $kind" ;;
    esac
  done < "$handover/steps"
  rm -rf -- "$handover"
  local apachectl=apache2ctl modules
  [[ "$OS_FAMILY" == "rhel" ]] && apachectl=httpd
  "$apachectl" -t > /dev/null 2>&1 || die "Apache rejected its managed base configuration."
  if [[ "$APACHE_MPM" == "itk" ]]; then
    # Read the whole module list first: grep -q in a pipe can close it early and fail the pipeline (pipefail).
    modules="$("$apachectl" -M 2> /dev/null)" || die "Apache could not list its modules."
    [[ "$modules" == *" mpm_itk_module "* ]] || die "Apache did not load mpm-itk."
  fi
}

# Journaled user quota (vfsv1) needs quota_v2 and quota_tree when /home is mounted. Ubuntu's virtual kernel
# flavour ships them only in linux-modules-extra, so a kernel without them cannot mount a quota-enabled /home
# at boot. Only explicitly named EL rescue images may lack a module tree.
kernel_lacks_quota_format() {
  local dep_index builtin_index="" module pattern directory="/lib/modules/$1" builtin
  [[ -d "$directory" && ! -L "$directory" ]] || die "Kernel module directory is missing or symbolic: $directory"
  directory="$(realpath -e -- "$directory")" || die "Kernel module directory could not be resolved."
  assert_root_file "$directory/modules.dep" || die "Kernel module dependency index is untrusted."
  dep_index="$(cat -- "$directory/modules.dep")" || die "Kernel module indexes could not be read."
  builtin="$directory/modules.builtin"
  if [[ -e "$builtin" || -L "$builtin" ]]; then
    assert_root_file "$builtin" || die "Kernel built-in module index is untrusted."
    builtin_index="$(cat -- "$builtin")" || die "Kernel module indexes could not be read."
  fi
  for module in quota_v2 quota_tree; do
    pattern="^([^[:space:]:/]+/)*${module}\.ko(\.[a-z]+)?"
    grep -qE "${pattern}:" <<< "$dep_index" || grep -qE "${pattern}$" <<< "$builtin_index" || return 0
  done
  return 1
}

bootable_kernel_releases() {
  local vmlinuz release module_index count=0
  for vmlinuz in /boot/vmlinuz-*; do
    [[ -e "$vmlinuz" || -L "$vmlinuz" ]] || continue
    release="${vmlinuz#/boot/vmlinuz-}"
    if [[ "$OS_FAMILY" == rhel && "$release" == 0-rescue-* ]]; then continue; fi
    [[ -f "$vmlinuz" && ! -L "$vmlinuz" && -d "/lib/modules/$release" && ! -L "/lib/modules/$release"
      && -f "/lib/modules/$release/modules.dep" && ! -L "/lib/modules/$release/modules.dep" ]] \
      || { die "A bootable kernel has no observable regular module index; preserve it for explicit recovery."; return 1; }
    assert_root_file "$vmlinuz" || return 1
    module_index="$(realpath -e -- "/lib/modules/$release/modules.dep")" || return 1
    # /lib is a distribution-owned alias to /usr/lib on merged-usr hosts.
    assert_root_file "$module_index" || return 1
    printf '%s\n' "$release"
    count=$((count + 1))
  done
  [[ "$count" -gt 0 ]] || { die "No supported bootable kernel was observed; quota safety cannot be established."; return 1; }
}

# Every bootable kernel gets the modules, and an installed linux-image-virtual* meta package gains its
# linux-image-extra-virtual* counterpart so later kernel upgrades bring them too.
ensure_kernel_quota_format() {
  local packages=() release meta candidate inventory status
  inventory="$(bootable_kernel_releases)" || return 1
  if [[ "$OS_FAMILY" == "debian" ]]; then
    while read -r release; do
      status=''
      if [[ "$OS_ID" == ubuntu ]]; then
        if status="$(dpkg-query -W -f='${db:Status-Abbrev}' "linux-modules-extra-$release" 2>/dev/null)"; then
          [[ "$status" =~ ^[uihrp][ncHUFWti][[:space:]R]$ ]] || die "Invalid kernel module package state."
        else
          [[ $? -eq 1 && -z "$status" ]] || die "The existing kernel module package state could not be observed."
        fi
      fi
      # Unpacking can create the module files and a status-only APT candidate before configuration succeeds.
      case "$status" in
        'iU ') [[ "$RESUME_PREPARED" -eq 1 && -n "$KERNEL_SNAPSHOT" ]] || die "An unpacked kernel module package requires explicitly resumed snapshot preparation." ;;
        ?H?|?U?|?F?|?W?|?t?|??R) die "The existing kernel module package state requires separate recovery." ;;
      esac
      if [[ "$status" != 'iU ' ]]; then
        if ! kernel_lacks_quota_format "$release"; then continue; fi
        candidate="$(LC_ALL=C apt-cache policy "linux-modules-extra-$release" | awk '/^[[:space:]]*Candidate:/ { print $2 }')"
        if [[ -n "$candidate" && "$candidate" != '(none)' ]]; then
          packages+=("linux-modules-extra-$release")
          continue
        fi
      fi
      [[ -n "$KERNEL_SNAPSHOT" ]] || die "Kernel $release has no matching modules in current APT indexes. Select an authenticated Ubuntu kernel snapshot or prepare a supported kernel before installing xPanel."
      assert_root_file "$SCRIPT_DIR/install-kernel-quotas.sh"
      source "$SCRIPT_DIR/install-kernel-quotas.sh"
      install_kernel_quota_snapshot_package "$release"
    done <<< "$inventory"
    while read -r meta; do
      packages+=("${meta/linux-image-virtual/linux-image-extra-virtual}")
    done < <(dpkg-query -W -f='${db:Status-Abbrev} ${Package}\n' 'linux-image-virtual*' 2>/dev/null | awk '$1 == "ii" { print $2 }')
    if ((${#packages[@]})); then apt-get install -y --no-install-recommends "${packages[@]}"; fi
  fi
  assert_bootable_kernel_quota_format
}

assert_bootable_kernel_quota_format() {
  local release inventory
  inventory="$(bootable_kernel_releases)" || return 1
  while read -r release; do
    if kernel_lacks_quota_format "$release"; then die "Kernel $release has no quota_v2/quota_tree; a quota-enabled /home would not mount when it boots."; fi
  done <<< "$inventory"
}

# Build a native helper from the release source (helpers/<name>/build.mjs), install it root:root 0755 and record its
# SHA-256 beside it as <target>.sha256 (root:root 0644). The agent uses a helper only while it still matches that digest.
install_native_helper() {
  local name="$1" target="$2" build digest
  build="$(mktemp -d)"
  if ! "$NODE_BIN" "$INSTALL_SOURCE_ROOT/helpers/$name/build.mjs" --output "$build/helper" > "$build/receipt.json"; then
    rm -rf -- "$build"
    die "The native helper $name could not be built."
  fi
  digest="$(sha256sum -- "$build/helper" | cut -d' ' -f1)"
  install -o root -g root -m 0755 -- "$build/helper" "$target.new"
  rm -rf -- "$build"
  [[ "$(sha256sum -- "$target.new" | cut -d' ' -f1)" == "$digest" ]] || die "The installed native helper $name does not match its build."
  printf '%s\n' "$digest" > "$target.sha256.new"
  chown root:root -- "$target.sha256.new"
  chmod 0644 -- "$target.sha256.new"
  mv -fT -- "$target.new" "$target"
  mv -fT -- "$target.sha256.new" "$target.sha256"
  assert_root_file "$target"
  assert_root_file "$target.sha256"
}

render_jailshell() {
  cat <<'EOF'
#!/bin/sh
# Generated by xPanel: isolated jailed shell wrapper for account logins.
set -eu
umask 0027
if [ "$(id -u)" -lt 20000 ] || [ "$(id -u)" -gt 60000 ]; then
  echo "xPanel jailshell: account UID must be in 20000..60000" >&2
  exit 1
fi
case "${HOME:-}" in
  /home/*|/home[0-9]*/*) ;;
  *) echo "xPanel jailshell: invalid HOME" >&2; exit 1 ;;
esac
if [ -L "$HOME" ]; then
  echo "xPanel jailshell: account root is a symlink; refusing login" >&2
  exit 1
fi
export TMPDIR="$HOME/tmp"
export TMP="$HOME/tmp"
export TEMP="$HOME/tmp"
export PATH="/usr/local/bin:/usr/bin:/bin"
cd "$HOME"
exec /bin/bash --norc --noprofile --restricted "$@"
EOF
}

# A single deterministic renderer also supplies upgrade activation. It only
# emits text; write_config retains the existing protected backup/replace boundary.
render_managed_unit() {
  local mode=render renderer_script="$INSTALL_SOURCE_ROOT/scripts/managed-units.mjs"
  local executor="$NODE_BIN" rendered_node="$NODE_BIN"
  if [[ "$DRY_RUN" -eq 1 ]]; then
    mode=plan
    renderer_script="$SCRIPT_DIR/managed-units.mjs"
    executor="$UNIT_RENDER_NODE"
    # A Windows runtime executes the preview, but a Linux executable is rendered.
    if [[ "$rendered_node" =~ ^[A-Za-z]:[/\\] ]]; then rendered_node=/usr/bin/node; fi
  fi
  [[ -n "$executor" ]] || die "Node is required to render the installer plan."
  MSYS2_ARG_CONV_EXCL='--node-path=;--program-root=;--participants=' \
    "$executor" "$renderer_script" "$mode" "$1" "--node-path=$rendered_node" \
      "--program-root=$PROGRAM_ROOT" "--participants=$NEW_INSTALL"
}

render_xpanel_slice() {
  render_managed_unit xpanel.slice
}

render_agent_service() {
  render_managed_unit xpanel-agent.service
}

render_api_service() {
  render_managed_unit xpanel-api.service
}

# An upgraded EL host gets a component that came after its install; nothing else of the installer runs.
if [[ -n "$EL_SOURCE_BUILD" ]]; then
  [[ "$OS_FAMILY" == "rhel" && "$(id -u)" -eq 0 ]] || die "Source builds run as root on EL only."
  case "$EL_SOURCE_BUILD" in
    webalizer) install_el_webalizer ;;
    awstats) install_el_awstats ;;
    fts-xapian) install_el_fts_xapian ;;
    *) die "Unknown source build: $EL_SOURCE_BUILD" ;;
  esac
  exit 0
fi

if [[ "$DRY_RUN" -eq 1 ]]; then
  echo "=== xPanel Installer Dry-Run ==="
  echo "Rendering only; package availability, services and host permissions are not certified."
  echo "Detected OS       : ${OS_PRETTY_NAME:-$OS_ID $OS_VERSION_ID} (id=${OS_ID}, version=${OS_VERSION_ID}, family=${OS_FAMILY})"
  echo "Package Manager   : ${PKG_MGR}"
  echo "Required Node     : ${PINNED_NODE_VERSION} (preinstalled, checksum-verified artifact runtime)"
  if [[ "$NEW_INSTALL" -eq 1 ]]; then
    echo "Program layout    : authenticated releases/<version> with absolute current; source/dependency proof pending real execution"
  fi
  echo "Web Engine        : ${ENGINE} (Apache MPM=${APACHE_MPM})"
  if [[ "$ENGINE" != apache || "$APACHE_MPM" != itk ]]; then
    echo "Production preflight rejects this engine/MPM plan; Apache itk is required."
  fi
  echo "PHP Version       : ${PHP_VERSION}"
  echo "Bootstrap Packages: ${BOOTSTRAP_PACKAGES[*]}"
  echo "Repository Sources: ${REPOSITORY_SOURCES[*]}"
  echo "Repository Packages: ${REPOSITORY_PACKAGES[*]}"
  echo "Package List      : ${PACKAGES[*]}"
  echo "Kernel quota      : quota_v2 and quota_tree in every bootable kernel (Ubuntu adds linux-modules-extra as needed)"
  echo ""
  echo "--- Directory Layout ---"
  echo "chmod 0711 root:root /home"
  for dir in "${XPANEL_DIRS[@]}"; do
    echo "mkdir -p $dir"
  done
  echo "root:xpanel-agent 0750 /run/xpanel"
  echo "xpanel:xpanel 2770 /var/lib/xpanel; shared control.db mode 0660 for API and agent only"
  echo "root:xpanel 0751 /etc/xpanel; preserve-or-create agent.token, server.secret and ingress.secret at 0640 (values never printed)"
  echo "--- Runtime Environment ($RUNTIME_ENV) ---"
  render_runtime_env
  echo "--- API Environment ($API_ENV; existing operator settings preserved) ---"
  render_api_env
  echo ""
  echo "--- Kernel Symlink & Hardlink Protection ($SYSCTL_CONF) ---"
  render_sysctl_conf
  echo ""
  echo "--- Jailed Shell Wrapper ($JAILSHELL_BIN -> $JAILSHELL_LINK) ---"
  echo "install -m 0755 root:root $JAILSHELL_BIN"
  echo ""
  echo "--- Command-line API (/usr/local/bin/xuapi and xwhmapi -> /opt/xpanel/bin) ---"
  echo "install -m 0755 root:root /opt/xpanel/bin/xuapi /opt/xpanel/bin/xwhmapi; sockets /run/xpanel-api/{xuapi,xwhmapi}.sock"
  echo "build $PEER_IDENTITY_ADDON (SO_PEERCRED) with its .sha256"
  echo ""
  echo "--- Systemd cgroup v2 Slice Hierarchy ($SLICE_UNIT & xpanel-<uid>.slice) ---"
  render_xpanel_slice
  echo ""
  echo "--- Systemd Service Units ($AGENT_UNIT, $API_UNIT) ---"
  render_agent_service
  echo ""
  render_api_service
  echo "--- User Disk Quota ---"
  echo "ext4 holding /home: back up /etc/fstab, add usrjquota=aquota.user,jqfmt=vfsv1, remount, quotacheck, quotaon, verify"
  echo "XFS: requires the uquota mount option at boot; recorded as pending, never reported as enforced"
  echo "--- ACME HTTP-01 ---"
  echo "install -d -m 0755 root:root /var/lib/xpanel/acme"
  echo "setfacl -m u:nginx:x /var/lib/xpanel"
  echo "runuser -u nginx -- test -x /var/lib/xpanel and read /var/lib/xpanel/acme"
  if ((${#MANAGEMENT_TLS_ARGS[@]})); then
    echo "--- Explicit management TLS plan (no CA or service operation) ---"
    "$NODE_BIN" "$SCRIPT_DIR/management-tls.mjs" plan "${MANAGEMENT_TLS_ARGS[@]}"
    echo "Actual provisioning invokes configure and prepare; application bootstrap remains separate."
  fi
  if [[ "$WITH_MAIL" -eq 1 ]]; then
    echo "--- Local mail ---"
    echo "Dovecot conf.d/11-xpanel-mailboxes.conf (passwd-file and Postfix auth socket)"
    echo "Postfix submission 127.0.0.1:587 with reject_sender_login_mismatch"
    echo "virtual_transport = lmtp:unix:private/dovecot-lmtp"
  fi
  if [[ "$WITH_DNS" -eq 1 ]]; then
    echo "--- Authoritative DNS prerequisites ---"
    echo "PowerDNS BIND backend, named-checkzone candidate validation and dig observations"
    echo "Existing daemon backend and zones are preserved; reviewed launch=bind and bind-config wiring remains required."
  fi
  echo "=== Dry-Run Complete (no host files mutated) ==="
  exit 0
fi

if [[ "$(id -u)" -ne 0 ]]; then
  echo "ERROR: xPanel installer must be run as root (or pass --dry-run)." >&2
  exit 1
fi

[[ "$(uname -s)" == "Linux" ]] || die "Provisioning requires Linux; dry-run is portable."
[[ "$NEW_INSTALL" -eq 1 ]] || die "Live provisioning requires --new-install and explicit authenticated release trust. Existing flat installations require a separate reviewed migration."
[[ "$OS_RELEASE_FILE" == /etc/os-release ]] || die "Live provisioning uses the actual host os-release only."
[[ "$ENGINE" == "apache" && "$APACHE_MPM" == "itk" ]] || die "This provisioner requires Apache itk; no shared-identity fallback is permitted."
command -v runuser > /dev/null || die "runuser is required for unprivileged schema initialization."
command -v systemctl > /dev/null || die "systemd is required for service provisioning."
[[ -d /run/systemd/system ]] || die "A running systemd instance is required for provisioning."
assert_cgroup_and_quota_preflight
assert_root_file "$NODE_BIN"
[[ -x "$NODE_BIN" && "$("$NODE_BIN" --version)" == "v$PINNED_NODE_VERSION" ]] || die "A trusted pinned Node executable is required before staging."
command -v flock > /dev/null || die "flock is required to serialize native installation."
INSTALL_LOCK=/run/xpanel-installer.lock
if [[ ! -e "$INSTALL_LOCK" && ! -L "$INSTALL_LOCK" ]]; then
  (umask 077; set -o noclobber; : > "$INSTALL_LOCK") || die "Another installer created its lock; preserve its execution."
fi
assert_root_file "$INSTALL_LOCK"
[[ "$(stat -c '%U:%G:%a:%h:%s' -- "$INSTALL_LOCK")" == root:root:600:1:0 ]] || die "The installer lock has unexpected ownership or contents."
exec {INSTALL_LOCK_FD}<> "$INSTALL_LOCK"
flock -n "$INSTALL_LOCK_FD" || die "Another native installer is still running."
if systemctl is-active --quiet xpanel-api.service || systemctl is-active --quiet xpanel-agent.service; then
  die "Stop the existing xPanel services before changing provisioning; no live reconfiguration is attempted."
fi
if [[ -e /var/lib/xpanel/control.db || -L /var/lib/xpanel/control.db ]]; then
  [[ -f /var/lib/xpanel/control.db && ! -L /var/lib/xpanel/control.db ]] || die "control.db must be a regular file."
  [[ "$(stat -c %U:%G:%a /var/lib/xpanel/control.db)" == "xpanel:xpanel:660" ]] || die "Existing control.db ownership/mode requires an explicit reviewed repair."
fi
prepared_release=""
if [[ "$RESUME_PREPARED" -eq 1 ]]; then
  prepared_release="$("$NODE_BIN" "$SCRIPT_DIR/install-bootstrap.mjs" resume "${NEW_INSTALL_ARGS[@]}")"
else
  "$NODE_BIN" "$SCRIPT_DIR/install-bootstrap.mjs" verify "${NEW_INSTALL_ARGS[@]}" > /dev/null
fi
if [[ "$WITH_DNS" -eq 1 ]]; then
  [[ -n "$DNS_ADDRESS" ]] || die "Fresh authoritative DNS requires --dns-address with an assigned host address."
  if [[ "$RESUME_PREPARED" -eq 1 ]]; then verify_resumed_dns inspect; fi
  for existing_dns in /etc/powerdns/pdns.conf /etc/pdns/pdns.conf /etc/powerdns/named.conf.xpanel-zones; do
    if [[ -e "$existing_dns" || -L "$existing_dns" ]]; then
      local_vendor_dns=/etc/powerdns/pdns.conf
      [[ "$OS_FAMILY" != rhel ]] || local_vendor_dns=/etc/pdns/pdns.conf
      [[ "$RESUME_PREPARED" -eq 1 && "$existing_dns" == "$local_vendor_dns" ]] || die "An existing DNS configuration requires a reviewed backend migration; it was preserved."
    fi
  done
  for dns_directory in /etc/powerdns /etc/pdns /var/lib/powerdns /var/lib/powerdns/zones; do
    [[ ! -L "$dns_directory" ]] || die "An existing DNS directory is symbolic; preserved for review."
    if [[ -e "$dns_directory" ]]; then assert_root_owned_path "$dns_directory"; fi
  done
  if [[ -d /var/lib/powerdns/zones ]]; then
    [[ -z "$(find /var/lib/powerdns/zones -mindepth 1 -maxdepth 1 -print -quit)" ]] || die "Existing DNS zones require reviewed migration; preserved."
  fi
  FRESH_DNS=1
fi
if [[ "$WITH_MARIADB" -eq 1 ]]; then
  FRESH_MARIADB=1
  for database_directory in /var/lib/mysql /var/lib/mariadb; do
    [[ ! -L "$database_directory" ]] || die "An existing MariaDB data directory is symbolic; preserved for review."
    if [[ -d "$database_directory" && -n "$(find "$database_directory" -mindepth 1 -maxdepth 1 -print -quit)" ]]; then FRESH_MARIADB=0; fi
  done
fi
if [[ "$WITH_DNS" -eq 1 ]]; then
  "$NODE_BIN" --input-type=module -e 'import{isIP}from"node:net";import{networkInterfaces}from"node:os";const ip=process.argv[1];if(!isIP(ip)||ip.includes("%")||!Object.values(networkInterfaces()).flat().some(x=>x&&!x.internal&&x.address===ip))process.exit(1)' "$DNS_ADDRESS" || die "DNS address must be an actual assigned non-loopback host address."
fi
echo "[0/6] Preparing quota modules before publishing new installation state..."
if [[ "$OS_FAMILY" == debian ]]; then
  export DEBIAN_FRONTEND=noninteractive
  export NEEDRESTART_MODE=l
  apt-get update -y
fi
ensure_kernel_quota_format
if [[ "$RESUME_PREPARED" -eq 0 ]]; then
  prepared_release="$("$NODE_BIN" "$SCRIPT_DIR/install-bootstrap.mjs" prepare "${NEW_INSTALL_ARGS[@]}")"
else
  resumed_release="$("$NODE_BIN" "$SCRIPT_DIR/install-bootstrap.mjs" resume "${NEW_INSTALL_ARGS[@]}")"
  [[ "$resumed_release" == "$prepared_release" ]] || die "Prepared installation identity changed during OS prerequisite preparation."
fi
INSTALL_SOURCE_ROOT="$(printf '%s' "$prepared_release" | "$NODE_BIN" --input-type=module -e 'let s="";for await(const c of process.stdin)s+=c;const v=JSON.parse(s);if(v.status!=="prepared"||!/^\/opt\/xpanel\/releases\/(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$/.test(v.releaseRoot))process.exit(1);process.stdout.write(v.releaseRoot)')"
PROGRAM_ROOT="$INSTALL_SOURCE_ROOT"
assert_pinned_runtime
for directory in /home /var/lib/xpanel "${XPANEL_DIRS[@]}"; do
  [[ ! -L "$directory" ]] || die "Managed directory is symbolic: $directory"
  if [[ -e "$directory" ]]; then
    [[ -d "$directory" ]] || die "Managed directory path is not a directory: $directory"
    stat -c 'Provisioning metadata before change: %n uid=%u gid=%g mode=%a' -- "$directory"
  fi
done

echo "[1/6] Creating xPanel directories and locking down /home to 0711 (root:root)..."
getent group xpanel > /dev/null || groupadd --system xpanel
getent group xpanel-agent > /dev/null || groupadd --system xpanel-agent
if ! id xpanel > /dev/null 2>&1; then
  useradd --system --gid xpanel --groups xpanel-agent --home-dir /var/lib/xpanel --shell /usr/sbin/nologin xpanel
fi
[[ "$(id -gn xpanel)" == "xpanel" && "$(id -u xpanel)" -ne 0 ]] || die "Existing xpanel identity has incompatible privileges."
[[ "$(getent passwd xpanel | cut -d: -f6)" == /var/lib/xpanel ]] || die "The xpanel service identity has an unexpected home directory."
case "$(getent passwd xpanel | cut -d: -f7)" in
  /sbin/nologin|/usr/sbin/nologin) ;;
  *) die "The xpanel service identity must have a non-login shell." ;;
esac
assert_service_groups
usermod -a -G xpanel-agent xpanel
AGENT_GID="$(getent group xpanel-agent | cut -d: -f3)"
[[ "$AGENT_GID" =~ ^[1-9][0-9]*$ ]] || die "Dedicated agent group must have a positive numeric GID."
mkdir -p /home
chown root:root /home
chmod 0711 /home

install -d -o xpanel -g xpanel -m 2770 /var/lib/xpanel
install -d -o xpanel -g xpanel -m 2750 /var/lib/xpanel/state /var/lib/xpanel/generations
# Traverse-only for others: each account's PHP-FPM master opens its own log under php-fpm/<user>.
install -d -o xpanel -g xpanel -m 2751 /var/log/xpanel
# Traverse-only for others: an account's PHP-FPM master reads its pool file in php-fpm/<version>, and the account
# probe lives in account-probe; only public material inside is world-readable, secrets carry their own modes.
install -d -o root -g xpanel -m 0751 /etc/xpanel
install -d -o root -g root -m 0750 /etc/xpanel/userdata
install -d -o root -g xpanel-agent -m 0750 /run/xpanel
install -d -o root -g root -m 0755 /opt/xpanel/bin
install -d -o root -g root -m 0755 /usr/local/libexec/xpanel/hooks
provision_credential /etc/xpanel/agent.token
provision_credential /etc/xpanel/server.secret
provision_credential /etc/xpanel/ingress.secret
write_config "$RUNTIME_ENV" render_runtime_env 0640 xpanel
if [[ ! -e "$API_ENV" && ! -L "$API_ENV" ]]; then
  write_config "$API_ENV" render_api_env 0640 xpanel
else
  assert_root_file "$API_ENV"
  [[ "$(stat -c %G -- "$API_ENV")" == xpanel && "$(stat -c %a -- "$API_ENV")" =~ ^(600|640)$ ]] || die "Existing api.env must be root:xpanel with mode 0600 or 0640."
fi

echo "[2/6] Installing packages via ${PKG_MGR}..."
if [[ "$OS_FAMILY" == "debian" ]]; then
  export DEBIAN_FRONTEND=noninteractive
  export NEEDRESTART_MODE=l
  apt-get update -y
  apt-get install -y --no-install-recommends "${BOOTSTRAP_PACKAGES[@]}"
  for repository in "${REPOSITORY_SOURCES[@]}"; do
    add-apt-repository -y -n "$repository"
  done
  apt-get update -y
  # Web Disk needs lighttpd, but its postinst starts the distribution daemon on :80 before nginx's postinst can bind
  # it (Ubuntu 22.04). Masked for the package step, it never starts; the OS configuration below then disables it.
  systemctl mask --runtime lighttpd.service
  apt-get install -y --no-install-recommends "${PACKAGES[@]}"
  systemctl unmask --runtime lighttpd.service
else
  dnf install -y --setopt=install_weak_deps=False "${BOOTSTRAP_PACKAGES[@]}"
  for repository in "${REPOSITORY_SOURCES[@]}"; do
    dnf config-manager --set-enabled "$repository"
  done
  dnf install -y "${EPEL_PACKAGES[@]}"
  dnf install -y "$REMI_RELEASE_PACKAGE"
  dnf install -y --setopt=install_weak_deps=False "${PACKAGES[@]}"
fi

if [[ "$OS_FAMILY" == "rhel" && "$APACHE_MPM" == "itk" ]]; then
  echo "[2a/6] Building Apache mpm-itk from its pinned upstream release..."
  install_el_mpm_itk
  record_el_source_build mpm-itk httpd
fi
if [[ "$OS_FAMILY" == "rhel" ]]; then
  echo "[2a/6] Building the statistics engines EL repositories lack from their pinned upstream releases..."
  install_el_webalizer
  record_el_source_build webalizer
  if [[ "$OS_MAJOR" -ge 10 ]]; then
    install_el_awstats
    record_el_source_build awstats
  fi
fi
if [[ "$OS_FAMILY" == "rhel" && "$WITH_MAIL" -eq 1 ]]; then
  echo "[2a/6] Building the Dovecot search index plugin from its pinned upstream release..."
  install_el_fts_xapian
  record_el_source_build fts-xapian dovecot
fi
echo "[2/6] Ensuring every bootable kernel carries the quota format modules..."
assert_bootable_kernel_quota_format
echo "[2/6] Applying the web server and service configuration of the OS profile..."
apply_os_configuration
if [[ "$WITH_MODSECURITY" -eq 1 ]]; then
  if [[ "$OS_FAMILY" == "debian" ]]; then
    if [[ -f /etc/modsecurity/modsecurity.conf-recommended && ! -f /etc/modsecurity/modsecurity.conf ]]; then
      cp -p /etc/modsecurity/modsecurity.conf-recommended /etc/modsecurity/modsecurity.conf
    fi
    if [[ -f /etc/modsecurity/modsecurity.conf ]]; then
      sed -i 's/^SecRuleEngine .*/SecRuleEngine DetectionOnly/' /etc/modsecurity/modsecurity.conf
    fi
  elif [[ -f /etc/httpd/conf.d/mod_security.conf ]]; then
    sed -i 's/^[[:space:]]*SecRuleEngine .*/    SecRuleEngine DetectionOnly/' /etc/httpd/conf.d/mod_security.conf
  fi
fi
if selinuxenabled 2> /dev/null; then
  echo "[2/6] Setting the SELinux policy xPanel needs while SELinux stays enforcing..."
  configure_selinux
fi

echo "[2b/6] Opening /var/lib/xpanel so nginx can serve ACME HTTP-01 challenges..."
if ! id nginx >/dev/null 2>&1; then
  useradd --system --no-create-home --shell /usr/sbin/nologin nginx
fi
install -d -o root -g root -m 0755 /var/lib/xpanel/acme
setfacl -m u:nginx:x /var/lib/xpanel
runuser -u nginx -- /usr/bin/test -x /var/lib/xpanel
runuser -u nginx -- /usr/bin/test -x /var/lib/xpanel/acme
runuser -u nginx -- /usr/bin/test -r /var/lib/xpanel/acme
if [[ "$WITH_MAIL" -eq 1 ]]; then
  echo "[2c/6] Configuring Dovecot mailboxes, LMTP delivery, and loopback submission..."
  install_local_mail
fi
if [[ "$WITH_DNS" -eq 1 ]]; then
  echo "[2d/6] Configuring the new PowerDNS BIND backend with candidate validation tools..."
  provision_fresh_dns
fi
if [[ "$WITH_MARIADB" -eq 1 ]]; then
  echo "[2e/6] Verifying protected local MariaDB administrator access..."
  provision_mariadb_admin
fi

echo "[2f/6] Creating the self-signed default certificate nginx serves for names no account binds..."
ensure_default_certificate
echo "[3/6] Installing xpanel-jailshell at ${JAILSHELL_BIN}..."
write_config "$JAILSHELL_BIN" render_jailshell 0755
backup_config "$JAILSHELL_LINK"
assert_root_owned_path "$(dirname -- "$JAILSHELL_LINK")"
ln -sfnT "$JAILSHELL_BIN" "$JAILSHELL_LINK"
if ! grep -qxF "$JAILSHELL_BIN" /etc/shells 2>/dev/null; then
  if [[ -e /etc/shells || -L /etc/shells ]]; then assert_root_file /etc/shells; fi
  backup_config /etc/shells
  echo "$JAILSHELL_BIN" >> /etc/shells
fi

echo "[3b/6] Building the native account-file, terminal PTY and peer identity helpers in /opt/xpanel/bin..."
install_native_helper account-files "$ACCOUNT_FILES_BIN"
install_native_helper terminal-pty "$TERMINAL_PTY_BIN"
install_native_helper peer-identity "$PEER_IDENTITY_ADDON"

echo "[4/6] Applying kernel symlink & hardlink protection (${SYSCTL_CONF})..."
write_config "$SYSCTL_CONF" render_sysctl_conf
sysctl -p "$SYSCTL_CONF"

echo "[5/6] Writing systemd slice and service units..."
write_config "$SLICE_UNIT" render_xpanel_slice
write_config "$AGENT_UNIT" render_agent_service
write_config "$API_UNIT" render_api_service
write_config "$TMPFILES_CONF" render_tmpfiles_conf
systemctl daemon-reload

# Initialize the database under the API identity before the root daemon opens it.
# SQLite WAL/SHM sidecars inherit the database's group-readable/writable mode.
(umask 0007; runuser -u xpanel -- env XPANEL_DB_PATH=/var/lib/xpanel/control.db XPANEL_STATE_DIR=/var/lib/xpanel/state "$NODE_BIN" "$PROGRAM_ROOT/apps/api/src/main.ts" status > /dev/null)
chmod 0660 /var/lib/xpanel/control.db
install -d -o root -g root -m 0755 /var/lib/xpanel-lifecycle
prepare_agent_state_directories
install -d -o root -g root -m 0700 /var/lib/xpanel-lifecycle/backups
install -d -o root -g root -m 0700 /run/xpanel/lifecycle-agent
install -d -o xpanel -g xpanel -m 0700 /run/xpanel/lifecycle-api
"$NODE_BIN" "$INSTALL_SOURCE_ROOT/scripts/install-bootstrap.mjs" admission > /dev/null
if [[ ! -e /opt/xpanel/bin/xpanel-ctl && ! -L /opt/xpanel/bin/xpanel-ctl ]]; then
  install -o root -g root -m 0755 "$INSTALL_SOURCE_ROOT/bin/xpanel-ctl" /opt/xpanel/bin/xpanel-ctl
else
  assert_root_file /opt/xpanel/bin/xpanel-ctl
  cmp -s "$INSTALL_SOURCE_ROOT/bin/xpanel-ctl" /opt/xpanel/bin/xpanel-ctl || die "Existing CLI wrapper differs; preserved for review."
fi
if [[ ! -e /opt/xpanel/bin/node && ! -L /opt/xpanel/bin/node ]]; then
  ln -s "$NODE_BIN" /opt/xpanel/bin/node
else
  [[ -L /opt/xpanel/bin/node && "$(readlink /opt/xpanel/bin/node)" == "$NODE_BIN" ]] || die "Existing CLI runtime link differs; preserved for review."
fi
if [[ ! -e /usr/local/bin/xpanel-ctl && ! -L /usr/local/bin/xpanel-ctl ]]; then
  assert_root_owned_path /usr/local/bin
  ln -s /opt/xpanel/bin/xpanel-ctl /usr/local/bin/xpanel-ctl
else
  [[ -L /usr/local/bin/xpanel-ctl && "$(readlink /usr/local/bin/xpanel-ctl)" == /opt/xpanel/bin/xpanel-ctl ]] || die "Existing CLI entrypoint was preserved for review."
fi
# xuapi / xwhmapi resolve the current release themselves, like xpanel-ctl; the API service authorizes every call.
assert_root_owned_path /usr/local/bin
for cli in "${CLI_API_COMMANDS[@]}"; do
  if [[ ! -e "/opt/xpanel/bin/$cli" && ! -L "/opt/xpanel/bin/$cli" ]]; then
    install -o root -g root -m 0755 "$INSTALL_SOURCE_ROOT/bin/$cli" "/opt/xpanel/bin/$cli"
  else
    assert_root_file "/opt/xpanel/bin/$cli"
    cmp -s "$INSTALL_SOURCE_ROOT/bin/$cli" "/opt/xpanel/bin/$cli" || die "Existing CLI wrapper differs; preserved for review."
  fi
  if [[ ! -e "/usr/local/bin/$cli" && ! -L "/usr/local/bin/$cli" ]]; then
    ln -s "/opt/xpanel/bin/$cli" "/usr/local/bin/$cli"
  else
    [[ -L "/usr/local/bin/$cli" && "$(readlink "/usr/local/bin/$cli")" == "/opt/xpanel/bin/$cli" ]] || die "Existing CLI entrypoint was preserved for review."
  fi
done

echo "[5b/6] Enforcing user disk quota on the filesystem that holds /home..."
# Account provisioning refuses until user quota is enforced there; ext4 is set up here (fstab backup,
# journaled quota, remount, quotacheck, quotaon), XFS needs the uquota mount option at boot.
quota_status=0
quota_report="$("$NODE_BIN" "$PROGRAM_ROOT/apps/agent/src/quota-setup.ts" /home)" || quota_status=$?
case "$quota_status" in
  0) record_install_phase quota completed "$quota_report" ;;
  2)
    record_install_phase quota pending "$quota_report"
    echo "WARNING: user disk quota is not enforced: $quota_report" >&2
    echo "Account creation refuses until it is. On XFS add the uquota mount option (rootflags=uquota for /) and reboot, then run: xpanel init-quotas" >&2
    ;;
  *)
    record_install_phase quota failed "$quota_report"
    die "User disk quota setup stopped part-way ($quota_report); verify /etc/fstab and the mount before continuing."
    ;;
esac

echo "[6/6] Reloading systemd daemon and enabling services..."
if ((${#MANAGEMENT_TLS_ARGS[@]})); then
  "$NODE_BIN" "$INSTALL_SOURCE_ROOT/scripts/management-tls.mjs" configure "${MANAGEMENT_TLS_ARGS[@]}"
  "$NODE_BIN" "$INSTALL_SOURCE_ROOT/scripts/management-tls.mjs" prepare
fi
systemctl enable xpanel.slice xpanel-agent.service xpanel-api.service
if ((${#MANAGEMENT_TLS_ARGS[@]})); then
  "$NODE_BIN" "$INSTALL_SOURCE_ROOT/scripts/install-bootstrap.mjs" capture > /dev/null
else
  record_install_phase ownership pending
  echo "Installation ownership remains pending until the real management TLS/4-unit surface exists; no active ownership receipt was issued."
fi
echo "xPanel provisioning steps completed; live host qualification remains pending."
echo "Services are enabled but not started. Provision the root identity locally via reset-password --password-stdin, verify configured HTTPS origins, and choose optional MFA before administrative use."
echo "Live installation, reboot, tenant isolation and restore qualification remain required."
if [[ "$WITH_DNS" -eq 1 ]]; then
  echo "The fresh PowerDNS BIND backend is active; independent served-zone qualification remains required."
fi
