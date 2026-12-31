#!/usr/bin/env bash
# Installs xPanel from a GitHub release in one line (docs/INSTALL.md):
#
#   curl -fsSL https://github.com/mahmoudps/xpanel/releases/latest/download/xpanel-install.sh | sudo bash -s -- [options]
#
# It downloads one signed release, checks the archive's SHA-256 and the publisher's Ed25519 signature
# against the keys pinned in PUBLISHER_KEYS, and only then runs that release's scripts/install.sh with
# the options. Nothing downloaded runs before both checks pass, and every failure stops the run.
# The whole script is functions until its last line, so a download cut short runs nothing.
set -euo pipefail
export PATH=/usr/sbin:/usr/bin:/sbin:/bin
umask 077

REPOSITORY_URL="https://github.com/mahmoudps/xpanel"
DOWNLOAD_PROTOCOLS="=https"
RELEASE_DIR="/root/xpanel-release"
OS_RELEASE_FILE="/etc/os-release"
# The publisher's Ed25519 public keys, one to eight: "<key id> <base64 DER SubjectPublicKeyInfo>".
# A release signed by a key missing here is refused.
PUBLISHER_KEYS=(
  'xpanel-publisher-2026 MCowBQYDK2VwAyEAVog+bUjtqFuHDfbxje8SGedkGlut0Q4NVxARmlzckCQ='
)
ARCHIVE_KEY_ASSET="xpanel-release-archive.key"

die() {
  echo "ERROR: $*" >&2
  exit 1
}

say() {
  echo "==> $*"
}

usage() {
  cat <<'USAGE'
Usage: curl -fsSL https://github.com/mahmoudps/xpanel/releases/latest/download/xpanel-install.sh | sudo bash -s -- [options]
       sudo bash xpanel-install.sh [options]

Without options it opens the setup page: the terminal shows an address and a one-time code, and the rest
happens in your browser. With options it installs here in the terminal.

Options of this script:
  --version=X.Y.Z      Install this release instead of the latest one.
  --archive-key=FILE   The archive key from the publisher, when the release publishes none.
  --setup-port=N       The port of the setup page instead of 2085.
  --help               Show this text.

Every other option goes to the release's scripts/install.sh, for example --dry-run, --migrate-in-place --dry-run,
--php=8.3, --with-mail, --with-dns --dns-address=IP, --with-ftp, --with-mariadb, --with-modsecurity and
--management-hostname=NAME --management-address=IP --accept-acme-terms.
This script supplies the release inputs (--new-install, --artifact, --artifact-sha256, --release-keys-file,
--signing-key, --key-id) itself. Build a command at https://xpanel.atyaf.co/install/.
USAGE
}

machine() {
  uname -m
}

parse_options() {
  VERSION=""
  ARCHIVE_KEY=""
  INSTALL_ARGS=()
  INSTALL_MODE=(--new-install)
  SETUP_PORT=2085
  local arg
  for arg in "$@"; do
    case "$arg" in
      --version=*)
        VERSION="${arg#*=}"
        ;;
      --archive-key=*)
        ARCHIVE_KEY="${arg#*=}"
        ;;
      --setup-port=*)
        SETUP_PORT="${arg#*=}"
        [[ "$SETUP_PORT" =~ ^[1-9][0-9]{3,4}$ ]] || die "--setup-port takes a port from 1024 to 65535."
        ;;
      --help|-h)
        usage
        exit 0
        ;;
      --new-install|--artifact=*|--artifact-sha256=*|--sha256=*|--release-trust-file=*|--release-keys-file=*|--signing-key=*|--key-id=*)
        die "${arg%%=*} comes from the downloaded release; leave it out."
        ;;
      --migrate-in-place|--resume-prepared)
        INSTALL_MODE=()
        INSTALL_ARGS+=("$arg")
        ;;
      *)
        INSTALL_ARGS+=("$arg")
        ;;
    esac
  done
  if [[ -n "$VERSION" && ! "$VERSION" =~ ^(0|[1-9][0-9]{0,8})\.(0|[1-9][0-9]{0,8})\.(0|[1-9][0-9]{0,8})$ ]]; then
    die "--version takes a release version such as 0.1.214."
  fi
  return 0
}

