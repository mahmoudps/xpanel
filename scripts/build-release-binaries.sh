#!/bin/bash
# Builds the release binaries into rust/bin for every supported host: linked against glibc 2.28, the oldest of
# the supported systems (Enterprise Linux 8). A plain `cargo build` links against the build host's glibc and
# leaves versioned references (GLIBC_2.39) that older hosts report on every start.
# Needs zig (pinned in .zig-version) and cargo-zigbuild. `xpanel-ctl release package` then packs rust/bin.
set -euo pipefail
cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.."
GLIBC_FLOOR=2.28
TARGET=x86_64-unknown-linux-gnu
BINARIES=(xpanel-account-files xpanel-agent xpanel-api xpanel-bind-guard xpanel-boxtrapper xpanel-cli xpanel-file-rules xpanel-mcp xpanel-setup xpanel-ctl
  xpanel-host-task xpanel-lifecycle xpanel-list-gate xpanel-sendmail xpanel-terminal-pty mod_xpanel_https.so)

zig_version="$(tr -d '[:space:]' < .zig-version)"
[[ "$(zig version)" == "$zig_version" ]] || { echo "zig $zig_version is required (.zig-version)" >&2; exit 1; }
command -v cargo-zigbuild > /dev/null || { echo "cargo-zigbuild is required" >&2; exit 1; }

# Rust embeds source locations in diagnostics, even after stripping the symbol table.
separator=$'\x1f'
flags=${RUSTFLAGS:-}
flags=${CARGO_ENCODED_RUSTFLAGS-${flags// /$separator}}
export CARGO_ENCODED_RUSTFLAGS="${flags:+$flags$separator}--remap-path-prefix=$HOME=/build${separator}--remap-path-prefix=$PWD=/src"
target_dir=${CARGO_TARGET_DIR:-target}
cargo zigbuild --release --locked --workspace --bins --target "$TARGET.$GLIBC_FLOOR" --target-dir "$target_dir"
cargo zigbuild --release --locked --package xpanel-apache-https --target "$TARGET.$GLIBC_FLOOR" --target-dir "$target_dir"
cargo zigbuild --release --locked --manifest-path rust/file-rules/Cargo.toml --target "$TARGET.$GLIBC_FLOOR" --target-dir "$target_dir"
mkdir -p rust/bin
for binary in "${BINARIES[@]}"; do
  built="$target_dir/$TARGET/release/$binary"
  [[ "$binary" == *.so ]] && built="$target_dir/$TARGET/release/lib$binary"
  newest="$(objdump -T "$built" | grep -oE 'GLIBC_[0-9]+\.[0-9]+' | sort -V | tail -n 1)"
  [[ "$(printf '%s\n%s\n' "$newest" "GLIBC_$GLIBC_FLOOR" | sort -V | tail -n 1)" == "GLIBC_$GLIBC_FLOOR" ]] \
    || { echo "$binary needs $newest, newer than the glibc $GLIBC_FLOOR floor" >&2; exit 1; }
  cp "$built" "rust/bin/.$binary.new"
  strip "rust/bin/.$binary.new"
  if LC_ALL=C grep -aFq -e "$PWD/" -e "$HOME/" "rust/bin/.$binary.new"; then
    echo "$binary contains a local build path" >&2
    exit 1
  fi
  chmod 0755 "rust/bin/.$binary.new"
  mv -f "rust/bin/.$binary.new" "rust/bin/$binary"
done
echo "rust/bin: ${#BINARIES[@]} binaries linked for glibc >= $GLIBC_FLOOR"
