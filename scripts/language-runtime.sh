#!/bin/bash
# One Node.js or Python version for the applications of every account, beside the server's own:
#   language-runtime.sh node <line> <version>      e.g. node 24 24.24.0
#   language-runtime.sh python <line> <version>    e.g. python 3.13 3.13.18
#   language-runtime.sh clean <language> <line>    removes what the line no longer points at
#   language-runtime.sh remove <language> <line>   removes the line
# Each version has its own folder in /opt/xpanel-runtimes/<language>; the link <line> names the one in use, so an update
# reaches every application of that line at once. The folders are root's, and an account only reads them.

RUNTIMES="/opt/xpanel-runtimes"
NODE_DIST="https://nodejs.org/dist"
# The keys come from the Node.js project; which of them count is decided here. These are the primary keys of its
# releasers (README.md of nodejs/node, 2026-12-31), and last the one that signed Node.js 20 to its end.
NODE_KEYRING="https://github.com/nodejs/release-keys/raw/refs/heads/main/gpg/pubring.kbx"
NODE_SIGNERS="
5BE8A3F6C8A5C01D106C0AD820B1A390B168D356
DD792F5973C6DE52C432CBDAC77ABFA00DDBF2B7
F97B429D4DB00B9643F6A4C645D265CD0412B8B5
890C08DB8579162FEE0DF9DB8BEAB4DFCF555EF4
C82FA3AE1CBEDC6BE46B9360C43CEC45C17AB93C
108F52B48DB57BB0CC439B2997B01419BD92F80A
655F3B5C1FB3FA8D1A0CA6BDE4A7D232B936D2FD
A363A499291CBBC940DD62E41F10027AF002F8B0
CC68F5A3106FF448322E48ED27F5E38D5B0A215F
"
# uv holds the digest of every Python build it installs, so its own digest vouches for them.
UV_VERSION="0.14.0"
UV_URL="https://github.com/astral-sh/uv/releases/download/$UV_VERSION"
UV_X86_64_SHA256="faea6f7a44be208b108a0356a889cad02491e558920276c8622cf8c9d2caca08"
UV_AARCH64_SHA256="b2e6fd5c9810c7a510850c23d53b673c46c38cbdf88c20c20a4e2f2fcc6c699c"

fetch() {
  curl -q -fsSL --proto =https --connect-timeout 20 --max-time 600 --retry 2 -o "$2" -- "$1"
}

# The signed list of digests $1, as gpg read it, into $2: only when a known releaser signed it.
read_node_digests() {
  local home status signer
  home="$(mktemp -d "$WORK/gnupg.XXXXXX")"
  status="$(gpg --batch --no-tty --homedir "$home" --no-default-keyring --keyring "$WORK/pubring.kbx" --status-fd 1 \
    --output "$2" --decrypt -- "$1" 2> /dev/null)" || return 1
  grep -q '^\[GNUPG:\] REVKEYSIG ' <<< "$status" && return 1
  # The last word is the primary key; a releaser may sign with a key below it.
  signer="$(sed -n 's/^\[GNUPG:\] VALIDSIG .* \([0-9A-F]\{40\}\)$/\1/p' <<< "$status")"
  [[ -n "$signer" ]] && grep -qxF -- "$signer" <<< "$NODE_SIGNERS"
}

# Puts the finished folder $1 in use as line $2 of the current language.
use_version() {
  if command -v restorecon > /dev/null; then restorecon -R -- "$1" > /dev/null 2>&1 || true; fi
  ln -s -- "$(basename -- "$1")" "$WORK/line"
  mv -T -- "$WORK/line" "$TREE/$2"
}

install_node() {
  local line="$1" version="$2" arch name digest
  case "$(uname -m)" in
    x86_64) arch=x64 ;;
    aarch64) arch=arm64 ;;
    *) die "Node.js has no build for the processor of this server ($(uname -m))." ;;
  esac
  name="node-v$version-linux-$arch"
  if [[ ! -x "$TREE/$version/bin/node" ]]; then
    { fetch "$NODE_DIST/v$version/SHASUMS256.txt.asc" "$WORK/digests.asc" && fetch "$NODE_KEYRING" "$WORK/pubring.kbx"; } \
      || die "The signed list of Node.js $version could not be downloaded."
    read_node_digests "$WORK/digests.asc" "$WORK/digests" \
      || die "The list of Node.js $version is not signed by a known releaser of the Node.js project."
    digest="$(awk -v file="$name.tar.gz" '$2 == file { print $1 }' "$WORK/digests")"
    [[ "$digest" =~ ^[0-9a-f]{64}$ ]] || die "Node.js $version has no build for this server."
    fetch "$NODE_DIST/v$version/$name.tar.gz" "$WORK/node.tar.gz" || die "Node.js $version could not be downloaded."
    printf '%s  %s\n' "$digest" "$WORK/node.tar.gz" | sha256sum -c --quiet > /dev/null 2>&1 \
      || die "The download of Node.js $version is not the file its releaser signed."
    mkdir -- "$WORK/node"
    tar -xzf "$WORK/node.tar.gz" -C "$WORK/node" --strip-components=1 --no-same-owner
    [[ "$("$WORK/node/bin/node" --version 2>&1)" == "v$version" ]] || die "Node.js $version does not run on this server."
    chmod -R go-w -- "$WORK/node"
    rm -rf -- "${TREE:?}/$version"
    mv -T -- "$WORK/node" "$TREE/$version"
  fi
  use_version "$TREE/$version" "$line"
}