# The systems scripts/install.sh installs on; test-xpanel-install.test.mjs keeps the two in step.
check_platform() {
  [[ "$(uname -s)" == Linux ]] || die "xPanel installs on Linux only."
  [[ "$(machine)" == x86_64 ]] || die "xPanel releases are built for x86_64; this server is $(machine)."
  [[ -f "$OS_RELEASE_FILE" ]] || die "Cannot read $OS_RELEASE_FILE to identify the system."
  local key value id="" version=""
  OS_FAMILY=""
  while IFS='=' read -r key value; do
    value="${value%\"}"
    value="${value#\"}"
    case "$key" in
      ID) id="$value" ;;
      VERSION_ID) version="$value" ;;
    esac
  done < <(grep -E '^(ID|VERSION_ID)=' "$OS_RELEASE_FILE" || true)
  case "$id" in
    ubuntu) [[ "$version" == 22.04 || "$version" == 24.04 || "$version" == 26.04 ]] && OS_FAMILY=debian ;;
    debian) [[ "$version" == 12 || "$version" == 13 ]] && OS_FAMILY=debian ;;
    almalinux|rocky) [[ "${version%%.*}" == 8 || "${version%%.*}" == 9 || "${version%%.*}" == 10 ]] && OS_FAMILY=rhel ;;
    centos) [[ "${version%%.*}" == 9 || "${version%%.*}" == 10 ]] && OS_FAMILY=rhel ;;
  esac
  [[ -n "${OS_FAMILY:-}" ]] \
    || die "xPanel installs on Ubuntu 22.04, 24.04 or 26.04, Debian 12 or 13, AlmaLinux or Rocky Linux 8, 9 or 10, or CentOS Stream 9 or 10; this server is ${id:-unknown} ${version:-unknown}. The accounts of a control panel on it can still move: install xPanel on a new server and take them from there (xWHM, Transfers, or xwhmapi import server <this server> --all)."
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

