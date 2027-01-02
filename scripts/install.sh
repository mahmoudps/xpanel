#!/usr/bin/env bash
# xPanel Pure-Rust Bootstrap Installer & Dry-Run Verifier
# Distribution package plans (live installation qualification is still required):
#   - Ubuntu 22.04 LTS (jammy), 24.04 LTS (noble) & 26.04 LTS (resolute) via apt-get
#   - Debian 12 (bookworm) & Debian 13 (trixie) via apt-get
#   - CentOS Stream 9/10, AlmaLinux 8/9/10, Rocky Linux 8/9/10 via dnf
set -euo pipefail
# Every file gets the mode this script means, whatever umask it was started with (xpanel-install.sh runs with 077).
umask 022
export PATH=/usr/sbin:/usr/bin:/sbin:/bin
# What it reads of other programs' messages is English, whatever language the server speaks.
export LC_ALL=C.UTF-8
unset LANGUAGE

DRY_RUN=0
EL_SOURCE_BUILD=""
ADD_PHP_REPOSITORY=0
ADD_SERVICE=""
OS_RELEASE_FILE="${XPANEL_OS_RELEASE:-/etc/os-release}"
ENGINE="apache"
PHP_VERSION=""
APACHE_MPM=""
WITH_MAIL=0
WITH_DNS=0
WITH_FTP=0
WITH_MARIADB=0
WITH_MODSECURITY=0
INSTALL_ROOT="/opt/xpanel"
INSTALL_SOURCE_ROOT="$INSTALL_ROOT"
PROGRAM_ROOT="/opt/xpanel/current"
NEW_INSTALL=0
RESUME_PREPARED=0
KERNEL_SNAPSHOT=""
ARTIFACT_PATH=""
ARTIFACT_SHA256=""
RELEASE_TRUST_FILE="/etc/xpanel/release-trust.json"
RELEASE_KEYS_FILE="/etc/xpanel/release-keys.json"
SIGNING_KEY_FILE="/etc/xpanel/release-hmac.key"
KEY_ID=""
SIGNING_KEY_GIVEN=0
DNS_ADDRESS=""
FRESH_DNS=0
FRESH_MARIADB=0
INSTALL_JOURNAL="/var/lib/xpanel/install-journal.json"
ROOT_PASSWORD_FILE=/root/xpanel-root-password
SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)"
CTL_BIN="${XPANEL_CTL_BIN:-}"
AGENT_GID="ALLOCATED_AT_INSTALL"
BACKUP_STAMP="$(date -u +%Y%m%dT%H%M%SZ).$$"
MANAGEMENT_TLS_ARGS=()
MIGRATE_IN_PLACE=0
IN_PLACE_RUN=0
PACKAGE_JOB=0
INSTALL_AHEAD=0
SITES_PHP=()
PACKAGES_GONE=()
PACKAGES_REMOVE=()
SOURCES_GONE=()
PATHS_GONE=()
PACKAGES_FETCHED=0
CLOSING_NOTE=""
INPLACE_ARGS=()
INSTALLER_ARGS=()
CONVERSION_ONLY=""

for arg in "$@"; do
  case "$arg" in
    --migrate-in-place)
      MIGRATE_IN_PLACE=1
      continue
      ;;
    --cleanup-after-verify|--no-auto-rollback)
      INPLACE_ARGS+=("$arg")
      continue
      ;;
    --keep-php-functions)
      # The conversion reads it among the installer's options, which a resumed run finds again.
      INSTALLER_ARGS+=("$arg")
      CONVERSION_ONLY="$arg"
      continue
      ;;
  esac
  [[ "$arg" == --dry-run ]] || INSTALLER_ARGS+=("$arg")
  case "$arg" in
    --dry-run)
      DRY_RUN=1
      ;;
    --el-source-build=*)
      EL_SOURCE_BUILD="${arg#*=}"
      ;;
    --add-php-repository)
      ADD_PHP_REPOSITORY=1
      ;;
    --add-service=*)
      ADD_SERVICE="${arg#*=}"
      case "$ADD_SERVICE" in
        mail) WITH_MAIL=1 ;;
        ftp) WITH_FTP=1 ;;
        *) echo "ERROR: Unknown service: $ADD_SERVICE" >&2; exit 1 ;;
      esac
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
    --artifact=*)
      ARTIFACT_PATH="${arg#*=}"
      ;;
    --artifact-sha256=*|--sha256=*)
      ARTIFACT_SHA256="${arg#*=}"
      ;;
    --release-trust-file=*)
      RELEASE_TRUST_FILE="${arg#*=}"
      ;;
    --release-keys-file=*)
      RELEASE_KEYS_FILE="${arg#*=}"
      ;;
    --signing-key=*)
      SIGNING_KEY_FILE="${arg#*=}"
      SIGNING_KEY_GIVEN=1
      ;;
    --key-id=*)
      KEY_ID="${arg#*=}"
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
    --management-hostname=*|--management-address=*|--accept-acme-terms)
      MANAGEMENT_TLS_ARGS+=("$arg")
      ;;
    --in-place-run)
      IN_PLACE_RUN=1
      ;;
    --packages-ahead)
      PACKAGE_JOB=1
      INSTALL_AHEAD=1
      ;;
    --packages-download)
      PACKAGE_JOB=1
      ;;
    --sites-php=*)
      IFS=, read -r -a SITES_PHP <<< "${arg#*=}"
      ;;
    --packages-gone=*)
      IFS=, read -r -a PACKAGES_GONE <<< "${arg#*=}"
      ;;
    --packages-remove=*)
      IFS=, read -r -a PACKAGES_REMOVE <<< "${arg#*=}"
      ;;
    --sources-gone=*)
      IFS=, read -r -a SOURCES_GONE <<< "${arg#*=}"
      ;;
    --paths-gone=*)
      IFS=, read -r -a PATHS_GONE <<< "${arg#*=}"
      ;;
    --packages-fetched)
      PACKAGES_FETCHED=1
      ;;
    --closing-note=*)
      CLOSING_NOTE="${arg#*=}"
      ;;
    --help|-h)
      echo "Usage: $0 [--dry-run] [--migrate-in-place [--cleanup-after-verify] [--no-auto-rollback] [--keep-php-functions]] [--new-install|--resume-prepared --artifact=FILE --sha256=HEX --signing-key=FILE --key-id=ID] [--kernel-snapshot=YYYYMMDDTHHMMSSZ] [--os-release=/etc/os-release] [--engine=apache] [--php=8.3] [--apache-mpm=itk] [--with-mail] [--with-dns --dns-address=IP] [--with-ftp] [--with-mariadb] [--with-modsecurity] [--management-hostname=NAME --management-address=IP --accept-acme-terms]"
      exit 0
      ;;
    *)
      echo "Unknown option: $arg" >&2
      exit 1
      ;;
  esac
done

resolve_ctl_bin() {
  if [[ -n "$CTL_BIN" && -x "$CTL_BIN" ]]; then
    return 0
  fi
  local candidate
  for candidate in \
    "$SCRIPT_DIR/../rust/bin/xpanel-ctl" \
    /opt/xpanel/current/rust/bin/xpanel-ctl \
    /opt/xpanel/bin/xpanel-ctl
  do
    if [[ -x "$candidate" ]]; then
      # The trust checks refuse symbolic parents, and /opt/xpanel/current is one: use the real path.
      CTL_BIN="$(readlink -f -- "$candidate")"
      return 0
    fi
  done
  return 1
}

# A server that runs another control panel, or none, becomes an xPanel server on the same machine. The
# in-place engine plans it, then runs it, and installs xPanel through this script with --new-install and
# the options given here (docs/IN-PLACE-MIGRATION.md).
if [[ "$MIGRATE_IN_PLACE" -eq 1 ]]; then
  [[ "$NEW_INSTALL" -eq 0 ]] || { echo "ERROR: --migrate-in-place installs xPanel itself; leave out --new-install and --resume-prepared." >&2; exit 1; }
  CTL_BIN="${XPANEL_CTL_BIN:-$SCRIPT_DIR/../rust/bin/xpanel-ctl}"
  [[ -x "$CTL_BIN" ]] || { echo "ERROR: --migrate-in-place runs from an extracted release: $CTL_BIN is missing." >&2; exit 1; }
  apply_args=(inplace apply "${INPLACE_ARGS[@]}")
  [[ "$DRY_RUN" -eq 0 ]] || apply_args+=(--dry-run)
  exec "$CTL_BIN" "${apply_args[@]}" -- "${INSTALLER_ARGS[@]}"
fi
CONVERSION_ONLY="${INPLACE_ARGS[0]:-$CONVERSION_ONLY}"
if [[ -n "$CONVERSION_ONLY" ]]; then
  echo "ERROR: $CONVERSION_ONLY belongs to --migrate-in-place." >&2
  exit 1
fi

if [[ "$NEW_INSTALL" -eq 0 && ( -n "$ARTIFACT_PATH" || -n "$ARTIFACT_SHA256" || -n "$DNS_ADDRESS" || -n "$KERNEL_SNAPSHOT" ) ]]; then
  echo "ERROR: Explicit release trust and DNS address options require --new-install." >&2
  exit 1
fi

if [[ ! -f "$OS_RELEASE_FILE" ]]; then
  echo "ERROR: OS release file not found at $OS_RELEASE_FILE" >&2
  exit 1
fi

# The panel answers on its management name, so a live install needs it. The name may stand alone: it gives the API
# its three origins, and the certificate follows later with xpanel-ctl tls apply. Any other management option asks
# for all three.
management_tls_planned() {
  ((${#MANAGEMENT_TLS_ARGS[@]})) && [[ ${#MANAGEMENT_TLS_ARGS[@]} -gt 1 || "${MANAGEMENT_TLS_ARGS[0]}" != --management-hostname=* ]]
}

if management_tls_planned; then
  if resolve_ctl_bin; then
    "$CTL_BIN" tls plan "${MANAGEMENT_TLS_ARGS[@]}" > /dev/null
  fi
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
# What each system's archives hold, as `apt_profile_for_os` in rust/crates/xpanel-os reads it:
# PHP_SOURCE is where PHP comes from (the PPA on Ubuntu 22.04 and 24.04, Sury on Ubuntu 26.04 and
# Debian, Remi on Enterprise Linux); SURY_CODENAME is the suite there; DOVECOT_SYNTAX is how its
# Dovecot reads settings (`named` for the Dovecot 2.4 of Ubuntu 26.04 and Debian 13, as
# `XpanelOsProfile::dovecot_syntax` gives it); Ubuntu 26.04 and Debian 13 ship no Webalizer; only
# Ubuntu 22.04 and 24.04 keep the quota modules in linux-modules-extra.
PHP_SOURCE=""
SURY_CODENAME=""
PHP_DEFAULT="8.3"
DOVECOT_SYNTAX=unnamed
WEBALIZER_PACKAGED=1
QUOTA_EXTRA_MODULES=0

# Ends the install on a system xPanel has no packages for, with the way its accounts can still take.
unsupported_system() {
  echo "ERROR: Unsupported $1. The accounts of a control panel on this server can still move: install xPanel on a new server and take them from there (xWHM, Transfers, or xwhmapi import server <this server> --all)." >&2
  exit 1
}

case "$OS_ID" in
  ubuntu)
    case "$OS_VERSION_ID" in
      22.04|24.04) PHP_SOURCE=ppa QUOTA_EXTRA_MODULES=1 ;;
      # The PPA builds nothing for 26.04 (read on 2026-12-27); Sury's own repository does.
      26.04) PHP_SOURCE=sury SURY_CODENAME=resolute DOVECOT_SYNTAX=named WEBALIZER_PACKAGED=0 ;;
      *) unsupported_system "Ubuntu version '$OS_VERSION_ID' (supported: 22.04, 24.04, 26.04)" ;;
    esac
    OS_FAMILY="debian"
    PKG_MGR="apt-get"
    [[ -z "$APACHE_MPM" ]] && APACHE_MPM="itk"
    ;;
  debian)
    case "$OS_VERSION_ID" in
      12) SURY_CODENAME=bookworm ;;
      13) SURY_CODENAME=trixie DOVECOT_SYNTAX=named WEBALIZER_PACKAGED=0 ;;
      *) unsupported_system "Debian version '$OS_VERSION_ID' (supported: 12, 13)" ;;
    esac
    PHP_SOURCE=sury
    OS_FAMILY="debian"
    PKG_MGR="apt-get"
    [[ -z "$APACHE_MPM" ]] && APACHE_MPM="itk"
    ;;
  centos|almalinux|rocky)
    PHP_SOURCE=remi
    if [[ "$OS_MAJOR" == "8" && "$OS_ID" != "centos" ]]; then
      PHP_SOURCE=remi-el8
    elif [[ "$OS_MAJOR" != "9" && "$OS_MAJOR" != "10" ]]; then
      unsupported_system "Enterprise Linux version '$OS_VERSION_ID' for '$OS_ID' (supported: 9 and 10, and 8 of AlmaLinux and Rocky Linux)"
    fi
    OS_FAMILY="rhel"
    PKG_MGR="dnf"
    [[ -z "$APACHE_MPM" ]] && APACHE_MPM="itk"
    ;;
  *) unsupported_system "distribution ID='$OS_ID' VERSION_ID='$OS_VERSION_ID'" ;;
esac
if [[ "$PHP_SOURCE" == sury && -n "$OS_CODENAME" && "$OS_CODENAME" != "$SURY_CODENAME" ]]; then
  echo "ERROR: Codename '$OS_CODENAME' does not match VERSION_ID '$OS_VERSION_ID'" >&2
  exit 1
fi

if [[ -n "$KERNEL_SNAPSHOT" && "$QUOTA_EXTRA_MODULES" -ne 1 ]]; then
  echo "ERROR: Historical kernel snapshots are supported only for Ubuntu 22.04 and 24.04." >&2
  exit 1
fi

# The versions each package source builds and the modules a version builds in follow
# `XpanelOsProfile::php_versions` and `php_packages` in rust/crates/xpanel-os.
[[ -n "$PHP_VERSION" ]] || PHP_VERSION="$PHP_DEFAULT"
php_at_least() { [[ "$(printf '%s\n' "$1" "$PHP_VERSION" | sort -V | head -n 1)" == "$1" ]]; }
case "$PHP_SOURCE" in
  remi) PHP_BUILT=(7.4 8.0 8.1 8.2 8.3 8.4 8.5 8.6) ;;
  *) PHP_BUILT=(5.6 7.0 7.1 7.2 7.3 7.4 8.0 8.1 8.2 8.3 8.4 8.5 8.6) ;;
esac
case "$PHP_VERSION" in
  5.6|7.0|7.1|7.2|7.3|7.4|8.0|8.1|8.2|8.3|8.4|8.5|8.6)
    if [[ " ${PHP_BUILT[*]} " != *" $PHP_VERSION "* ]]; then
      echo "ERROR: PHP $PHP_VERSION is not built for this system: its package source builds PHP ${PHP_BUILT[0]} to ${PHP_BUILT[-1]}." >&2
      exit 1
    fi
    ;;
  *)
    echo "ERROR: --php takes a version from 5.6 to 8.6, such as --php=$PHP_DEFAULT." >&2
    exit 1
    ;;
esac
if [[ "$WITH_MODSECURITY" -eq 1 && "$OS_FAMILY" == rhel && "$OS_MAJOR" != "9" ]]; then
  echo "ERROR: ModSecurity for nginx is not packaged for Enterprise Linux $OS_MAJOR. Install without --with-modsecurity." >&2
  exit 1