install_python() {
  local line="$1" version="$2" arch digest folder
  arch="$(uname -m)"
  case "$arch" in
    x86_64) digest="$UV_X86_64_SHA256" ;;
    aarch64) digest="$UV_AARCH64_SHA256" ;;
    *) die "Python has no build for the processor of this server ($arch)." ;;
  esac
  folder="$TREE/cpython-$version-linux-$arch-gnu"
  if [[ ! -x "$folder/bin/python$line" ]]; then
    fetch "$UV_URL/uv-$arch-unknown-linux-musl.tar.gz" "$WORK/uv.tar.gz" || die "uv $UV_VERSION could not be downloaded."
    printf '%s  %s\n' "$digest" "$WORK/uv.tar.gz" | sha256sum -c --quiet > /dev/null 2>&1 \
      || die "The download of uv $UV_VERSION is not the reviewed file."
    tar -xzf "$WORK/uv.tar.gz" -C "$WORK" --strip-components=1 --no-same-owner
    HOME="$WORK" UV_NO_CONFIG=1 UV_CACHE_DIR="$WORK/cache" UV_PYTHON_INSTALL_DIR="$TREE" \
      "$WORK/uv" python install --quiet --no-bin "cpython-$version-linux-$arch-gnu" \
      || die "Python $version could not be installed."
    # What uv keeps for itself; its lock is open to every user.
    rm -rf -- "$TREE/.lock" "$TREE/.temp" "$TREE/.gitignore"
    find "$TREE" -mindepth 1 -maxdepth 1 -type l -name 'cpython-*' -delete
    [[ "$("$folder/bin/python$line" --version 2>&1)" == "Python $version" ]] || die "Python $version does not run on this server."
    chmod -R go-w -- "$folder"
  fi
  use_version "$folder" "$line"
}

# The folders of line $1 that are not in use; with `all` also the one in use, and the link.
remove_versions() {
  local line="$1" used folder
  used="$(readlink -- "$TREE/$line" || true)"
  if [[ "${2:-}" == all ]]; then
    rm -f -- "$TREE/$line"
    used=""
  fi
  for folder in "$TREE/$line".*.* "$TREE/cpython-$line".*; do
    [[ -d "$folder" && ! -L "$folder" && "$(basename -- "$folder")" != "$used" ]] || continue
    rm -rf -- "$folder"
  done
}

if [[ "${BASH_SOURCE[0]:-}" == "$0" ]]; then
  set -euo pipefail
  umask 022
  # The panel shows the last line only.
  die() {
    printf '%s\n' "${*//$'\n'/ }" >&2
    exit 1
  }
  action="${1:-}" language="${1:-}" line="${2:-}" version="${3:-}"
  case "$action" in
    clean | remove) language="${2:-}" line="${3:-}" ;;
  esac
  case "$language" in
    node) [[ "$line" =~ ^[1-9][0-9]$ ]] || die "Name a Node.js line." ;;
    python) [[ "$line" =~ ^3\.[0-9]{1,2}$ ]] || die "Name a Python line." ;;
    *) die "Name node or python." ;;
  esac
  TREE="$RUNTIMES/$language"
  install -d -m 0755 -- "$RUNTIMES" "$TREE"
  exec 9< "$TREE"
  flock 9
  case "$action" in
    clean) remove_versions "$line" ;;
    remove) remove_versions "$line" all ;;
    *)
      [[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ && "$version" == "$line".* ]] || die "Name a version of $line."
      # In the tree itself: a rename puts the finished folder in place, and a server may refuse programs in /tmp.
      find "$TREE" -mindepth 1 -maxdepth 1 -type d -name '.new.*' -exec rm -rf -- {} +
      WORK="$(mktemp -d "$TREE/.new.XXXXXX")"
      trap 'rm -rf -- "$WORK"' EXIT
      "install_$language" "$line" "$version"
      ;;
  esac
fi