ensure_tools() {
  local tool missing=()
  for tool in curl openssl tar gzip sha256sum; do
    command -v "$tool" > /dev/null || missing+=("$tool")
  done
  ((${#missing[@]})) || return 0
  say "Installing ${missing[*]}"
  if [[ "$OS_FAMILY" == debian ]]; then
    read_package_lists
    DEBIAN_FRONTEND=noninteractive apt_get install -y -q "${missing[@]}"
  else
    dnf_command install -y -q "${missing[@]}"
  fi
}

download() {
  curl --proto "$DOWNLOAD_PROTOCOLS" --proto-redir "$DOWNLOAD_PROTOCOLS" --tlsv1.2 -fsSL --retry 3 -o "$2" -- "$1"
}

resolve_version() {
  [[ -z "$VERSION" ]] || return 0
  local location
  location="$(curl --proto "$DOWNLOAD_PROTOCOLS" --proto-redir "$DOWNLOAD_PROTOCOLS" --tlsv1.2 -fsSLI \
    -o /dev/null -w '%{url_effective}' -- "$REPOSITORY_URL/releases/latest")" \
    || die "Cannot reach $REPOSITORY_URL/releases/latest."
  VERSION="${location##*/releases/tag/v}"
  [[ "$location" == */releases/tag/v* && "$VERSION" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] \
    || die "$REPOSITORY_URL has no published release yet."
}

# The value of one field of the publisher manifest, which must match the pattern.
manifest_field() {
  local manifest="$1" name="$2" pattern="$3" content
  content="$(< "$manifest")"
  [[ "$content" =~ \"$name\"[[:space:]]*:[[:space:]]*\"?($pattern)\"?[[:space:]]*[,}] ]] \
    || die "The release manifest has no valid $name."
  printf '%s' "${BASH_REMATCH[1]}"
}

publisher_key() {
  local wanted="$1" entry
  for entry in "${PUBLISHER_KEYS[@]}"; do
    if [[ "${entry%% *}" == "$wanted" ]]; then
      printf '%s' "${entry#* }"
      return 0
    fi
  done
  return 1
}

# The keyring scripts/install.sh reads (--release-keys-file), made from PUBLISHER_KEYS.
write_keyring() {
  local entry separator=""
  printf '{"schemaVersion":1,"keys":['
  for entry in "${PUBLISHER_KEYS[@]}"; do
    printf '%s{"keyId":"%s","algorithm":"ed25519","publicKey":"-----BEGIN PUBLIC KEY-----\\n%s\\n-----END PUBLIC KEY-----\\n"}' \
      "$separator" "${entry%% *}" "${entry#* }"
    separator=","
  done
  printf ']}\n'
}

# The Ed25519 signature in the folder $1. The openssl command of Enterprise Linux 8 cannot check one and its library
# can, so the system's own Python asks the library there.
signature_verifies() {
  if [[ "$(openssl pkeyutl -help 2>&1)" == *-rawin* ]]; then
    openssl pkeyutl -verify -pubin -inkey "$1/publisher.pem" -rawin -in "$1/signed-payload" -sigfile "$1/signature"
    return
  fi
  /usr/libexec/platform-python -I - "$1" << 'PYTHON'
import base64, ctypes, sys
def read(name):
    with open(sys.argv[1] + "/" + name, "rb") as f:
        return f.read()
crypto = ctypes.CDLL("libcrypto.so.1.1")
for name in ("EVP_PKEY_new_raw_public_key", "EVP_MD_CTX_new"):
    getattr(crypto, name).restype = ctypes.c_void_p
size, null, ED25519 = ctypes.c_size_t, None, 1087
spki = base64.b64decode(b"".join(read("publisher.pem").splitlines()[1:-1]), validate=True)
assert len(spki) == 44 and spki[:12] == bytes.fromhex("302a300506032b6570032100")
signature, payload = read("signature"), read("signed-payload")
assert len(signature) == 64
key = ctypes.c_void_p(crypto.EVP_PKEY_new_raw_public_key(ED25519, null, spki[12:], size(32)))
context = ctypes.c_void_p(crypto.EVP_MD_CTX_new())
assert key and context and crypto.EVP_DigestVerifyInit(context, null, null, null, key) == 1
sys.exit(crypto.EVP_DigestVerify(context, signature, size(64), payload, size(len(payload))) != 1)
PYTHON
}

# Checks the archive against the signed manifest: its SHA-256, then the Ed25519 signature over
# `publisher_wire_payload` of rust/crates/xpanel-lifecycle/src/release.rs.
verify_release() {
  local stage="$1" archive="$2" manifest="$3"
  local version schema sha256 bytes key_id signature actual public_key escaped="" i
  (($(stat -c %s -- "$manifest") <= 4096)) || die "The release manifest is too large."
  version="$(manifest_field "$manifest" version '[0-9]+\.[0-9]+\.[0-9]+')"
  schema="$(manifest_field "$manifest" schemaVersion '[0-9]{1,9}')"
  sha256="$(manifest_field "$manifest" sha256 '[0-9a-f]{64}')"
  bytes="$(manifest_field "$manifest" bytes '[1-9][0-9]{0,18}')"
  key_id="$(manifest_field "$manifest" keyId '[A-Za-z0-9][A-Za-z0-9._-]{0,127}')"
  signature="$(manifest_field "$manifest" signature '[0-9a-f]{128}')"
  [[ "$version" == "$VERSION" ]] || die "The manifest describes release $version, not $VERSION."
  actual="$(sha256sum -- "$archive" | cut -d' ' -f1)"
  [[ "$actual" == "$sha256" ]] || die "The archive's SHA-256 $actual is not the signed $sha256."
  public_key="$(publisher_key "$key_id")" || die "Release $VERSION is signed by $key_id, a key this script does not trust."
  printf -- '-----BEGIN PUBLIC KEY-----\n%s\n-----END PUBLIC KEY-----\n' "$public_key" > "$stage/publisher.pem"
  printf '%s' "xpanel-release-v1:$version:$schema:$sha256:$bytes" > "$stage/signed-payload"
  for ((i = 0; i < ${#signature}; i += 2)); do escaped+="\\x${signature:i:2}"; done
  printf '%b' "$escaped" > "$stage/signature"
  signature_verifies "$stage" > /dev/null 2>&1 || die "The publisher signature of release $VERSION does not verify."
  rm -f -- "$stage/publisher.pem" "$stage/signed-payload" "$stage/signature"
  RELEASE_SHA256="$sha256"
  RELEASE_KEY_ID="$key_id"
}

# Downloads, verifies and runs the release with the options parse_options read.
install_release() {
  check_platform
  ((${#PUBLISHER_KEYS[@]})) || die "This copy of xpanel-install.sh pins no publisher key, so it cannot verify a release."
  ensure_tools
  resolve_version

  local base="$REPOSITORY_URL/releases/download/v$VERSION"
  local name="xpanel-release-$VERSION"
  local stage="$RELEASE_DIR/.$VERSION.download" target="$RELEASE_DIR/$VERSION"
  install -d -m 0700 -- "$RELEASE_DIR"
  rm -rf -- "$stage"
  install -d -m 0700 -- "$stage" "$stage/source"

  say "Downloading xPanel $VERSION"
  download "$base/$name.tar.gz" "$stage/$name.tar.gz" || die "Cannot download $base/$name.tar.gz."
  download "$base/$name.manifest.json" "$stage/$name.manifest.json" || die "Cannot download $base/$name.manifest.json."
  if [[ -n "$ARCHIVE_KEY" ]]; then
    [[ -f "$ARCHIVE_KEY" ]] || die "Cannot read the archive key $ARCHIVE_KEY."
    cp -- "$ARCHIVE_KEY" "$stage/archive.key"
  else
    download "$base/$ARCHIVE_KEY_ASSET" "$stage/archive.key" \
      || die "Release $VERSION publishes no archive key; pass --archive-key=FILE with the key from the publisher."
  fi

  say "Verifying the SHA-256 and the publisher signature"
  verify_release "$stage" "$stage/$name.tar.gz" "$stage/$name.manifest.json"
  write_keyring > "$stage/release-keys.json"
  chmod 0644 -- "$stage/release-keys.json" "$stage/$name.tar.gz" "$stage/$name.manifest.json"
  chmod 0600 -- "$stage/archive.key"
  tar --no-same-owner -xzf "$stage/$name.tar.gz" -C "$stage/source"
  rm -rf -- "$target"
  mv -T -- "$stage" "$target"

  local inputs=("--artifact=$target/$name.tar.gz" "--artifact-sha256=$RELEASE_SHA256"
    "--release-keys-file=$target/release-keys.json" "--signing-key=$target/archive.key" "--key-id=$RELEASE_KEY_ID")
  if ((${#INSTALL_ARGS[@]} == 0)); then
    say "Opening the setup page of xPanel $VERSION"
    exec "$target/source/rust/bin/xpanel-setup" "--release=$VERSION" "--source=$target/source" "--port=$SETUP_PORT" -- "${inputs[@]}"
  fi
  say "Running the installer of xPanel $VERSION"
  exec bash "$target/source/scripts/install.sh" "${INSTALL_MODE[@]}" "${inputs[@]}" "${INSTALL_ARGS[@]}"
}

main() {
  parse_options "$@"
  [[ "$EUID" -eq 0 ]] || die "Run xpanel-install.sh as root, for example: curl -fsSL $REPOSITORY_URL/releases/latest/download/xpanel-install.sh | sudo bash -s -- --dry-run"
  install_release
}

# Run when executed or piped into bash; a test sources the functions without running them.
if [[ -z "${BASH_SOURCE[0]:-}" || "${BASH_SOURCE[0]}" == "$0" ]]; then
  main "$@"
fi