fi
# Jammy builds libmodsecurity3 but no nginx connector; `assert_modsecurity_packaged` in rust/crates/xpanel-os refuses the same.
if [[ "$WITH_MODSECURITY" -eq 1 && "$OS_ID" == ubuntu && "$OS_VERSION_ID" == "22.04" ]]; then
  echo "ERROR: ModSecurity for nginx is not packaged for Ubuntu 22.04: its archive builds no libnginx-mod-http-modsecurity. Install without --with-modsecurity." >&2
  exit 1
fi
PHP_COMPACT="${PHP_VERSION//./}"
# Sury's PHP source (https://packages.sury.org/php/README.txt). The key in its keyring
# package must carry this primary fingerprint before apt trusts the source.
SURY_PHP_URI="https://packages.sury.org/php/"
SURY_PHP_KEYRING_PACKAGE_URL="https://packages.sury.org/debsuryorg-archive-keyring.deb"
SURY_PHP_KEY_FINGERPRINT="15058500A0235D97F5D10063B188E2B695BD4743"
SURY_PHP_KEYRING="/usr/share/keyrings/debsuryorg-archive-keyring.gpg"
SURY_PHP_SOURCES="/etc/apt/sources.list.d/php.sources"
# The packages of the optional services, which a server can also get later (--add-service).
SERVICE_PACKAGES=()
if [[ "$OS_FAMILY" == "debian" ]]; then
  BOOTSTRAP_PACKAGES=(ca-certificates curl gnupg adduser acl openssl zstd logrotate)
  # PHP programs name zones such as `US/Eastern`, `Asia/Calcutta` and `PRC`; the older systems have them in tzdata.
  [[ "$OS_ID$OS_VERSION_ID" =~ ^(ubuntu22\.04|debian12)$ ]] || BOOTSTRAP_PACKAGES+=(tzdata-legacy)
  REPOSITORY_PACKAGES=()
  REPOSITORY_SOURCES=()
  # add-apt-repository enables Ubuntu's universe and the PPA; Debian 13 no longer ships it.
  if [[ "$OS_ID" == ubuntu ]]; then
    BOOTSTRAP_PACKAGES=(software-properties-common "${BOOTSTRAP_PACKAGES[@]}")
    REPOSITORY_SOURCES=(universe)
  fi
  case "$PHP_SOURCE" in
    ppa) REPOSITORY_SOURCES+=(ppa:ondrej/php) ;;
    sury) REPOSITORY_SOURCES+=("$SURY_PHP_URI $SURY_CODENAME") ;;
  esac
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
    lighttpd
    lighttpd-mod-webdav
    python3-radicale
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
    "php${PHP_VERSION}-zip"
    "php${PHP_VERSION}-readline"
    "php${PHP_VERSION}-sqlite3"
    php-pear
    awstats
    libgeoip2-perl
  )
  [[ "$WEBALIZER_PACKAGED" -eq 1 ]] && PACKAGES+=(webalizer)
  # The vendor's keyring package keeps the pinned Sury key current once its signed source is trusted.
  # shortcut: the suite of Ubuntu 26.04 had no such package on 2026-12-27, and the key ends on 2028-02-04; ask for it there once it does.
  [[ "$OS_ID" == debian ]] && PACKAGES+=(debsuryorg-archive-keyring)
  [[ "$WITH_MARIADB" -eq 1 ]] && PACKAGES+=(mariadb-server)
  [[ "$WITH_MAIL" -eq 1 ]] && SERVICE_PACKAGES+=(postfix opendkim dovecot-core dovecot-imapd dovecot-pop3d dovecot-lmtpd dovecot-sieve dovecot-managesieved dovecot-fts-xapian)
  [[ "$WITH_DNS" -eq 1 ]] && SERVICE_PACKAGES+=(pdns-server pdns-backend-bind bind9-utils bind9-dnsutils)
  # Its scripts call update-inetd, which it does not ask for: a server with xinetd lacks it.
  [[ "$WITH_FTP" -eq 1 ]] && SERVICE_PACKAGES+=(pure-ftpd update-inetd)
  [[ "$WITH_MODSECURITY" -eq 1 ]] && PACKAGES+=(libnginx-mod-http-modsecurity)
else
  BOOTSTRAP_PACKAGES=(dnf-plugins-core acl policycoreutils-python-utils openssl zstd python3-dnf-plugin-post-transaction-actions logrotate)
  REPOSITORY_SOURCES=(crb)
  RADICALE_PACKAGE=python3-radicale3
  MODULE_STREAMS=()
  if [[ "$OS_MAJOR" == "8" ]]; then
    REPOSITORY_SOURCES=(powertools)
    RADICALE_PACKAGE=radicale3
    # Its default streams are years older: nginx 1.14, MariaDB 10.3, PostgreSQL 10, PHP 7.2.
    MODULE_STREAMS=(nginx:1.24 mariadb:10.11 postgresql:16 redis:6 php:8.2)
  fi
  EPEL_PACKAGES=(epel-release)
  if [[ "$OS_ID" == "centos" ]]; then
    EPEL_PACKAGES=("https://dl.fedoraproject.org/pub/epel/epel-release-latest-${OS_MAJOR}.noarch.rpm")
    [[ "$OS_MAJOR" -eq 9 ]] && EPEL_PACKAGES+=(https://dl.fedoraproject.org/pub/epel/epel-next-release-latest-9.noarch.rpm)
  fi
  REMI_RELEASE_PACKAGE="https://rpms.remirepo.net/enterprise/remi-release-${OS_MAJOR}.rpm"
  REPOSITORY_PACKAGES=("${EPEL_PACKAGES[@]}" "$REMI_RELEASE_PACKAGE")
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
    "php${PHP_COMPACT}-php-pgsql"
    "php${PHP_COMPACT}-php-pdo"
    "php${PHP_COMPACT}-php-gd"
    "php${PHP_COMPACT}-php-mbstring"
    "php${PHP_COMPACT}-php-xml"
    "php${PHP_COMPACT}-php-intl"
    "php${PHP_COMPACT}-php-bcmath"
    "php${PHP_COMPACT}-php-soap"
    "php${PHP_COMPACT}-php-process"
    "php${PHP_COMPACT}-php-pear"
    postgresql-server
    "$REDIS_PKG"
    openssh-server
    sudo
    nftables
    quota
    lighttpd
    lighttpd-mod_webdav
    "$RADICALE_PACKAGE"
  )
  # What the source builds need and no server comes with. A conversion installs it while the old panel still serves.
  BUILD_PACKAGES=(gd-devel libpng-devel zlib-devel make)
  PACKAGES+=(perl-GeoIP2)
  if [[ "$OS_MAJOR" -le 9 ]]; then
    PACKAGES+=(awstats)
  else
    PACKAGES+=(perl-interpreter perl-vars perl-Time-Local perl-Socket perl-Encode perl-PathTools perl-JSON-XS perl-Try-Tiny)
  fi
  [[ "$WITH_MARIADB" -eq 1 ]] && PACKAGES+=(mariadb-server)
  [[ "$WITH_MAIL" -eq 1 ]] && SERVICE_PACKAGES+=(postfix opendkim dovecot dovecot-pigeonhole)
  [[ "$WITH_MAIL" -eq 1 ]] && SERVICE_PACKAGES+=(dovecot-devel) && BUILD_PACKAGES+=(xapian-core-devel libicu-devel sqlite-devel gcc-c++ autoconf automake libtool)
  # The search index plugin is C++20, newer than the compiler of version 8.
  [[ "$WITH_MAIL" -eq 1 && "$OS_MAJOR" -eq 8 ]] && BUILD_PACKAGES+=(gcc-toolset-14-gcc-c++)
  [[ "$WITH_DNS" -eq 1 ]] && SERVICE_PACKAGES+=(pdns bind-utils)
  [[ "$WITH_FTP" -eq 1 ]] && SERVICE_PACKAGES+=(pure-ftpd)
  [[ "$WITH_MODSECURITY" -eq 1 ]] && PACKAGES+=(nginx-mod-modsecurity)
fi
PACKAGES+=("${SERVICE_PACKAGES[@]}")

if [[ "$OS_FAMILY" == "debian" ]]; then
  php_at_least 8.0 || PACKAGES+=("php${PHP_VERSION}-json")
  php_at_least 8.5 || PACKAGES+=("php${PHP_VERSION}-opcache")
else
  if ! php_at_least 7.0; then
    PACKAGES+=("php${PHP_COMPACT}-php-pecl-jsonc")
  elif ! php_at_least 8.0; then
    PACKAGES+=("php${PHP_COMPACT}-php-json")
  fi
  if php_at_least 7.2; then PACKAGES+=("php${PHP_COMPACT}-php-sodium"); else PACKAGES+=("php${PHP_COMPACT}-php-pecl-libsodium"); fi
  php_at_least 8.5 || PACKAGES+=("php${PHP_COMPACT}-php-opcache")
  if php_at_least 8.6; then PACKAGES+=("php${PHP_COMPACT}-php-zip"); else PACKAGES+=("php${PHP_COMPACT}-php-pecl-zip"); fi
fi

if [[ "$OS_FAMILY" == "rhel" && "$APACHE_MPM" == "itk" ]]; then
  PACKAGES+=(httpd-devel)
  BUILD_PACKAGES+=(libcap-devel redhat-rpm-config gcc)
fi
[[ "$OS_FAMILY" == "rhel" ]] && PACKAGES+=("${BUILD_PACKAGES[@]}")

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
CLI_API_COMMANDS=(xuapi xwhmapi)
SLICE_UNIT="/etc/systemd/system/xpanel.slice"
AGENT_UNIT="/etc/systemd/system/xpanel-agent.service"
API_UNIT="/etc/systemd/system/xpanel-api.service"
LIFECYCLE_UNIT="/etc/systemd/system/xpanel-lifecycle.service"
LIFECYCLE_SOCKET="/etc/systemd/system/xpanel-lifecycle.socket"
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

# A new server installs the security updates of its system each day. A server that is converted keeps its own habit
# until its administrator chooses, and a choice already saved stays.
choose_daily_security_updates() {
  local file=/var/lib/xpanel/state/server/repair-center.json
  if ((IN_PLACE_RUN)) || [[ -e "$file" ]]; then return 0; fi
  printf '%s\n' '{"check":true,"updates":true,"folders":false,"space":false}' \
    | runuser -u xpanel -- bash -c 'umask 0007; mkdir -p "${1%/*}" && cat > "$1"' _ "$file"
}

prepare_agent_state_directories() {
  local directory
  for directory in /var/lib/xpanel-agent /var/lib/xpanel-agent/host-operations /var/lib/xpanel-agent/operation-audit /var/lib/xpanel-agent/file-worker-incidents; do
    assert_root_owned_path "$(dirname -- "$directory")"
    if [[ -e "$directory" || -L "$directory" ]]; then
      assert_root_owned_path "$directory"
      [[ "$(stat -c %g -- "$directory")" == 0 ]] || die "Agent state directory has an unexpected group: $directory"
    fi
    install -d -o root -g root -m 0700 "$directory"
  done
}

assert_rust_runtime() {
  local binary
  for binary in \
    rust/bin/xpanel-api \
    rust/bin/xpanel-agent \
    rust/bin/xpanel-ctl \
    rust/bin/xpanel-lifecycle \
    rust/bin/xpanel-cli \
    rust/bin/xpanel-mcp \
    rust/bin/xpanel-account-files \
    rust/bin/xpanel-terminal-pty \
    rust/bin/xpanel-boxtrapper \
    rust/bin/xpanel-list-gate \
    rust/bin/xpanel-host-task \
    rust/bin/xpanel-bind-guard \
    rust/bin/xpanel-sendmail \
    rust/bin/xpanel-file-rules
  do
    assert_root_file "$INSTALL_SOURCE_ROOT/$binary"
    [[ -x "$INSTALL_SOURCE_ROOT/$binary" ]] || die "The compiled $binary executable is not executable."
  done
  assert_root_file "$INSTALL_SOURCE_ROOT/apps/ui/dist/index.html"
}

assert_kernel_preflight() {
  [[ -e /proc/net/if_inet6 ]] \
    || die "This kernel runs without IPv6 (usually ipv6.disable=1 on its command line), and xPanel's servers listen on IPv6 sockets too. Take that option away and restart. To run without IPv6 addresses, set net.ipv6.conf.all.disable_ipv6=1 in /etc/sysctl.d/ instead. Nothing was changed."
  if [[ ! -f /sys/fs/cgroup/cgroup.controllers ]]; then
    [[ "$OS_FAMILY" == rhel && "$OS_MAJOR" == "8" ]] \
      && die "Enterprise Linux 8 starts with cgroup v1 and xPanel needs v2. Run this command, wait for the restart, then start again: grubby --update-kernel=ALL --args=systemd.unified_cgroup_hierarchy=1 && grub2-mkconfig -o /etc/grub2.cfg && reboot"
    die "cgroup v2 unified hierarchy (/sys/fs/cgroup/cgroup.controllers) is required."
  fi
  local controllers controller
  controllers="$(< /sys/fs/cgroup/cgroup.controllers)"
  for controller in cpu memory io pids; do
    [[ " $controllers " == *" $controller "* ]] || die "Missing required cgroup v2 controller: $controller"
  done
}

record_install_phase() {
  local phase="$1" status="$2" detail="${3:-}"
  if [[ -d /var/lib/xpanel ]]; then
    local now
    now="$(date -u +%Y-%m-%dT%H:%M:%SZ)"
    printf '{"at":"%s","phase":"%s","status":"%s","osId":"%s","osVersionId":"%s","detail":"%s"}\n' \
      "$now" "$phase" "$status" "$OS_ID" "$OS_VERSION_ID" "${detail//\"/}" >> "${INSTALL_JOURNAL}.log"
    chmod 0640 "${INSTALL_JOURNAL}.log" || true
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
include-dir=/etc/powerdns/xpanel.d
EOF
  if [[ -s "$PDNS_DNSSEC_DB" ]]; then printf 'bind-dnssec-db=%s\n' "$PDNS_DNSSEC_DB"; fi
}

create_pdns_dnssec_db() {
  local scratch
  install -d -o pdns -g pdns -m 0750 "${PDNS_DNSSEC_DB%/*}"
  if [[ ! -e "$PDNS_DNSSEC_DB" && ! -L "$PDNS_DNSSEC_DB" ]]; then
    scratch="$(mktemp -d)"
    printf 'launch=\n' > "$scratch/pdns.conf"
    if ! pdnsutil --config-dir="$scratch" create-bind-db "$PDNS_DNSSEC_DB" > /dev/null 2>&1; then
      rm -f -- "$PDNS_DNSSEC_DB"
      echo "WARNING: PowerDNS cannot create its DNSSEC key store; DNSSEC stays unavailable." >&2
    fi
    rm -rf -- "$scratch"
  fi
  [[ ! -L "$PDNS_DNSSEC_DB" ]] || die "The DNSSEC key store is a symbolic link; preserved for review."
  if [[ -e "$PDNS_DNSSEC_DB" ]]; then chown pdns:pdns "$PDNS_DNSSEC_DB"; chmod 0640 "$PDNS_DNSSEC_DB"; fi
}

render_sury_php_sources() {
  printf 'Types: deb\nURIs: %s\nSuites: %s\nComponents: main\nSigned-By: %s\n' \
    "$SURY_PHP_URI" "$SURY_CODENAME" "$SURY_PHP_KEYRING"
}

# The file "$other" with its entry for Sury's PHP repository switched off; every other line stays.
# shortcut: a `.sources` entry that names further addresses goes off with them; split it here once one turns up.
render_without_sury_php() {
  if [[ "$other" != *.sources ]]; then
    sed -E "s|^[[:space:]]*deb(-src)?[[:space:]].*packages\.sury\.org/php/?[[:space:]]+${SURY_CODENAME}[[:space:]]|# &|" -- "$other"
    return
  fi
  awk -v suite="$SURY_CODENAME" '
    function write_entry(  i, j, count, words, line, field, php, wanted, enabled) {
      for (i = 1; i <= lines; i++) {
        line = entry[i]
        if (line ~ /^#/) continue
        if (line ~ /^[^ \t]/) { field = tolower(line); sub(/[ \t]*:.*/, "", field); sub(/^[^:]*:/, "", line) }
        if (field == "enabled") enabled = i
        count = split(line, words)
        for (j = 1; j <= count; j++) {
          if (field == "uris" && words[j] ~ /packages[.]sury[.]org\/php\/?$/) php = 1
          if (field == "suites" && words[j] == suite) wanted = 1
        }
      }
      if (php && wanted) entry[enabled ? enabled : ++lines] = "Enabled: no"
      for (i = 1; i <= lines; i++) print entry[i]
      lines = 0
    }
    /^[ \t]*$/ { write_entry(); print; next }
    { entry[++lines] = $0 }
    END { write_entry() }
  ' "$other"
}

# apt reads no source at all while two entries for one address name different keys, as another panel's
# own `php.list` does beside the file written here.
SWITCHED_SOURCES=()
switch_off_other_sury_php() {
  local other
  for other in "${SURY_PHP_SOURCES%.d/*}" "${SURY_PHP_SOURCES%/*}"/*.{list,sources}; do
    [[ -f "$other" && "$other" != "$SURY_PHP_SOURCES" && "$(render_without_sury_php)" != "$(cat -- "$other")" ]] || continue
    write_config "$other" render_without_sury_php
    SWITCHED_SOURCES+=("$other")
    echo "The entry for $SURY_PHP_URI in $other is switched off; the file as it was: $other.bak.$BACKUP_STAMP"
  done
}

# Runs a command that asks a server on the network, again where no answer came.
ask_again() {
  local try=1
  until "$@"; do
    ((try < PACKAGE_TRIES)) || return 1
    echo "$1 got no answer, asking again in 30 seconds." >&2
    try=$((try + 1))
    sleep 30
  done
}

# The keyring package is unpacked without running its scripts; only its key is installed, and only
# when it carries the pinned fingerprint. apt then installs the package itself from the signed source.
add_sury_php_source() {
  local scratch fingerprint
  scratch="$(mktemp -d)"
  install -d -m 0700 "$scratch/gnupg"
  if ! ask_again curl -fsSL --proto '=https' --tlsv1.2 --connect-timeout 20 --max-time 300 -o "$scratch/keyring.deb" "$SURY_PHP_KEYRING_PACKAGE_URL" \
    || ! dpkg-deb -x "$scratch/keyring.deb" "$scratch/root"; then
    rm -rf -- "$scratch"
    die "The Sury PHP keyring could not be downloaded or unpacked."
  fi
  # One line per primary key: a keyring with any key beside the pinned one is refused.
  fingerprint="$(gpg --batch --homedir "$scratch/gnupg" --show-keys --with-colons "$scratch/root$SURY_PHP_KEYRING" 2> /dev/null \
    | awk -F: '$1 == "pub" { primary = 1; next } $1 == "fpr" && primary { print $10; primary = 0 }')"
  if [[ "$fingerprint" != "$SURY_PHP_KEY_FINGERPRINT" ]]; then
    rm -rf -- "$scratch"
    die "The Sury PHP signing key does not carry the pinned fingerprint; the source was not added."
  fi
  install -o root -g root -m 0644 -- "$scratch/root$SURY_PHP_KEYRING" "$SURY_PHP_KEYRING"
  rm -rf -- "$scratch"
  switch_off_other_sury_php
  write_config "$SURY_PHP_SOURCES" render_sury_php_sources 0644 root
}

render_empty_named_catalog() {
  printf '# Generated by xPanel (pdns-backend-bind). Manual edits are overwritten.\n'
}

# Whether a settings file is as its package brought it.
package_file_untouched() {
  local file="$1" package expected
  if [[ "$OS_FAMILY" == debian ]]; then
    package="$(dpkg-query -S -- "$file" 2> /dev/null)" || return 1
    expected="$(dpkg-query -W -f='${Conffiles}\n' "${package%%:*}" | awk -v target="$file" '$1 == target { print $2 }')"
    [[ "$expected" =~ ^[a-f0-9]{32}$ && "$(md5sum -- "$file" | cut -d' ' -f1)" == "$expected" ]]
  else
    package="$(rpm -qf --qf '%{FILEDIGESTALGO}' -- "$file" 2> /dev/null)" || return 1
    expected="$(rpm -qf --qf '[%{FILENAMES} %{FILEDIGESTS}\n]' -- "$file" | awk -v target="$file" '$1 == target { print $2 }')"
    # 8 is SHA-256.
    [[ "$package" == 8 && "$expected" =~ ^[a-f0-9]{64}$ && "$(sha256sum -- "$file" | cut -d' ' -f1)" == "$expected" ]]
  fi
}

own_pdns_config() { [[ "$(head -n 1 -- "$1")" == '# Managed by xPanel fresh BIND installation v1.' ]]; }

# Whether the DNS files here are what a run of this installer left when it stopped: that run made /var/lib/xpanel, and
# every file is the package's as it came or the installer's own, with no zone. Its backups are never read.
stopped_install_dns() {
  local file
  [[ -d /var/lib/xpanel ]] || return 1
  while IFS= read -r -d '' file; do
    [[ -f "$file" && ! -L "$file" ]] || return 1
    if [[ "$file" == */named.conf.xpanel-zones ]]; then
      cmp -s -- "$file" <(render_empty_named_catalog) || return 1
    else
      [[ "$file" == */pdns.conf ]] && own_pdns_config "$file" || package_file_untouched "$file" || return 1
    fi
  done < <(find /etc/powerdns /etc/pdns ! -type d ! -name '*.bak.*' -print0 2> /dev/null)
}

provision_fresh_dns() {
  [[ "$FRESH_DNS" -eq 1 ]] || die "DNS backend migration is not admitted by this fresh installer."
  local directory=/etc/powerdns config=/etc/powerdns/pdns.conf
  if [[ "$OS_FAMILY" == rhel ]]; then directory=/etc/pdns; config=/etc/pdns/pdns.conf; fi
  assert_root_owned_path "$directory"
  [[ "$(id -u pdns)" != 0 ]] || die "PowerDNS requires its own unprivileged daemon identity."
  assert_root_file "$config"
  own_pdns_config "$config" || package_file_untouched "$config" || die "The PowerDNS configuration differs from the one its package brings; preserved for review."
  record_install_phase dns-vendor completed "$(sha256sum -- "$config" | cut -d' ' -f1)"
  install -d -o root -g root -m 0755 /etc/powerdns /etc/powerdns/xpanel.d /var/lib/powerdns /var/lib/powerdns/zones
  create_pdns_dnssec_db
  if selinuxenabled 2> /dev/null; then restorecon -R /var/lib/powerdns; fi
  write_config "$config" render_fresh_pdns 0644 root
  if [[ -e /etc/powerdns/named.conf.xpanel-zones || -L /etc/powerdns/named.conf.xpanel-zones ]]; then
    cmp -s /etc/powerdns/named.conf.xpanel-zones <(render_empty_named_catalog) || die "An unexpected DNS catalog appeared; preserved for review."
  fi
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
    [[ "$observed" == "$socket" || "$observed" == "/var$socket" ]] || die "MariaDB reported another socket; no administrator configuration was created."
    assert_root_owned_path /etc/xpanel
    (umask 0077; set -o noclobber; printf '[client]\nuser=root\nprotocol=SOCKET\nsocket=%s\n' "$socket" > "$admin")
    [[ "$(stat -c '%U:%G:%a:%h' -- "$admin")" == root:root:600:1 ]] || die "MariaDB administrator file protection could not be verified."
  fi
  # Older settings name the folder by its other path, /var/run.
  [[ "$observed" == "$socket" || "$observed" == "/var$socket" ]] || die "MariaDB reported another socket; the existing administrator configuration was preserved."
  [[ "$(mariadb --defaults-extra-file="$admin" --protocol=SOCKET --socket="$socket" --batch --skip-column-names --execute='SELECT 1' 2>/dev/null)" == 1 ]] || die "MariaDB local administrator health is unverified."
}

provision_credential() {
  local target="$1" content
  assert_root_owned_path "$(dirname -- "$target")"
  if [[ -e "$target" || -L "$target" ]]; then
    assert_root_file "$target"
    [[ "$(stat -c %g -- "$target")" == "$(getent group xpanel | cut -d: -f3)" ]] || die "Credential has an unexpected reader group: $target"
    [[ "$(stat -c %a -- "$target")" == "640" ]] || die "Credential must have mode 0640: $target"
    content="$(tr -d '\r\n' < "$target")"
    [[ "$content" =~ ^[a-f0-9]{64}$ ]] || die "Invalid shared credential format: $target"
    return
  fi
  (umask 0077; set -o noclobber; openssl rand -hex 32 > "$target")
  chown root:xpanel "$target"
  chmod 0640 "$target"
}

# Dovecot's settings as `render_dovecot_auth_conf` and `render_dovecot_mailbox_conf` in
# rust/crates/xpanel-os write them; the agent's first generation replaces these files.
render_dovecot_auth() {
  local cleartext="disable_plaintext_auth = yes" user="%Lu"
  if [[ "$DOVECOT_SYNTAX" == named ]]; then
    cleartext="auth_allow_cleartext = no"
    user="%{user | lower}"
  fi
  cat <<EOF
# managed by xPanel: disable the distribution PAM passdb
$cleartext
auth_mechanisms = plain login
auth_username_format = $user
auth_username_chars = abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ01234567890.-_@
EOF
}

render_dovecot_mailboxes() {
  local passwd="/etc/dovecot/xpanel/domains/%Ld.passwd" databases vsz_limit=0
  if [[ "$DOVECOT_SYNTAX" == named ]]; then
    passwd="/etc/dovecot/xpanel/domains/%{user | domain | lower}.passwd"
    vsz_limit=unlimited
    databases="passdb passwd-file {
  passwd_file_path = $passwd
  result_success = return-ok
}

userdb passwd-file {
  passwd_file_path = $passwd
}"
  else
    databases="passdb {
  driver = passwd-file
  args = username_format=%Lu $passwd
  result_success = return-ok
}

userdb {
  driver = passwd-file
  args = username_format=%Lu $passwd
}"
  fi
  cat <<EOF
# managed by xPanel: per-domain passwd-file, Postfix SASL, and LMTP delivery
first_valid_uid = 1000
last_valid_uid = 60000
first_valid_gid = 1000
last_valid_gid = 60000

$databases

service auth {
  unix_listener /var/spool/postfix/private/auth {
    mode = 0660
    user = postfix
    group = postfix
  }
}

service lmtp {
  vsz_limit = $vsz_limit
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
  local target="$1" renderer="$2" body_file tmp_out
  [[ ! -L "$target" ]] || die "Refusing to update symbolic link: $target"
  body_file="$(mktemp)"
  tmp_out="$(mktemp "$target.tmp.XXXXXXXX")"
  if ! "$renderer" > "$body_file"; then rm -f -- "$body_file" "$tmp_out"; die "Cannot render $target"; fi
  backup_config "$target"
  if [[ -e "$target" ]]; then assert_root_file "$target"; fi
  awk -v body_file="$body_file" '
    BEGIN {
      in_block = 0
      replaced = 0
      while ((getline line < body_file) > 0) {
        block = block (block ? "\n" : "") line
      }
      close(body_file)
    }
    /^# xpanel-managed-begin$/ {
      print "# xpanel-managed-begin"
      print block
      in_block = 1
      replaced = 1
      next
    }
    /^# xpanel-managed-end$/ {
      if (in_block) {
        print "# xpanel-managed-end"
        in_block = 0
        next
      }
    }
    !in_block { print }
    END {
      if (!replaced) {
        print "# xpanel-managed-begin"
        print block
        print "# xpanel-managed-end"
      }
    }
  ' "${target}" > "$tmp_out" 2>/dev/null || {
    {
      echo "# xpanel-managed-begin"
      cat "$body_file"
      echo "# xpanel-managed-end"
    } > "$tmp_out"
  }
  rm -f -- "$body_file"
  chown root:root "$tmp_out"
  chmod 0644 "$tmp_out"
  mv -fT -- "$tmp_out" "$target"
}

render_map_header() {
  printf '# managed by xPanel: %s\n' "$MAP_WHAT"
}

# The settings files of the servers xPanel runs too, each with the packages that lay it.
SERVER_SETTINGS='/etc/dovecot/dovecot.conf dovecot
/etc/pure-ftpd/pure-ftpd.conf pure-ftpd
/etc/pdns/pdns.conf pdns
/etc/postfix/main.cf postfix'
if [[ "$OS_FAMILY" == debian ]]; then
  SERVER_SETTINGS='/etc/dovecot/dovecot.conf dovecot-*
/etc/pure-ftpd/pure-ftpd.conf pure-ftpd pure-ftpd-common
/etc/powerdns/pdns.conf pdns-server pdns-backend-bind
/etc/mysql/conf.d mysql-common
/etc/mysql/mariadb.cnf mariadb-common mariadb-client mariadb-client-core
/etc/postfix/main.cf postfix'
fi

# The names of the installed ones among these packages.
installed_packages() {
  if [[ "$OS_FAMILY" == debian ]]; then
    dpkg-query -W -f='${db:Status-Abbrev} ${Package}\n' "$@" 2> /dev/null | awk '$1 ~ /^.i/ { print $2 }'
  else
    rpm -qa --qf '%{NAME}\n' "$@"
  fi
}

# A server converted in place keeps those packages, while the old panel's settings of them are in the
# quarantine: each package lays its own files back, as on a new install.
restore_server_settings() {
  local row file installed
  # A panel's mail plugin can have deleted the key of the default certificate. New packages of mail servers
  # start with that pair, and only its own package makes it, at its first install.
  if [[ "$OS_FAMILY" == debian && -x /usr/sbin/make-ssl-cert ]]; then
    /usr/sbin/make-ssl-cert generate-default-snakeoil --no-overwrite || die "The default certificate of this server cannot be made again."
  fi
  while read -r -a row <&3; do
    file="${row[0]}"
    [[ ! -e "$file" ]] || continue
    mapfile -t installed < <(installed_packages "${row[@]:1}")
    ((${#installed[@]})) || continue
    if [[ "$OS_FAMILY" != debian ]]; then
      # With keepcache the files of the next change stay. A newer version, which the install would bring, lays its own.
      dnf_with_fetched install -y --setopt=install_weak_deps=False --setopt=keepcache=True "${installed[@]}"
      [[ -e "$file" ]] || dnf_with_fetched reinstall -y --setopt=keepcache=True "${installed[@]}"
    elif [[ "$file" == /etc/postfix/main.cf ]]; then
      # Its scripts write main.cf; those of Ubuntu 22.04 stop where there is no master.cf.
      install -o root -g root -m 0644 /usr/share/postfix/master.cf.dist /etc/postfix/master.cf
      debconf-set-selections <<< 'postfix postfix/main_mailer_type select Internet Site'
      package_command dpkg-reconfigure --frontend=noninteractive postfix
    else
      # Dovecot's files are ucf's, which does not read dpkg's options.
      UCF_FORCE_CONFFMISS=1 apt_get install -y --no-install-recommends --reinstall \
        -o Dpkg::Options::=--force-confmiss -o Dpkg::Options::=--force-confold "${installed[@]}"
    fi
    [[ -e "$file" ]] || die "No package laid $file back."
  done 3<<< "$SERVER_SETTINGS"
  # Dovecot's package makes these links at its first install only.
  if [[ "$OS_FAMILY" == debian && -d /etc/dovecot && ! -e /etc/dovecot/private/dovecot.pem && ! -e /etc/dovecot/private/dovecot.key ]]; then
    install -d -o root -g root -m 0700 /etc/dovecot/private
    ln -s /etc/ssl/certs/ssl-cert-snakeoil.pem /etc/dovecot/private/dovecot.pem
    ln -s /etc/ssl/private/ssl-cert-snakeoil.key /etc/dovecot/private/dovecot.key
  fi
}

install_local_mail() {
  install -d -o root -g root -m 0755 /etc/dovecot/conf.d /etc/dovecot/xpanel /etc/postfix/xpanel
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
  # Where Postfix served before Dovecot came, the agent's blocks are there, and they say more than these.
  if [[ -z "$ADD_SERVICE" ]] || ! grep -qx '# xpanel-managed-begin' /etc/postfix/main.cf; then
    apply_managed_block /etc/postfix/main.cf render_main_block
  fi
  postconf -c /etc/postfix -e 'inet_interfaces=all'
  if [[ -z "$ADD_SERVICE" ]] || ! grep -qx '# xpanel-managed-begin' /etc/postfix/master.cf; then
    apply_managed_block /etc/postfix/master.cf render_master_block
  fi
  # Enterprise Linux names a signing key that no package makes, and OpenDKIM does not start without it. The panel names the keys of the domains.
  if [[ "$OS_FAMILY" == "rhel" && ! -e /etc/opendkim/keys/default.private ]]; then sed -i 's/^KeyFile/# &/' /etc/opendkim.conf; fi
  if systemctl is-active --quiet postfix; then systemctl reload postfix; fi
  if systemctl is-active --quiet dovecot; then systemctl reload dovecot; fi
}

render_runtime_env() {
  cat <<EOF
XPANEL_ENV=production
MALLOC_ARENA_MAX=2
XPANEL_AGENT_GID=$AGENT_GID
XPANEL_DB_PATH=/var/lib/xpanel/control.db
XPANEL_STATE_DIR=/var/lib/xpanel/state
XPANEL_AGENT_SOCKET=/run/xpanel/agent.sock
XPANEL_AGENT_TOKEN_FILE=/etc/xpanel/agent.token
EOF
}

# A server without a domain has its panel on its address.
is_ipv4() {
  local octet='(25[0-5]|2[0-4][0-9]|1[0-9][0-9]|[1-9]?[0-9])'
  [[ "$1" =~ ^($octet\.){3}$octet$ ]]
}

# The three public origins follow the management name (xpanel-ctl tls): <hostname> on 2083, 2087 and 2096. Only a dry run goes without --management-hostname; it shows them empty.
management_hostname() {
  local arg
  for arg in "${MANAGEMENT_TLS_ARGS[@]}"; do
    if [[ "$arg" == --management-hostname=* ]]; then printf '%s' "${arg#*=}"; return; fi
  done
}

# The last words of an install. $1 is the state of the panel's certificate: issued, refused or later.
closing_note() {
  local address="${DNS_ADDRESS:-<public address>}"
  ! is_ipv4 "$MANAGEMENT_NAME" || address="$MANAGEMENT_NAME"
  local apply="--management-hostname=$MANAGEMENT_NAME --management-address=$address --accept-acme-terms"
  echo "xPanel pure-Rust provisioning completed."
  if [[ "$1" == refused ]]; then
    apply="${MANAGEMENT_TLS_ARGS[*]}"
    echo "The panel is installed and running, but it has no certificate yet: the reason is above."
  fi
  if [[ "$1" != issued ]]; then
    local first="Give $MANAGEMENT_NAME an A record with this server's address and open port 80"
    ! is_ipv4 "$MANAGEMENT_NAME" || first="Open port 80"
    echo "Ports 2083, 2087 and 2096 answer once the panel has its certificate. $first, then run:"
    echo "  xpanel-ctl tls apply $apply"
  fi
  echo "Sign in at https://$MANAGEMENT_NAME:2087/login as root with the password in $ROOT_PASSWORD_FILE, then set a new one."
}

# A conversion ends long after its install step, and the in-place engine asks for these words then.
if [[ -n "$CLOSING_NOTE" ]]; then
  MANAGEMENT_NAME="$(management_hostname)"
  closing_note "$CLOSING_NOTE"
  exit 0
fi

render_api_env() {
  local host
  host="$(management_hostname)"
  if [[ -n "$host" ]]; then
    printf 'XPANEL_PANEL_PUBLIC_ORIGIN=https://%s:2083\nXPANEL_WHM_PUBLIC_ORIGIN=https://%s:2087\nXPANEL_MAIL_PUBLIC_ORIGIN=https://%s:2096\n' "$host" "$host" "$host"
  else
    printf 'XPANEL_PANEL_PUBLIC_ORIGIN=\nXPANEL_WHM_PUBLIC_ORIGIN=\nXPANEL_MAIL_PUBLIC_ORIGIN=\n'
  fi
  cat <<'EOF'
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
    printf 'd /run/xpanel/lifecycle-agent 0700 root root -\nd /run/xpanel/lifecycle-api 0700 xpanel xpanel -\nd /run/xpanel-lifecycle 0700 root root -\n'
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

# shellcheck source=scripts/el-source-builds.sh
source "$SCRIPT_DIR/el-source-builds.sh"

selinux_http_port() {
  semanage port -a -t http_port_t -p tcp "$1" 2> /dev/null || semanage port -m -t http_port_t -p tcp "$1" \
    || die "SELinux refused to label TCP port $1 for the management ingress."
}

# The runtime folder's name in the SELinux policy: Enterprise Linux 9 aliases /run to /var/run, 10 the other way round,
# and semanage refuses a rule under the aliased name.
selinux_runtime_root() {
  if grep -qE '^/var/run[[:space:]]+/run[[:space:]]*$' "$1"; then echo /run; else echo /var/run; fi
}

configure_mail_selinux() {
  semanage fcontext -a -t dkim_milter_data_t '/var/spool/postfix/opendkim(/.*)?' 2> /dev/null \
    || semanage fcontext -m -t dkim_milter_data_t '/var/spool/postfix/opendkim(/.*)?' || die "SELinux refused the OpenDKIM socket context."
  install -d -o opendkim -g postfix -m 0750 /var/spool/postfix/opendkim
  restorecon -R /var/spool/postfix/opendkim
  write_config /etc/xpanel/xpanel_opendkim.cil render_opendkim_selinux_module 0644
  semodule -i /etc/xpanel/xpanel_opendkim.cil || die "SELinux refused the OpenDKIM spool lookup rule."
}

configure_selinux() {
  local port runtime_dir runtime_root log_dir
  local -a log_skip=()
  local -a runtime_dirs=(xpanel-account-probe xpanel-webdisk xpanel-webdiskd xpanel-webdisk-state xpanel-caldav xpanel-app-proxy xpanel-apps xpanel-fpm)
  [[ "$OS_MAJOR" -ne 8 ]] || runtime_dirs+=(xpanel-unit-config)
  for port in 2078 2080 2083 2087 2096; do selinux_http_port "$port"; done
  setsebool -P httpd_can_network_connect 1 || die "SELinux refused httpd_can_network_connect."
  semanage fcontext -a -t httpd_log_t '/var/log/xpanel(/.*)?' 2> /dev/null \
    || semanage fcontext -m -t httpd_log_t '/var/log/xpanel(/.*)?' || die "SELinux refused the xPanel log context."
  # An account writes in its php-fpm folder: root walks nothing there, and it takes the type of its parent.
  for log_dir in /var/log/xpanel/accounts/*/php-fpm; do
    [[ ! -d "$log_dir" ]] || log_skip+=(-e "$log_dir")
  done
  restorecon -R "${log_skip[@]}" /var/log/xpanel
  bash "$INSTALL_SOURCE_ROOT/scripts/selinux-account-homes.sh" || die "SELinux refused the account home policy."
  runtime_root="$(selinux_runtime_root /etc/selinux/targeted/contexts/files/file_contexts.subs_dist)"
  for runtime_dir in "${runtime_dirs[@]}"; do
    semanage fcontext -a -t httpd_var_run_t "${runtime_root}/${runtime_dir}(/.*)?" 2> /dev/null \
      || semanage fcontext -m -t httpd_var_run_t "${runtime_root}/${runtime_dir}(/.*)?" || die "SELinux refused the ${runtime_dir} context."
  done
  # The agent's own file lists the accounts' folders too: a repeated install keeps it.
  [[ -e /etc/tmpfiles.d/xpanel-account-probe.conf ]] \
    || write_config /etc/tmpfiles.d/xpanel-account-probe.conf render_account_probe_tmpfiles 0644
  systemd-tmpfiles --create /etc/tmpfiles.d/xpanel-account-probe.conf || die "The account probe runtime directory could not be created."
  restorecon -R /run/xpanel-account-probe
  write_config /etc/xpanel/xpanel_account_probe.cil render_account_probe_selinux_module 0644
  semodule -i /etc/xpanel/xpanel_account_probe.cil || die "SELinux refused the account probe connection rule."
  write_config /etc/xpanel/xpanel_helper_pipes.cil render_helper_pipes_selinux_module 0644
  semodule -i /etc/xpanel/xpanel_helper_pipes.cil || die "SELinux refused the confined helper pipe rule."
  if [[ "$WITH_DNS" -eq 1 ]]; then
    semanage fcontext -a -e /var/lib/pdns /var/lib/powerdns 2> /dev/null \
      || semanage fcontext -m -e /var/lib/pdns /var/lib/powerdns || die "SELinux refused the PowerDNS zone directory equivalence."
    if [[ "$OS_MAJOR" -eq 8 ]]; then
      write_config /etc/xpanel/xpanel_pdns.cil render_pdns_selinux_module 0644
      semodule -i /etc/xpanel/xpanel_pdns.cil || die "SELinux refused the PowerDNS data rule."
      semanage fcontext -a -t xpanel_pdns_data_t '/var/lib/pdns(/.*)?' 2> /dev/null \
        || semanage fcontext -m -t xpanel_pdns_data_t '/var/lib/pdns(/.*)?' || die "SELinux refused the PowerDNS data context."
    fi
  fi
  if [[ "$WITH_MAIL" -eq 1 ]]; then configure_mail_selinux; fi
}

# The policy of version 8 has no type for the zones and keys of PowerDNS, which 9 and 10 call pdns_var_lib_t.
render_pdns_selinux_module() {
  printf '%s\n' '; Managed by xPanel: PowerDNS reads its zones and keeps its DNSSEC keys in /var/lib/powerdns.' \
    '(type xpanel_pdns_data_t)' '(roletype object_r xpanel_pdns_data_t)' '(typeattributeset file_type (xpanel_pdns_data_t))' \
    '(allow pdns_t xpanel_pdns_data_t (dir (getattr open read search write add_name remove_name lock ioctl)))' \
    '(allow pdns_t xpanel_pdns_data_t (file (create getattr setattr open read write append unlink rename lock ioctl map)))'
}

render_account_probe_tmpfiles() {
  printf '%s\n' '# Managed by xPanel: account provisioning probe sockets.' \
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
    '(typetransition unconfined_t user_home_dir_t dir "domains" httpd_sys_rw_content_t)'
}

# The agent runs its confined helpers with systemd-run --pipe, which hands the agent's pipes to systemd over the
# system bus. EL9 lets neither the bus nor systemd use a system service's pipes, so the start fails with
# "Connection reset by peer". Measured on AlmaLinux, Rocky and CentOS Stream 9 in Enforcing mode.
render_helper_pipes_selinux_module() {
  printf '%s\n' '; Managed by xPanel: systemd-run --pipe from the agent passes its pipes to the bus and to systemd.' \
    '(allow system_dbusd_t unconfined_service_t (fifo_file (read write getattr)))' \
    '(allow init_t unconfined_service_t (fifo_file (read write getattr)))'
}

render_opendkim_selinux_module() {
  printf '%s\n' '; Managed by xPanel: OpenDKIM reaches its milter socket in /var/spool/postfix/opendkim.' \
    '(allow dkim_milter_t postfix_spool_t (dir (search getattr)))'
}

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

# What did not arrive, from apt-get's errors: how many, why the first one, and their names. A package list goes by
# the address of its source.
missing_downloads() {
  awk '
    function add(name, why) {
      if (seen[name]++) return
      names = names (count++ ? ", " : "") name
      if (count == 1) reason = why
    }
    /^[EW]: Failed to fetch / {
      name = $5; why = $0; sub(/^[EW]: Failed to fetch [^ ]+ +/, "", why)
      if (name ~ /\/dists\//) { sub(/^[^:]*:\/+/, "", name); sub(/\/dists\/.*/, "", name) } else { sub(/.*\//, "", name); sub(/_.*/, "", name) }
      add(name, why)
    }
    /^E: The repository / {
      name = $4; why = $0; sub(/^[^:]*:\/+/, "", name); sub(/^E: The repository [^ ]+ [^ ]+ [^ ]+ /, "", why)
      add(name, why)
    }
    /^E: Release file for / {
      name = $5; why = $0; sub(/^[^:]*:\/+/, "", name); sub(/\/dists\/.*/, "", name); sub(/^E: Release file for [^ ]+ /, "", why); sub(/ *Updates for .*/, "", why)
      add(name, why)
    }
    END { if (count) print count " missing (" reason "): " names }' "$1"
}

# Runs a package command, again while another program holds a lock it needs. A server's own daily
# update holds them for minutes, a new server's right after its first start. apt-get waits for
# dpkg's lock by itself and says so (apt_get); on the package lists', the downloads' and debconf's
# lock it ends at once, and so does dpkg on its own.
# A package source can fail for minutes too: in one conversion 5 of 38 packages were missing when apt-get ended,
# and all of them came later. apt-get has changed nothing then and keeps what arrived, so it is asked for
# the rest again. A file the source does not have (404) was replaced by a newer one since the lists were read: they
# are read once more. Nothing comes by waiting from a source without a list or a signature, nor from one that was
# waited for already.
PACKAGE_TRIES=6
UNREAD_SOURCES=""
DOWNLOAD_SILENCE=300
# Cut off from the network, apt-get can wait for ever for a helper of its own that has given up. Where it only reads lists
# or downloads, it is ended once neither it nor a helper has read or written a byte for DOWNLOAD_SILENCE seconds.
end_silent_download() { # <the shell that runs apt-get> <the file of its errors>
  local pause apt now seen="" since=$SECONDS
  exec {pause}<> <(:)
  while ! read -rt 5 -u "$pause"; do
    apt="$(pgrep -P "$1" -x apt-get)" || continue
    now="$(for process in "$apt" $(pgrep -P "$apt"); do grep char "/proc/$process/io"; done)" || true
    if [[ "$now" != "$seen" ]]; then seen="$now" since=$SECONDS; fi
    ((SECONDS - since >= DOWNLOAD_SILENCE)) || continue
    echo "E: The download stood still, nothing arrived for $DOWNLOAD_SILENCE seconds." >> "$2"
    kill "$apt"
    read -rt 5 -u "$pause" || kill -KILL "$apt"
    return 0
  done
}
package_command() {
  local locks='/var/(lib/apt/lists|cache/apt/[^/]+|lib/dpkg)/lock|/var/cache/debconf/.* is locked|^dpkg: error: .* lock was locked by '
  local errors status held watch shell=$BASHPID missing="" tries=1 reread=0 deadline=$((SECONDS + 600))
  errors="$(mktemp)"
  while true; do
    status=0 held="" watch=""
    if [[ " $* " =~ apt-get\ .*\ (update|--download-only)\  ]]; then
      end_silent_download "$shell" "$errors" > /dev/null 2>&1 &
      watch=$!
    fi
    "$@" 2> "$errors" || status=$?
    # Another signal makes a watch that has only just started run this script's own EXIT trap.
    if [[ -n "$watch" ]]; then { kill -KILL "$watch" && wait "$watch"; } 2> /dev/null || true; fi
    ((status)) || break
    if ((tries < PACKAGE_TRIES)) && grep '^E: The download stood still' "$errors" >&2; then
      tries=$((tries + 1))
      continue
    fi
    if held="$(grep -m1 -E "$locks" "$errors")"; then
      # Many a dpkg gives the number of the process alone.
      if [[ "$held" =~ by\ another\ process\ with\ pid\ ([0-9]+)$ ]]; then
        held+=" ($(cat "/proc/${BASH_REMATCH[1]}/comm" 2> /dev/null || echo ended))"
      fi
      ((SECONDS < deadline)) || break
      echo "Waiting for another package job to end: $held" >&2
      sleep 5
      continue
    fi
    missing="$(missing_downloads "$errors")"
    if ((!reread)) && awk '/^E: Failed to fetch .*  404 / && !/\/dists\// { found = 1 } END { exit !found }' "$errors"; then
      echo "The package lists are older than their source, reading them again: $missing" >&2
      reread=1
      read_package_lists || true
      continue
    fi
    if [[ -z "$missing" || "$missing" == "$UNREAD_SOURCES" ]] || ((tries >= PACKAGE_TRIES)) \
      || ! awk '/^[EW]: Failed to fetch / && !/  404 / { found = 1 } END { exit !found }' "$errors"; then break; fi
    echo "Some packages did not arrive, asking again in 30 seconds: $missing" >&2
    tries=$((tries + 1))
    sleep 30
  done
  cat -- "$errors" >&2
  PACKAGES_MISSING="$missing" PACKAGES_LOCKED="$held"
  # The last line is all that the report of a conversion keeps.
  if ((status)) && [[ -n "$held" ]]; then
    echo "ERROR: another package job still holds its lock after 10 minutes. Run this again once it ended. $held" >&2
  elif ((status)) && [[ -n "$missing" ]]; then
    echo "ERROR: packages did not arrive after $tries of $PACKAGE_TRIES tries; run this again later, what arrived is kept. $missing" >&2
  elif ((status)) && [[ -n "$UNREAD_SOURCES" ]]; then
    echo "ERROR: $(sed -n 's/^E: //p' "$errors" | head -n 1) These package sources gave no list: $UNREAD_SOURCES" >&2
  fi
  rm -f -- "$errors"
  return "$status"
}

# The downloads of this installation have a folder of their own, so that they can go once everything is installed and
# whatever else the server keeps in apt's cache stays.
PACKAGE_DOWNLOADS=/var/cache/apt/xpanel-install
apt_get() {
  package_command apt-get -o DPkg::Lock::Timeout=600 -o Dir::Cache::archives="$PACKAGE_DOWNLOADS" "$@"
}

# Reads the package lists. Without the option apt-get ends well although a source gave nothing, and the packages of that
# source are unknown later without a reason. A source that stays away may be one that nothing here needs, as the dead one of
# an old panel: the others count, and an install that lacks a package names it.
read_package_lists() {
  local PACKAGE_TRIES=6
  if apt_get -o APT::Update::Error-Mode=any update -y; then
    UNREAD_SOURCES=""
  else
    [[ -n "$PACKAGES_MISSING" ]] || return 1
    UNREAD_SOURCES="$PACKAGES_MISSING"
    echo "Going on without the package sources that gave no list: $UNREAD_SOURCES" >&2
  fi
}

# A run cut off in a package change leaves apt refusing every other one until dpkg has ended it. The work of another
# program looks the same until it ends, and then nothing is left to do here. The daemons the package install keeps
# stopped stay so here too.
finish_package_change() {
  local held status=0
  [[ -n "$(dpkg --audit)" || -n "$(ls -A /var/lib/dpkg/updates)" ]] || return 0
  mapfile -t held < <(package_held_daemons)
  if ((${#held[@]})); then systemctl mask --runtime -- "${held[@]}"; fi
  package_command dpkg --force-confdef --force-confold --configure -a || status=$?
  if ((${#held[@]})); then systemctl unmask --runtime -- "${held[@]}"; fi
  ((status == 0)) || [[ -n "$PACKAGES_LOCKED" ]] || die "dpkg could not end a package change that was cut off."
  return "$status"
}

# A package held at its version stays at it: apt would refuse the whole install, or its download, for it.
leave_out_held_packages() {
  local held package
  mapfile -t held < <(dpkg-query -W -f='${db:Status-Abbrev} ${Package}\n' | awk '$1 == "hi" { print $2 }')
  for package in "${!PACKAGES[@]}"; do
    [[ " ${held[*]} " != *" ${PACKAGES[package]} "* ]] || unset "PACKAGES[package]"
  done
  for package in "${!SITES_PHP[@]}"; do
    [[ " ${held[*]} " != *" ${SITES_PHP[package]} "* ]] || unset "SITES_PHP[package]"
  done
}

# The packages of the install that no package list names.
unknown_packages() {
  comm -23 <(printf '%s\n' "${PACKAGES[@]}" | sort -u) <(apt-cache madison -- "${PACKAGES[@]}" | awk '{ print $1 }' | sort -u)
}

# Of the packages of the PHP versions the sites run on, those a package source has and that go together: two builds of one
# extension may exclude each other, and apt would refuse all of them for it. The options are apt's, before its command.
offered_sites_php() {
  local offered=() fitting=() name
  ((${#SITES_PHP[@]})) || return 0
  mapfile -t offered < <(apt-cache "$@" madison -- "${SITES_PHP[@]}" | awk '{ print $1 }' | sort -u)
  if ! apt_get "$@" -s install --no-install-recommends "${offered[@]}" > /dev/null; then
    for name in "${offered[@]}"; do
      if apt_get "$@" -s install --no-install-recommends "${fitting[@]}" "$name" > /dev/null; then
        fitting+=("$name")
      else
        echo "The package $name cannot be installed beside the others of the sites' PHP versions and is left out." >&2
      fi
    done
    offered=("${fitting[@]}")
  fi
  ((${#offered[@]} == 0)) || printf '%s\n' "${offered[@]}"
}

# The options that have a package command see the server as it will be when the old panel is gone: without its packages, and
# without the package sources that go with it, whose versions the install would not find again. Nothing is changed for it.
AFTER_REMOVAL=()
see_after_removal() {
  local folder="$1" records name gone=()
  if [[ "$OS_FAMILY" == rhel ]]; then
    records="$(rpm --eval '%{_dbpath}')"
    mkdir -p -- "$folder$records" "$folder/etc/dnf" "$folder/sources"
    cp -a -- "$records/." "$folder$records/"
    [[ ! -d /etc/dnf/modules.d ]] || cp -a -- /etc/dnf/modules.d "$folder/etc/dnf/"
    cp -a -- /etc/yum.repos.d/. "$folder/sources/"
    for name in "${PACKAGES_GONE[@]}"; do
      if rpm -q --quiet -- "$name"; then gone+=("$name"); fi
    done
    ((${#gone[@]} == 0)) || rpm --root "$folder" --dbpath "$records" -e --justdb --nodeps --noscripts --notriggers --allmatches -- "${gone[@]}"
    AFTER_REMOVAL=(--installroot="$folder" --releasever=/ --setopt=reposdir="$folder/sources" --setopt=varsdir=/etc/dnf/vars
      --setopt=cachedir=/var/cache/dnf)
  else
    mkdir -p -- "$folder/sources"
    cp -a -- /etc/apt/sources.list.d/. "$folder/sources/"
    cp -- /var/lib/dpkg/status "$folder/status"
    AFTER_REMOVAL=(-o Dir::State::status="$folder/status" -o Dir::Etc::sourceparts="$folder/sources"
      -o Dir::Cache::pkgcache= -o Dir::Cache::srcpkgcache=)
  fi
  for name in "${SOURCES_GONE[@]}"; do rm -f -- "$folder/sources/${name##*/}"; done
  if [[ "$OS_FAMILY" == debian ]]; then project_apt_removal "$folder"; fi
}

# apt can keep a mail client by installing another MTA when Exim leaves. Resolve the real removal
# against the remaining sources and include those replacements in the installer's private package view.
project_apt_removal() {
  local folder=$1 plan expected taken arch file planned providers name
  local -a remove=(-y -q --allow-change-held-packages remove "${PACKAGES_REMOVE[@]}")
  apt_get "${AFTER_REMOVAL[@]}" check
  if (( ! ${#PACKAGES_REMOVE[@]} )); then
    (( ! ${#PACKAGES_GONE[@]} )) || die "No direct removal targets were supplied for the saved package plan."
    return 0
  fi
  for name in "${PACKAGES_REMOVE[@]}" "${PACKAGES_GONE[@]}"; do
    [[ "$name" =~ ^[a-z0-9][a-z0-9+.-]+$ ]] || die "Invalid package name in the removal plan."
  done
  plan="$(apt_get "${AFTER_REMOVAL[@]}" -s "${remove[@]}")"
  expected="$(printf '%s\n' "${PACKAGES_GONE[@]}" | sort -u)"
  taken="$(awk '$1 == "Remv" { print $2 }' <<< "$plan" | sort -u)"
  [[ "$taken" == "$expected" ]] || die "The packages apt would remove differ from the snapshot. Plan the conversion again."
  # A removal may install a new provider but must not upgrade packages outside the snapshot.
  planned="$(awk '$1 == "Inst" { if ($3 !~ /^\(/ || $2 ~ /:/) exit 1; print $2, substr($3, 2) }' <<< "$plan" | sort)" \
    || die "The removal would change an existing or foreign package outside the snapshot."
  download_debs "${remove[@]}"
  arch="$(dpkg --print-architecture)"
  : > "$folder/providers"
  for file in "${CHECKED_DEBS[@]}"; do
    dpkg-deb --field "$file" >> "$folder/providers"
    printf 'Status: install ok installed\n\n' >> "$folder/providers"
  done
  providers="$(awk -v arch="$arch" '
    /^Package: / { name = $2 }
    /^Version: / { version = $2 }
    /^Architecture: / && $2 != arch && $2 != "all" { exit 1 }
    /^Status: / { print name, version }' "$folder/providers" | sort)" \
    || die "The removal selected a replacement package for a foreign architecture."
  [[ "$providers" == "$planned" ]] || die "The downloaded replacement packages differ from the apt removal plan."
  # A snapshot names native packages. Keep foreign instances of the same name intact.
  awk -v gone="${PACKAGES_GONE[*]}" -v arch="$arch" '
    BEGIN { RS = ""; FS = "\n"; ORS = "\n\n"; split(gone, names, " "); for (n in names) left[names[n]] }
    {
      name = cpu = ""
      for (i = 1; i <= NF; i++) {
        if ($i ~ /^Package: /) name = substr($i, 10)
        if ($i ~ /^Architecture: /) cpu = substr($i, 15)
      }
      if (!(name in left) || (cpu != arch && cpu != "all")) print
    }' "$folder/status" > "$folder/projected"
  cat "$folder/providers" >> "$folder/projected"
  mv -- "$folder/projected" "$folder/status"
  apt_get "${AFTER_REMOVAL[@]}" check
}

# Verify the same transaction that populated the cache. apt reuses a file of the right size even
# when its contents have been corrupted. Keep only the checked archives of this request.
CHECKED_DEBS=()
download_debs() {
  local empty listed file sum spoiled
  empty="$(mktemp -d "$after/archives.XXXXXXXX")"
  mkdir -- "$empty/partial"
  for _ in 1 2; do
    spoiled=0
    CHECKED_DEBS=()
    apt_get "${AFTER_REMOVAL[@]}" --download-only "$@"
    # Without the option apt-get names an older kind of sum, and none where a source has no such kind.
    listed="$(apt_get "${AFTER_REMOVAL[@]}" --print-uris -o Acquire::ForceHash=SHA256 -o Dir::Cache::archives="$empty" "$@")"
    while read -r _ file _ sum; do
      [[ "$file" != */* && "$file" == *.deb && "$sum" =~ ^SHA256:[[:xdigit:]]{64}$ ]] || die "Invalid package archive or checksum from apt."
      if [[ "$(sha256sum < "$PACKAGE_DOWNLOADS/$file")" == "${sum#SHA256:}  -" ]]; then
        CHECKED_DEBS+=("$PACKAGE_DOWNLOADS/$file")
        continue
      fi
      echo "The package file $file is spoiled, downloading it again." >&2
      rm -f -- "$PACKAGE_DOWNLOADS/$file"
      spoiled=1
    done < <(grep "^'" <<< "$listed")
    ((spoiled)) || break
  done
  rm -rf -- "$empty"
  ((!spoiled)) || die "A package arrived spoiled twice. Look at the disk below /var/cache/apt before the old panel stops."
}

# The files of the packages that will lay the settings of their server back once the old panel took its own along
# (restore_server_settings). The version that is installed comes, or a newer one that replaces it.
fetch_server_settings() {
  local row name installed path gone from ahead
  while read -r -a row <&3; do
    gone=0
    for path in "${PATHS_GONE[@]}"; do
      if [[ "${row[0]}" == "$path" || "${row[0]}" == "$path"/* ]]; then gone=1; fi
    done
    # On Debian and Ubuntu Postfix's own scripts write that file, from what is installed.
    [[ -e "${row[0]}" && "$gone" -eq 0 ]] || [[ "$OS_FAMILY" == debian && "${row[0]}" == /etc/postfix/* ]] && continue
    mapfile -t installed < <(comm -23 <(installed_packages "${row[@]:1}" | sort -u) <(printf '%s\n' "${PACKAGES_GONE[@]}" | sort -u))
    ((${#installed[@]})) || continue
    if [[ "$OS_FAMILY" == debian ]]; then
      download_debs install -y --no-install-recommends --reinstall "${installed[@]}"
      from="$(apt_get "${AFTER_REMOVAL[@]}" install -y --no-install-recommends --reinstall -s "${installed[@]}")"
    fi
    for name in "${installed[@]}"; do
      if [[ "$OS_FAMILY" == debian ]]; then
        grep -qE "^Inst $name " <<< "$from" && continue
      else
        ahead=("${AFTER_REMOVAL[@]}" --disableexcludes=all --setopt=install_weak_deps=False --setopt=keepcache=True --downloadonly "$name")
        [[ -n "$(dnf_command -q repoquery "${AFTER_REMOVAL[@]}" --disableexcludes=all --upgrades "$name")" ]] && dnf_command install -y "${ahead[@]}" && continue
        dnf_command reinstall -y "${ahead[@]}" && continue
      fi
      die "No package source has $name in the version installed here or a newer one, so ${row[0]} could not be laid back after the old panel's own went. Update the package, then start again."
    done
  done 3<<< "$SERVER_SETTINGS"
}

# The tools of the install and the package sources of Debian and Ubuntu, with their lists read.
add_package_sources() {
  local repository
  read_package_lists
  apt_get install -y --no-install-recommends "${BOOTSTRAP_PACKAGES[@]}"
  for repository in "${REPOSITORY_SOURCES[@]}"; do
    case "$repository" in
      "$SURY_PHP_URI "*) add_sury_php_source ;;
      *) ask_again add-apt-repository -y -n "$repository" || die "The package source $repository could not be added: its server gave no answer." ;;
    esac
  done
  read_package_lists
}

add_dnf_sources() {
  local repository stream stream_options=()
  dnf_command install -y --setopt=install_weak_deps=False "${BOOTSTRAP_PACKAGES[@]}"
  for repository in "${REPOSITORY_SOURCES[@]}"; do
    dnf_command config-manager --set-enabled "$repository"
  done
  dnf_command install -y "${EPEL_PACKAGES[@]}"
  dnf_command install -y "$REMI_RELEASE_PACKAGE"
  if ((${#MODULE_STREAMS[@]})); then
    stream_options=()
    if ((IN_PLACE_RUN)); then
      # The old panel enabled streams of its own. A database server keeps its stream: a newer one changes
      # its data for good.
      for stream in "${!MODULE_STREAMS[@]}"; do
        case "${MODULE_STREAMS[stream]}" in
          mariadb:* | postgresql:*)
            if rpm -q --quiet --whatprovides "${MODULE_STREAMS[stream]%%:*}-server"; then unset "MODULE_STREAMS[stream]"; fi
            ;;
        esac
      done
      stream_options=(--setopt=module_stream_switch=True)
    fi
    dnf_command module enable -y "${stream_options[@]}" "${MODULE_STREAMS[@]}" || die "Enterprise Linux 8 could not switch to the module streams xPanel needs: ${MODULE_STREAMS[*]}."
  fi
}

# dnf waits for another dnf too, but then runs the transaction it worked out before that one changed the
# packages, and rpm refuses it. So it starts only when no other runs, as a new server's own first update.
# What a source did not give is asked for again, as with apt-get, and one that gives no list is left out: nothing here may need it.
DNF_LEFT_OUT=()
dnf_command() {
  local deadline=$((SECONDS + 600)) said=0 errors status tries=1 away reason
  while pgrep -x 'dnf|dnf-3|dnf-automatic|yum' > /dev/null; do
    if ((SECONDS >= deadline)); then
      echo "ERROR: another package job still runs after 10 minutes. Run this again once it ended." >&2
      return 1
    fi
    ((said)) || echo "Waiting for another package job to end: dnf" >&2
    said=1
    sleep 5
  done
  errors="$(mktemp)"
  while true; do
    status=0
    dnf "${DNF_LEFT_OUT[@]}" "$@" 2> "$errors" || status=$?
    ((status)) || break
    reason="$(grep -m1 -oE 'Curl error \([0-9]+\): .*|Status code: [0-9]+ .*|All mirrors were( already)? tried.*|Cannot prepare internal mirrorlist.*' "$errors")" || break
    away="$(sed -n "s/^Error: Failed to download metadata for repo '\([^']*\)'.*/\1/p" "$errors" | head -n 1)"
    if ((tries < PACKAGE_TRIES && (tries < 6 || ! ${#away}))); then
      echo "Some packages did not arrive, asking again in 30 seconds: $reason" >&2
      tries=$((tries + 1))
      sleep 30
      continue
    fi
    [[ -n "$away" && " ${DNF_LEFT_OUT[*]} " != *"=$away.skip_if_unavailable="* ]] || break
    echo "Going on without the package source $away, which gave no list: $reason" >&2
    DNF_LEFT_OUT+=("--setopt=$away.skip_if_unavailable=1")
    UNREAD_SOURCES+="${UNREAD_SOURCES:+, }$away ($reason)"
    tries=1
  done
  cat -- "$errors" >&2
  if ((status)) && [[ -n "$reason" ]]; then
    echo "ERROR: packages did not arrive after $tries of $PACKAGE_TRIES tries; run this again later. $reason" >&2
  elif ((status)) && [[ -n "$UNREAD_SOURCES" ]]; then
    echo "ERROR: $(sed -n 's/^Error: //p' "$errors" | head -n 1) These package sources gave no list: $UNREAD_SOURCES" >&2
  fi
  rm -f -- "$errors"
  return "$status"
}

# What was fetched ahead needs no network, and dnf's cache holds no list of a source that gave none. Whatever that lacks
# comes the usual way, from the sources that answer: the sites stand still by now, so nothing is waited for long.
dnf_with_fetched() {
  if ((PACKAGES_FETCHED)); then
    local PACKAGE_TRIES=3 answering='--setopt=*.skip_if_unavailable=1'
    dnf_command -C "$answering" "$@" || dnf_command "$answering" "$@"
  else
    dnf_command "$@"
  fi
}

# A settings file that lies where a new package has one stays: dpkg would ask, and nobody answers. One that is missing
# is laid down: dpkg, and ucf for PHP's, take it for deleted where a removed package of the old panel had it too.
install_debs() {
  UCF_FORCE_CONFFMISS=1 apt_get install -y --no-install-recommends -o Dpkg::Options::=--force-confdef -o Dpkg::Options::=--force-confold -o Dpkg::Options::=--force-confmiss "$@"
}

# The apache2 and lighttpd packages start their daemon on port 80 as they install, where nginx, installed
# in the same run, already listens: the daemon fails and stays failed. Each one that is not running is kept
# masked through the package install, so it stays stopped until the agent writes its configuration. One
# that runs (a resumed install) is left free, so that a package upgrade restarts it. The server-wide Redis is
# held the same way: accounts run their own from its program.
package_held_daemons() {
  local unit
  for unit in apache2.service lighttpd.service redis-server.service; do
    systemctl is-active --quiet -- "$unit" || printf '%s\n' "$unit"
  done
}

OS_FILE_SOURCE=""
render_os_file() { cat -- "$OS_FILE_SOURCE"; }

# One systemd step of the OS profile. A failed state is cleared only where a unit failed: systemctl
# refuses reset-failed on a unit that is not loaded, as one kept masked through the package install.
os_systemd_step() {
  if [[ "$1" == reset-failed ]] && ! systemctl is-failed --quiet -- "$2"; then return 0; fi
  systemctl "$1" -- "$2"
}

# The agent writes its SSH settings to /etc/ssh/sshd_config.d, which Enterprise Linux 8 does not read by itself.
include_sshd_drop_ins() {
  local config=/etc/ssh/sshd_config
  grep -qiE '^[[:space:]]*Include[[:space:]]+"?/etc/ssh/sshd_config\.d/\*\.conf' "$config" && return
  install -d -o root -g root -m 0700 /etc/ssh/sshd_config.d
  write_config "$config" render_sshd_config 0600
  sshd -t || die "sshd does not accept $config with the drop-in folder; the earlier file is beside it."
}

render_sshd_config() {
  printf '# Added by the xPanel installer: the first value of a setting wins, so the drop-ins come first.\nInclude /etc/ssh/sshd_config.d/*.conf\n\n'
  cat /etc/ssh/sshd_config
}

apply_os_configuration() {
  local handover kind first second third fourth
  local -a argv flag_args=()
  # xpanel-ctl writes only below root-owned parents without group or world write, so not below /tmp.
  handover="$(mktemp -d /run/xpanel-os-config.XXXXXXXX)"
  mkdir -- "$handover/files"
  [[ "$WITH_MAIL" -eq 1 ]] && flag_args+=(--with-mail)
  [[ "$WITH_DNS" -eq 1 ]] && flag_args+=(--with-dns)
  [[ "$WITH_FTP" -eq 1 ]] && flag_args+=(--with-ftp)
  [[ "$WITH_MARIADB" -eq 1 ]] && flag_args+=(--with-mariadb)
  [[ "$WITH_MODSECURITY" -eq 1 ]] && flag_args+=(--with-modsecurity)
  if ! "$CTL_BIN" install --os-config="$handover/files" --os-release="$OS_RELEASE_FILE" \
      --apache-mpm="$APACHE_MPM" --php="$PHP_VERSION" "${flag_args[@]}" > "$handover/steps"; then
    rm -rf -- "$handover"
    die "The OS profile configuration could not be rendered."
  fi
  local step
  local -a steps
  # Read the steps first: a loop fed from the file would hand it as stdin to every program it starts.
  mapfile -t steps < "$handover/steps"
  for step in "${steps[@]}"; do
    IFS=$'\t' read -r kind first second third fourth <<< "$step"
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
      systemd) os_systemd_step "$first" "$second" ;;
      *) die "Unknown OS profile step: $kind" ;;
    esac
  done
  rm -rf -- "$handover"
  local apachectl=apache2ctl modules
  [[ "$OS_FAMILY" == "rhel" ]] && apachectl=httpd
  local checked
  checked="$("$apachectl" -t 2>&1)" || die "Apache rejected its managed base configuration: $(grep -v -m2 '^\s*$' <<< "$checked" | tr '\n' ' ' | cut -c1-400)"
  if [[ "$APACHE_MPM" == "itk" ]]; then
    modules="$("$apachectl" -M 2> /dev/null)" || die "Apache could not list its modules."
    [[ "$modules" == *" mpm_itk_module "* ]] || die "Apache did not load mpm-itk."
  fi
}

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
    assert_root_file "$module_index" || return 1
    printf '%s\n' "$release"
    count=$((count + 1))
  done
  [[ "$count" -gt 0 ]] || { die "No supported bootable kernel was observed; quota safety cannot be established."; return 1; }
}

# Ubuntu 22.04 and 24.04 keep quota_v2 and quota_tree in linux-modules-extra; Ubuntu 26.04 and
# Debian ship them with every kernel, so there the bootable kernels are only checked.
ensure_kernel_quota_format() {
  local packages=() release meta candidate inventory status
  inventory="$(bootable_kernel_releases)" || return 1
  if [[ "$QUOTA_EXTRA_MODULES" -eq 1 ]]; then
    while read -r release; do
      status=''
      if status="$(dpkg-query -W -f='${db:Status-Abbrev}' "linux-modules-extra-$release" 2>/dev/null)"; then
        [[ "$status" =~ ^[uihrp][ncHUFWti][[:space:]R]$ ]] || die "Invalid kernel module package state."
      else
        [[ $? -eq 1 && -z "$status" ]] || die "The existing kernel module package state could not be observed."
      fi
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
      [[ -n "$KERNEL_SNAPSHOT" ]] || die "Kernel $release has no matching modules in current APT indexes."
      assert_root_file "$SCRIPT_DIR/install-kernel-quotas.sh"
      # shellcheck source=scripts/install-kernel-quotas.sh
      source "$SCRIPT_DIR/install-kernel-quotas.sh"
      install_kernel_quota_snapshot_package "$release"
    done <<< "$inventory"
    while read -r meta; do
      packages+=("${meta/linux-image-virtual/linux-image-extra-virtual}")
    done < <(dpkg-query -W -f='${db:Status-Abbrev} ${Package}\n' 'linux-image-virtual*' 2>/dev/null | awk '$1 == "ii" { print $2 }')
    # The package that brings these modules with each new kernel wants the firmware of real devices too: 625 MB that this
    # server ran without. An empty package stands for it on Ubuntu 24.04. Ubuntu 22.04 has none, so there the firmware
    # comes: without that package the next kernel would start with no quota format, and /home would not mount.
    if [[ "${packages[*]}" == *linux-image-extra-virtual* && "$(dpkg-query -W -f='${db:Status-Abbrev}' linux-firmware 2> /dev/null)" != ii* ]]; then
      candidate="$(LC_ALL=C apt-cache policy linux-firmware-minimal | awk '/^[[:space:]]*Candidate:/ { print $2 }')"
      if [[ -n "$candidate" && "$candidate" != '(none)' ]]; then packages+=(linux-firmware-minimal); fi
    fi
    if ((${#packages[@]})); then apt_get install -y --no-install-recommends "${packages[@]}"; fi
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

install_rust_binary() {
  local src="$1" target="$2" digest
  assert_root_file "$src"
  digest="$(sha256sum -- "$src" | cut -d' ' -f1)"
  install -o root -g root -m 0755 -- "$src" "$target.new"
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

render_managed_unit() {
  local unit="$1"
  if resolve_ctl_bin; then
    "$CTL_BIN" install --render-unit="$unit" --program-root="$PROGRAM_ROOT"
  else
    echo "# Planned pure-Rust unit: $unit (programRoot=$PROGRAM_ROOT)"
  fi
}

render_xpanel_slice() { render_managed_unit xpanel.slice; }
render_agent_service() { render_managed_unit xpanel-agent.service; }
render_api_service() { render_managed_unit xpanel-api.service; }
render_lifecycle_service() { render_managed_unit xpanel-lifecycle.service; }
render_lifecycle_socket() { render_managed_unit xpanel-lifecycle.socket; }

if [[ -n "$EL_SOURCE_BUILD" ]]; then
  [[ "$OS_FAMILY" == "rhel" && "$(id -u)" -eq 0 ]] || die "Source builds run as root on EL only."
  case "$EL_SOURCE_BUILD" in
    webalizer) install_el_webalizer; record_el_source_build webalizer ;;
    awstats) install_el_awstats; record_el_source_build awstats ;;
    fts-xapian) install_el_fts_xapian; record_el_source_build fts-xapian dovecot ;;
    *) die "Unknown source build: $EL_SOURCE_BUILD" ;;
  esac
  exit 0
fi

# The package job of an upgrade: a server that an earlier release installed without this repository gets it.
# A source apt cannot read would stop every later package change, so it goes again.
if [[ "$ADD_PHP_REPOSITORY" -eq 1 ]]; then
  [[ "$PHP_SOURCE" == sury && "$(id -u)" -eq 0 ]] || die "The PHP repository is added as root, on Debian and Ubuntu 26.04 only."
  add_sury_php_source
  if ! apt_get update; then
    rm -f -- "$SURY_PHP_SOURCES"
    for other in "${SWITCHED_SOURCES[@]}" "$SURY_PHP_SOURCES"; do
      if [[ -f "$other.bak.$BACKUP_STAMP" ]]; then mv -fT -- "$other.bak.$BACKUP_STAMP" "$other"; fi
    done
    apt_get update || true
    die "The PHP repository could not be read; it was removed again."
  fi
  exit 0
fi

# A service this server was installed without: its packages and what a new install writes for it. The agent, which starts
# this, applies the saved configuration afterwards. ufw and firewalld keep shut what they do not know.
if [[ -n "$ADD_SERVICE" ]]; then
  [[ "$(id -u)" -eq 0 ]] || die "A service is added as root only."
  PACKAGES=("${SERVICE_PACKAGES[@]}")
  if [[ "$OS_FAMILY" == debian ]]; then
    export DEBIAN_FRONTEND=noninteractive
    export NEEDRESTART_MODE=l
    finish_package_change
    read_package_lists
    leave_out_held_packages
    install_debs "${PACKAGES[@]}"
  else
    dnf_command install -y --setopt=install_weak_deps=False "${PACKAGES[@]}"
  fi
  if [[ "$ADD_SERVICE" == mail ]]; then
    if [[ "$OS_FAMILY" == rhel ]]; then
      optional_el_source_build fts-xapian "the mail search index" dovecot
      if selinuxenabled 2> /dev/null; then configure_mail_selinux; fi
    fi
    install_local_mail
    open_ports=(25 465 587 993 995)
  else
    open_ports=(21 30000:35000)
  fi
  if command -v ufw > /dev/null && ufw status | grep -q '^Status: active'; then
    for port in "${open_ports[@]}"; do ufw allow "$port/tcp"; done
  fi
  if systemctl is-active --quiet firewalld.service; then
    for port in "${open_ports[@]}"; do firewall-cmd -q --permanent --add-port="${port/:/-}/tcp"; done
    firewall-cmd -q --reload
  fi
  exit 0
fi

# The package job of a conversion, while the old panel still serves its sites. For a panel that built its own servers, what
# has no file, port or socket of it is installed: the package sources, the kernel's quota modules, the default PHP version
# and the PHP of the sites, as far as the sources have it, and on Enterprise Linux what the source builds need; PHP 5.4,
# which no source has, is built. Every other package, and for the other panels all of them, is only downloaded. A
# package that cannot come or be installed is found here, where nothing stands still for it.
if [[ "$PACKAGE_JOB" -eq 1 ]]; then
  [[ "$(id -u)" -eq 0 ]] || die "Packages come ahead of a conversion as root only."
  # The sites still answer, so a source that is away for longer costs nobody anything.
  PACKAGE_TRIES=40
  rm -rf -- /var/lib/xpanel-inplace/after.*
  after="$(mktemp -d /var/lib/xpanel-inplace/after.XXXXXXXX)"
  trap 'rm -rf -- "$after"' EXIT
  if [[ "$OS_FAMILY" == rhel ]]; then
    ensure_kernel_quota_format
    add_dnf_sources
    if ((INSTALL_AHEAD)); then
      mapfile -t default_php < <(printf '%s\n' "${PACKAGES[@]}" | grep "^php$PHP_COMPACT-php-")
      # The old panel may keep the system's packages of PHP and of its own servers out of every install. A name no source
      # has, and one of two builds that exclude each other, is left out here.
      dnf_command install -y --disableexcludes=all --setopt=install_weak_deps=False --skip-broken "${BUILD_PACKAGES[@]}" "${default_php[@]}" "${SITES_PHP[@]}"
    fi
    see_after_removal "$after"
    # Without keepcache the next change of a package would throw these away.
    fetch=(install -y "${AFTER_REMOVAL[@]}" --disableexcludes=all --setopt=install_weak_deps=False --setopt=keepcache=True --downloadonly)
    dnf_command "${fetch[@]}" "${PACKAGES[@]}"
    if ((INSTALL_AHEAD == 0 && ${#SITES_PHP[@]})); then dnf_command "${fetch[@]}" --skip-broken "${SITES_PHP[@]}"; fi
    fetch_server_settings
    fetch_el_sources_ahead
    if ((INSTALL_AHEAD)); then build_el_webalizer_ahead; fi
    exit 0
  fi
  export DEBIAN_FRONTEND=noninteractive
  export NEEDRESTART_MODE=l
  finish_package_change
  add_package_sources
  # A source that gave no list may have the packages that are needed.
  for _ in {1..8}; do
    [[ -n "$UNREAD_SOURCES" && -n "$(unknown_packages)" ]] || break
    sleep 30
    UNREAD_SOURCES=""
    read_package_lists
  done
  ensure_kernel_quota_format
  leave_out_held_packages
  if ((INSTALL_AHEAD)); then
    mapfile -t -O "${#SITES_PHP[@]}" SITES_PHP < <(printf '%s\n' "${PACKAGES[@]}" | grep "^php$PHP_VERSION-")
    mapfile -t offered < <(offered_sites_php)
    apt_get install -y --no-install-recommends "${offered[@]}"
  fi
  if [[ " ${SITES_PHP[*]} " == *" php5.4-fpm "* && ! -x /usr/sbin/php-fpm5.4 ]]; then
    php_build=/var/lib/xpanel-inplace/php-build
    # One that an earlier run left at work ends first.
    systemctl stop xpanel-php-build.service 2> /dev/null || true
    # Behind what the server does, and without the libraries of the old panel below /usr/local, which go with it.
    systemd-run --quiet --wait --pipe --collect --unit=xpanel-php-build.service --property=Nice=19 \
      --property=IOSchedulingClass=idle --property=OOMScoreAdjust=1000 --property=TemporaryFileSystem=/usr/local \
      --property=RuntimeMaxSec=7200 -- /usr/bin/bash "$SCRIPT_DIR/php-source/build.sh" "$php_build" \
      || die "PHP 5.4 could not be built before the stop of the old panel."
    apt_get install -y --no-install-recommends "$php_build/php5.4-fpm.deb"
    rm -rf -- "$php_build"
  fi
  see_after_removal "$after"
  mapfile -t offered < <(offered_sites_php "${AFTER_REMOVAL[@]}")
  download_debs install -y --no-install-recommends "${PACKAGES[@]}" "${offered[@]}"
  fetch_server_settings
  exit 0
fi

# The release trust file names the archive key ({"keyId": ..., "signingKeyPath": ...}); --key-id and --signing-key
# override it. The archive manifest sits beside the archive.
json_string_field() {
  sed -n "s/.*\"$2\"[[:space:]]*:[[:space:]]*\"\([^\"]*\)\".*/\1/p" "$1" | head -n 1
}
if [[ -n "$ARTIFACT_PATH" && -n "$ARTIFACT_SHA256" ]]; then
  ARTIFACT_MANIFEST="${ARTIFACT_PATH%.tar.gz}.manifest.json"
  assert_root_file "$ARTIFACT_PATH"
  assert_root_file "$ARTIFACT_MANIFEST"
  assert_root_file "$RELEASE_KEYS_FILE"
  if [[ -z "$KEY_ID" || "$SIGNING_KEY_GIVEN" -eq 0 ]]; then
    assert_root_file "$RELEASE_TRUST_FILE"
    [[ -n "$KEY_ID" ]] || KEY_ID="$(json_string_field "$RELEASE_TRUST_FILE" keyId)"
    [[ "$SIGNING_KEY_GIVEN" -eq 1 ]] || SIGNING_KEY_FILE="$(json_string_field "$RELEASE_TRUST_FILE" signingKeyPath)"
  fi
  [[ -n "$KEY_ID" ]] || die "Release key ID is required (--key-id or keyId in $RELEASE_TRUST_FILE)."
  [[ -n "$SIGNING_KEY_FILE" ]] || die "Archive key is required (--signing-key or signingKeyPath in $RELEASE_TRUST_FILE)."
  assert_root_file "$SIGNING_KEY_FILE"
fi

# A dry run refuses what the provisioning would, so a plan never passes on an engine it cannot install.
[[ "$ENGINE" == "apache" && "$APACHE_MPM" == "itk" ]] || die "This provisioner requires Apache itk; no shared-identity fallback is permitted."

# A dry run goes without the name, but tells of one a real install would refuse.
MANAGEMENT_NAME="$(management_hostname)"
if [[ -n "$MANAGEMENT_NAME" || "$DRY_RUN" -eq 0 ]]; then
  [[ ${#MANAGEMENT_NAME} -le 248 && "$MANAGEMENT_NAME" =~ ^([a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?\.)+[a-z]([a-z0-9-]{0,61}[a-z0-9])?$ ]] \
    || { [[ "$IN_PLACE_RUN" -eq 0 ]] && is_ipv4 "$MANAGEMENT_NAME"; } \
    || die "The panel needs the name it answers on: add --management-hostname=NAME, in lowercase, such as panel.example.com, or the IPv4 address of a server without a domain. Nothing was changed."
fi

if [[ "$DRY_RUN" -eq 1 ]]; then
  # A conversion asks before it stops the old panel, on the server it will install on.
  [[ "$IN_PLACE_RUN" -eq 0 ]] || assert_kernel_preflight
  echo "=== xPanel Pure-Rust Installer Dry-Run ==="
  echo "Rendering only; package availability, services and host permissions are not certified."
  echo "Detected OS       : ${OS_PRETTY_NAME:-$OS_ID $OS_VERSION_ID} (id=${OS_ID}, version=${OS_VERSION_ID}, family=${OS_FAMILY})"
  echo "Package Manager   : ${PKG_MGR}"
  echo "Runtime Mode      : rust-native (zero Node.js)"
  echo "Web Engine        : ${ENGINE} (Apache MPM=${APACHE_MPM})"
  echo "PHP Version       : ${PHP_VERSION}"
  echo "Bootstrap Packages: ${BOOTSTRAP_PACKAGES[*]}"
  echo "Repository Sources: ${REPOSITORY_SOURCES[*]}"
  echo "Repository Packages: ${REPOSITORY_PACKAGES[*]}"
  echo "Package List      : ${PACKAGES[*]}"
  echo "--- Directory Layout ---"
  echo "chmod 0711 root:root /home"
  for dir in "${XPANEL_DIRS[@]}"; do
    echo "mkdir -p $dir"
  done
  echo "--- Runtime Environment ($RUNTIME_ENV) ---"
  render_runtime_env
  echo "--- API Environment ($API_ENV; existing operator settings preserved) ---"
  render_api_env
  echo "--- Kernel Symlink & Hardlink Protection ($SYSCTL_CONF) ---"
  render_sysctl_conf
  echo "--- Systemd Slice & Units ---"
  render_xpanel_slice
  render_agent_service
  render_api_service
  render_lifecycle_service
  render_lifecycle_socket
  if management_tls_planned && resolve_ctl_bin; then
    echo "--- Management TLS Plan ---"
    "$CTL_BIN" tls plan "${MANAGEMENT_TLS_ARGS[@]}"
  fi
  [[ -n "$MANAGEMENT_NAME" ]] || echo "To install, add --management-hostname=NAME: the name the panel answers on, such as panel.example.com, or the IPv4 address of a server without a domain."
  echo "=== Dry-Run Complete (no host files mutated) ==="
  exit 0
fi

if [[ "$(id -u)" -ne 0 ]]; then
  echo "ERROR: xPanel installer must be run as root (or pass --dry-run)." >&2
  exit 1
fi

[[ "$(uname -s)" == "Linux" ]] || die "Provisioning requires Linux; dry-run is portable."
[[ "$NEW_INSTALL" -eq 1 ]] || die "Live provisioning requires --new-install and explicit authenticated release trust."
[[ "$OS_RELEASE_FILE" == /etc/os-release ]] || die "Live provisioning uses the actual host os-release only."
command -v runuser > /dev/null || die "runuser is required for unprivileged schema initialization."
command -v systemctl > /dev/null || die "systemd is required for service provisioning."
[[ -d /run/systemd/system ]] || die "A running systemd instance is required for provisioning."
assert_kernel_preflight
command -v flock > /dev/null || die "flock is required to serialize native installation."

INSTALL_LOCK=/run/xpanel-installer.lock
if [[ ! -e "$INSTALL_LOCK" && ! -L "$INSTALL_LOCK" ]]; then
  (umask 077; set -o noclobber; : > "$INSTALL_LOCK") || die "Another installer created its lock; preserve its execution."
fi
assert_root_file "$INSTALL_LOCK"
[[ "$(stat -c '%U:%G:%a:%h:%s' -- "$INSTALL_LOCK")" == root:root:600:1:0 ]] || die "The installer lock has unexpected ownership or contents."
if [[ "${XPANEL_INSTALLER_LOCK:-}" != "$INSTALL_LOCK" ]]; then
  flock -n "$INSTALL_LOCK" true || die "Another native installer is still running."
  # flock holds the lock for the whole run and closes its descriptor first (-o), so no program the
  # installer starts inherits it: confined ones such as setfiles and nginx -t would log an AVC.
  exec flock -n -o -E 75 "$INSTALL_LOCK" env XPANEL_INSTALLER_LOCK="$INSTALL_LOCK" \
    bash "$SCRIPT_DIR/$(basename -- "${BASH_SOURCE[0]}")" "$@"
fi
[[ "$(cat "/proc/$PPID/comm")" == flock ]] || die "The installer lock is not held."

if systemctl is-active --quiet xpanel-api.service || systemctl is-active --quiet xpanel-agent.service; then
  die "Stop the existing xPanel services before changing provisioning; no live reconfiguration is attempted."
fi

if [[ -e /var/lib/xpanel/control.db || -L /var/lib/xpanel/control.db ]]; then
  [[ -f /var/lib/xpanel/control.db && ! -L /var/lib/xpanel/control.db ]] || die "control.db must be a regular file."
  [[ "$(stat -c %U:%G:%a /var/lib/xpanel/control.db)" == "xpanel:xpanel:660" ]] || die "Existing control.db ownership/mode requires an explicit reviewed repair."
fi

# Bootstrap xpanel-ctl from authenticated artifact or existing path
if ! resolve_ctl_bin; then
  [[ -n "$ARTIFACT_PATH" && -n "$ARTIFACT_SHA256" ]] || die "Either an existing xpanel-ctl or --artifact + --sha256 is required."
  assert_root_file "$ARTIFACT_PATH"
  [[ "$(sha256sum -- "$ARTIFACT_PATH" | cut -d' ' -f1)" == "$ARTIFACT_SHA256" ]] || die "Release archive SHA-256 mismatch."
  assert_root_owned_path /root
  ctl_stage="$(mktemp -d /root/xpanel-ctl-stage.XXXXXXXX)"
  trap 'rm -f -- "$ctl_stage/rust/bin/xpanel-ctl"; rmdir -- "$ctl_stage/rust/bin" "$ctl_stage/rust" "$ctl_stage" 2>/dev/null || true' EXIT
  chmod 0700 "$ctl_stage"
  tar -xzf "$ARTIFACT_PATH" -C "$ctl_stage" rust/bin/xpanel-ctl
  CTL_BIN="$ctl_stage/rust/bin/xpanel-ctl"
  chmod 0700 "$CTL_BIN"
fi
assert_root_file "$CTL_BIN"

if [[ -n "$ARTIFACT_PATH" && -n "$ARTIFACT_SHA256" ]]; then
  "$CTL_BIN" release verify --archive="$ARTIFACT_PATH" --manifest="$ARTIFACT_MANIFEST" \
    --hmac-key-file="$SIGNING_KEY_FILE" --keys-file="$RELEASE_KEYS_FILE" --sha256="$ARTIFACT_SHA256" > /dev/null
  # Later releases are authenticated with these copies (xpanel-ctl update, upgrade and recover).
  install -d -o root -g root -m 0755 /etc/xpanel
  [[ "$SIGNING_KEY_FILE" -ef /etc/xpanel/release-hmac.key ]] \
    || install -o root -g root -m 0600 "$SIGNING_KEY_FILE" /etc/xpanel/release-hmac.key
  [[ "$RELEASE_KEYS_FILE" -ef /etc/xpanel/release-keys.json ]] \
    || install -o root -g root -m 0644 "$RELEASE_KEYS_FILE" /etc/xpanel/release-keys.json
  (umask 077 && printf '{"keyId":"%s","signingKeyPath":"/etc/xpanel/release-hmac.key"}\n' "$KEY_ID" \
    > /etc/xpanel/release-trust.json.tmp && mv -f /etc/xpanel/release-trust.json.tmp /etc/xpanel/release-trust.json)
  SIGNING_KEY_FILE=/etc/xpanel/release-hmac.key
  RELEASE_KEYS_FILE=/etc/xpanel/release-keys.json
  RELEASE_TRUST_FILE=/etc/xpanel/release-trust.json
fi

# Whether the server holds an address. grep reads all of ip's output: piped, grep -q stops at the first match and
# pipefail would take ip's broken pipe for a refusal.
assigned_address() { grep -qF " $1/" <<< "$(ip -o addr show)"; }

if [[ "$WITH_DNS" -eq 1 ]]; then
  [[ -n "$DNS_ADDRESS" ]] || die "Fresh authoritative DNS requires --dns-address with an assigned host address."
  assigned_address "$DNS_ADDRESS" || die "DNS address must be an actual assigned non-loopback host address."
  for existing_dns in /etc/powerdns/pdns.conf /etc/pdns/pdns.conf /etc/powerdns/named.conf.xpanel-zones; do
    if [[ -e "$existing_dns" || -L "$existing_dns" ]] && ! stopped_install_dns; then
      die "An existing DNS configuration requires a reviewed backend migration; it was preserved."
    fi
  done
  FRESH_DNS=1
fi

if [[ "$WITH_MARIADB" -eq 1 ]]; then
  FRESH_MARIADB=1
  for database_directory in /var/lib/mysql /var/lib/mariadb; do
    [[ ! -L "$database_directory" ]] || die "An existing MariaDB data directory is symbolic; preserved for review."
    if [[ -d "$database_directory" && -n "$(find "$database_directory" -mindepth 1 -maxdepth 1 -print -quit)" ]]; then FRESH_MARIADB=0; fi
  done
fi

echo "[0/6] Preparing quota modules and extracting authenticated pure-Rust release..."
if [[ "$OS_FAMILY" == debian ]]; then
  export DEBIAN_FRONTEND=noninteractive
  export NEEDRESTART_MODE=l
  finish_package_change
  ((PACKAGES_FETCHED)) || read_package_lists
fi
ensure_kernel_quota_format

if [[ -n "$ARTIFACT_PATH" && -n "$ARTIFACT_SHA256" ]]; then
  install -d -o root -g root -m 0755 /opt/xpanel /opt/xpanel/releases
  release_version="$(json_string_field "$ARTIFACT_MANIFEST" version)"
  [[ "$release_version" =~ ^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$ ]] \
    || die "The release manifest names no valid version."
  newest_rel="/opt/xpanel/releases/$release_version"
  [[ -d "$newest_rel" ]] || "$CTL_BIN" release extract --archive="$ARTIFACT_PATH" --manifest="$ARTIFACT_MANIFEST" \
    --hmac-key-file="$SIGNING_KEY_FILE" --keys-file="$RELEASE_KEYS_FILE" --sha256="$ARTIFACT_SHA256" \
    --dest="$newest_rel" > /dev/null
  "$CTL_BIN" verify-install-source --artifact="$ARTIFACT_PATH" --sha256="$ARTIFACT_SHA256" \
    --signing-key="$SIGNING_KEY_FILE" --key-id="$KEY_ID" --artifact-dir="$newest_rel" > /dev/null
  ln -sfnT "$newest_rel" /opt/xpanel/current
  INSTALL_SOURCE_ROOT="$newest_rel"
  PROGRAM_ROOT="/opt/xpanel/current"
  CTL_BIN="$(readlink -f -- "$PROGRAM_ROOT/rust/bin/xpanel-ctl")"
else
  INSTALL_SOURCE_ROOT="$(realpath -e /opt/xpanel/current)"
  PROGRAM_ROOT="/opt/xpanel/current"
  CTL_BIN="$(readlink -f -- "$PROGRAM_ROOT/rust/bin/xpanel-ctl")"
fi
assert_rust_runtime

echo "[1/6] Creating xPanel directories and locking down /home to 0711 (root:root)..."
getent group xpanel > /dev/null || groupadd --system xpanel
getent group xpanel-agent > /dev/null || groupadd --system xpanel-agent
if ! id xpanel > /dev/null 2>&1; then
  useradd --system --gid xpanel --groups xpanel-agent --home-dir /var/lib/xpanel --shell /usr/sbin/nologin xpanel
fi
[[ "$(id -gn xpanel)" == "xpanel" && "$(id -u xpanel)" -ne 0 ]] || die "Existing xpanel identity has incompatible privileges."
assert_service_groups
usermod -a -G xpanel-agent xpanel
AGENT_GID="$(getent group xpanel-agent | cut -d: -f3)"
[[ "$AGENT_GID" =~ ^[1-9][0-9]*$ ]] || die "Dedicated agent group must have a positive numeric GID."
mkdir -p /home
chown root:root /home
chmod 0711 /home

install -d -o xpanel -g xpanel -m 2770 /var/lib/xpanel
install -d -o xpanel -g xpanel -m 2750 /var/lib/xpanel/state /var/lib/xpanel/generations
install -d -o xpanel -g xpanel -m 2751 /var/log/xpanel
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
  ((PACKAGES_FETCHED)) || add_package_sources
  restore_server_settings
  leave_out_held_packages
  # A Redis this server had before stays as its administrator left it; only a new one is turned off.
  new_redis=1
  if systemctl cat -- redis-server.service &> /dev/null; then new_redis=0; fi
  mapfile -t held_daemons < <(package_held_daemons)
  if ((${#held_daemons[@]})); then systemctl mask --runtime -- "${held_daemons[@]}"; fi
  # The mask is lifted whatever the install's outcome: a mask left behind blocks the rollback.
  package_status=0
  install_debs "${PACKAGES[@]}" || package_status=$?
  if ((${#held_daemons[@]})); then systemctl unmask --runtime -- "${held_daemons[@]}"; fi
  ((package_status == 0)) || die "The package install failed: apt-get ended with status ${package_status}."
  mapfile -t sites_php < <(offered_sites_php)
  if ((${#sites_php[@]})); then
    install_debs "${sites_php[@]}"
  fi
  rm -rf -- "$PACKAGE_DOWNLOADS"
  if ((new_redis)); then systemctl disable -- redis-server.service; fi
else
  ((PACKAGES_FETCHED)) || add_dnf_sources
  restore_server_settings
  dnf_with_fetched install -y --setopt=install_weak_deps=False "${PACKAGES[@]}"
  if ((${#SITES_PHP[@]})); then dnf_with_fetched install -y --setopt=install_weak_deps=False --skip-broken "${SITES_PHP[@]}"; fi
  # The engine laid down what its default site says; Debian's package starts the server by itself.
  if [[ "$IN_PLACE_RUN" -eq 1 ]]; then systemctl start nginx.service || echo "nginx does not start before its settings are written." >&2; fi
  include_sshd_drop_ins
fi
# The packages leave /var/log closed to the group of the system log, which then makes no mail.log until the
# next boot sets the folder as the system's own list says.
systemd-tmpfiles --create --prefix=/var/log || die "The log folder could not be given its permissions."

if [[ "$OS_FAMILY" == "rhel" && "$APACHE_MPM" == "itk" ]]; then
  install_el_mpm_itk
  record_el_source_build mpm-itk httpd
fi
if [[ "$OS_FAMILY" == "rhel" ]]; then
  if [[ -x "$EL_WEBALIZER_AHEAD" ]]; then
    install -o root -g root -m 0755 -- "$EL_WEBALIZER_AHEAD" "$EL_WEBALIZER_BINARY"
    rm -f -- "$EL_WEBALIZER_AHEAD"
    record_el_source_build webalizer
  else
    optional_el_source_build webalizer "Webalizer statistics"
  fi
  if [[ "$OS_MAJOR" -ge 10 ]]; then
    optional_el_source_build awstats "AWStats statistics"
  fi
fi
if [[ "$OS_FAMILY" == "rhel" && "$WITH_MAIL" -eq 1 ]]; then
  # No site of a conversion waits for this one: without a version in its file the agent builds it after the last step.
  if [[ "$IN_PLACE_RUN" -eq 1 ]]; then
    record_el_source_build fts-xapian
  else
    optional_el_source_build fts-xapian "the mail search index" dovecot
  fi
fi

assert_bootable_kernel_quota_format
apply_os_configuration

if selinuxenabled 2> /dev/null; then
  configure_selinux
fi

if ! id nginx >/dev/null 2>&1; then
  useradd --system --no-create-home --shell /usr/sbin/nologin nginx
fi
install -d -o root -g root -m 0755 /var/lib/xpanel/acme
setfacl -m u:nginx:x /var/lib/xpanel
# The shell's own test asks the kernel, ACLs included; rust-coreutils' /usr/bin/test (Ubuntu 26.04) reads mode bits only.
runuser -u nginx -- /bin/sh -c 'test -x "$1" && test -x "$2" && test -r "$2"' sh /var/lib/xpanel /var/lib/xpanel/acme \
  || die "nginx cannot reach /var/lib/xpanel/acme through its ACL."

if [[ "$WITH_MAIL" -eq 1 ]]; then install_local_mail; fi
if [[ "$WITH_DNS" -eq 1 ]]; then provision_fresh_dns; fi
if [[ "$WITH_MARIADB" -eq 1 ]]; then provision_mariadb_admin; fi

ensure_default_certificate
write_config "$JAILSHELL_BIN" render_jailshell 0755
backup_config "$JAILSHELL_LINK"
assert_root_owned_path "$(dirname -- "$JAILSHELL_LINK")"
ln -sfnT "$JAILSHELL_BIN" "$JAILSHELL_LINK"
if ! grep -qxF "$JAILSHELL_BIN" /etc/shells 2>/dev/null; then
  if [[ -e /etc/shells || -L /etc/shells ]]; then assert_root_file /etc/shells; fi
  backup_config /etc/shells
  echo "$JAILSHELL_BIN" >> /etc/shells
fi

echo "[3/6] Installing compiled Rust helpers and CLI tools..."
install_rust_binary "$INSTALL_SOURCE_ROOT/rust/bin/xpanel-account-files" "$ACCOUNT_FILES_BIN"
install_rust_binary "$INSTALL_SOURCE_ROOT/rust/bin/xpanel-terminal-pty" "$TERMINAL_PTY_BIN"
install -o root -g root -m 0755 "$INSTALL_SOURCE_ROOT/rust/bin/xpanel-ctl" /opt/xpanel/bin/xpanel-ctl
ln -sfnT /opt/xpanel/bin/xpanel-ctl /usr/local/bin/xpanel-ctl
install -o root -g root -m 0755 "$INSTALL_SOURCE_ROOT/rust/bin/xpanel-mcp" /opt/xpanel/bin/xpanel-mcp
ln -sfnT /opt/xpanel/bin/xpanel-mcp /usr/local/bin/xpanel-mcp
for cli in "${CLI_API_COMMANDS[@]}"; do
  install -o root -g root -m 0755 "$INSTALL_SOURCE_ROOT/rust/bin/xpanel-cli" "/opt/xpanel/bin/$cli"
  ln -sfnT "/opt/xpanel/bin/$cli" "/usr/local/bin/$cli"
done
install -d -o root -g root -m 0755 /usr/local/sbin/xpanel-sieve-execute
install -o root -g root -m 0755 "$INSTALL_SOURCE_ROOT/rust/bin/xpanel-boxtrapper" /usr/local/sbin/xpanel-sieve-execute/xpanel-boxtrapper
install -o root -g root -m 0755 "$INSTALL_SOURCE_ROOT/rust/bin/xpanel-list-gate" /usr/local/sbin/xpanel-sieve-execute/xpanel-list-gate
install -o root -g root -m 0755 "$INSTALL_SOURCE_ROOT/rust/bin/xpanel-host-task" /usr/local/sbin/xpanel-host-task

echo "[4/6] Applying kernel symlink & hardlink protection (${SYSCTL_CONF})..."
write_config "$SYSCTL_CONF" render_sysctl_conf
sysctl -p "$SYSCTL_CONF"

echo "[5/6] Writing pure-Rust systemd units & initializing control.db..."
write_config "$SLICE_UNIT" render_xpanel_slice
write_config "$AGENT_UNIT" render_agent_service
write_config "$API_UNIT" render_api_service
write_config "$LIFECYCLE_UNIT" render_lifecycle_service
write_config "$LIFECYCLE_SOCKET" render_lifecycle_socket
write_config "$TMPFILES_CONF" render_tmpfiles_conf
systemctl daemon-reload

(umask 0007; runuser -u xpanel -- env XPANEL_DB_PATH=/var/lib/xpanel/control.db XPANEL_STATE_DIR=/var/lib/xpanel/state "$CTL_BIN" db migrate --db /var/lib/xpanel/control.db > /dev/null)
chmod 0660 /var/lib/xpanel/control.db
choose_daily_security_updates
install -d -o root -g root -m 0755 /var/lib/xpanel-lifecycle
prepare_agent_state_directories
install -d -o root -g root -m 0700 /var/lib/xpanel-lifecycle/backups
install -d -o root -g root -m 0700 /run/xpanel/lifecycle-agent
install -d -o xpanel -g xpanel -m 0700 /run/xpanel/lifecycle-api

echo "[5b/6] Enforcing user disk quota on the filesystem that holds /home..."
quota_status=0
quota_report="$("$CTL_BIN" quota-setup --apply --yes --json /home 2>&1)" || quota_status=$?
case "$quota_status" in
  0) record_install_phase quota completed "$quota_report" ;;
  2|3)
    record_install_phase quota pending "$quota_report"
    echo "WARNING: user disk quota is not enforced: $quota_report" >&2
    ;;
  *)
    record_install_phase quota failed "$quota_report"
    die "User disk quota setup stopped part-way ($quota_report)."
    ;;
esac

echo "[6/6] Finalizing management TLS and lifecycle ownership..."
# The first root password: kept for the operator in /root (0600) and handed to the API, which takes it once at
# start and asks for a new one at the first sign-in. A resumed run hands over the same password again.
if [[ ! -s "$ROOT_PASSWORD_FILE" ]]; then
  (umask 077 && head -c 32 /dev/urandom | base64 | tr -d '/+=\n' | head -c 28 > "$ROOT_PASSWORD_FILE")
fi
install -o xpanel -g xpanel -m 0600 "$ROOT_PASSWORD_FILE" /var/lib/xpanel/root-password.request
if management_tls_planned; then
  "$CTL_BIN" tls plan "${MANAGEMENT_TLS_ARGS[@]}" > /dev/null
fi
systemctl enable xpanel.slice xpanel-lifecycle.socket xpanel-agent.service xpanel-api.service
certificate=later
if [[ -n "$ARTIFACT_PATH" && -n "$ARTIFACT_SHA256" && -n "$KEY_ID" ]]; then
  "$CTL_BIN" install --apply --yes \
    --artifact="$ARTIFACT_PATH" --sha256="$ARTIFACT_SHA256" \
    --signing-key="$SIGNING_KEY_FILE" --key-id="$KEY_ID" > /dev/null
  # The in-place engine starts them once every account has its files, and asks for the certificate last.
  if [[ "$IN_PLACE_RUN" -eq 0 ]]; then
    systemctl start xpanel-lifecycle.socket xpanel-agent.service xpanel-api.service
    if management_tls_planned; then
      echo "[6b/6] Getting the certificate for $MANAGEMENT_NAME..."
      if "$CTL_BIN" tls apply "${MANAGEMENT_TLS_ARGS[@]}" > /dev/null; then certificate=issued; else certificate=refused; fi
    fi
  fi
fi
closing_note "$certificate"
# 4: installed and running, and only the certificate is missing.
[[ "$certificate" != refused ]] || exit 4
