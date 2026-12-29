#!/bin/bash
# The package of ionCube's PHP Loader for one PHP version of a Debian-family server, whose package sources have none
# (Enterprise Linux gets Remi's): ioncube-loader.sh <PHP version> <package file>.
# The Loader is ionCube's own closed program, free of charge. Its licence lets anyone pass it on together with that
# licence, so the package holds both. It comes from ionCube itself, when an administrator or the move of a site asks for it.

# shellcheck source=scripts/el-source-builds.sh
source "$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)/el-source-builds.sh"

# ionCube publishes no digests. These are of the files its own server sends, and Remi packs the same release.
IONCUBE_VERSION="15.5.1"
IONCUBE_URL="https://downloads.ioncube.com/loader_downloads/ioncube_loaders_lin"
IONCUBE_AMD64_SHA256="739962bd012e77ee82bf01f77a9641f050e4be057f0a5d1a95fe59ce11fd62ba"
IONCUBE_ARM64_SHA256="b091974aa80a76bd798d71fd5209797d93749b0be13eaff978a3dbe0106b9e1f"

# The folder where the packaged modules of PHP $1 lie: its name is the version of PHP's module interface.
ioncube_module_folder() {
  dpkg-query -L "php$1-common" | sed -n 's|^\(/usr/lib/php/[0-9]*\)/[a-z]*\.so$|\1|p' | head -n 1
}

pack_ioncube_loader() {
  local php="$1" out="$2" package="php$1-ioncube-loader" name=ioncube_loader arch modules folder root
  modules="$(ioncube_module_folder "$php")"
  [[ -n "$modules" ]] || die "PHP $php is not installed from a package here."
  arch="$(dpkg --print-architecture)"
  folder="$(el_build_folder)"
  # shellcheck disable=SC2064 # the folder of this run
  trap "rm -rf -- '$folder'" EXIT
  # The folder above hands its group on; dpkg packs nothing from a folder that does.
  chmod g-s -- "$folder"
  case "$arch" in
    amd64) fetch_el_source "${IONCUBE_URL}_x86-64_$IONCUBE_VERSION.tar.gz" "$IONCUBE_AMD64_SHA256" "$folder" ;;
    arm64) fetch_el_source "${IONCUBE_URL}_aarch64_$IONCUBE_VERSION.tar.gz" "$IONCUBE_ARM64_SHA256" "$folder" ;;
    *) die "ionCube makes no Loader for the processor of this server ($arch)." ;;
  esac || die "The ionCube Loader could not be fetched from ionCube, or is not the file that was tested."
  [[ -f "$folder/${name}_lin_$php.so" ]] || die "ionCube makes no Loader for PHP $php."

  root="$folder/root"
  install -d -m 0755 -- "$root/DEBIAN" "$root$modules" "$root/etc/php/$php/mods-available" "$root/usr/share/doc/$package"
  install -m 0644 -- "$folder/${name}_lin_$php.so" "$root$modules/$name.so"
  install -m 0644 -- "$folder/LICENSE.txt" "$root/usr/share/doc/$package/copyright"
  # The Loader refuses to work unless it is the first Zend extension, so it comes before OPcache.
  printf '; configuration for the ionCube PHP Loader\n; priority=00\nzend_extension=%s.so\n' "$name" \
    > "$root/etc/php/$php/mods-available/$name.ini"
  echo "/etc/php/$php/mods-available/$name.ini" > "$root/DEBIAN/conffiles"
  cat > "$root/DEBIAN/control" << CONTROL
Package: $package
Version: $IONCUBE_VERSION-1
Architecture: $arch
Maintainer: xPanel <root@localhost>
Section: non-free/php
Priority: optional
Installed-Size: $(du -sk -- "$root" | cut -f1)
Depends: php$php-common
Homepage: https://www.ioncube.com
Description: ionCube PHP Loader for PHP $php
 Runs PHP files that were encoded with the ionCube PHP Encoder.
 Made by ionCube Ltd., with its licence in /usr/share/doc/$package/copyright.
CONTROL
  # As the packaged modules do it: on for every PHP program, and a switch of the administrator stays.
  cat > "$root/DEBIAN/postinst" << SCRIPT
#!/bin/sh
set -e
if [ "\$1" = configure ] && [ -e /usr/lib/php/php-maintscript-helper ]; then
  . /usr/lib/php/php-maintscript-helper
  php_invoke enmod $php ALL $name
fi
SCRIPT
  cat > "$root/DEBIAN/postrm" << SCRIPT
#!/bin/sh
set -e
if [ "\$1" = remove ] && [ -e /usr/lib/php/php-maintscript-helper ]; then
  . /usr/lib/php/php-maintscript-helper
  php_invoke dismod $php ALL $name
fi
SCRIPT
  chmod 0755 -- "$root/DEBIAN/postinst" "$root/DEBIAN/postrm"
  dpkg-deb --root-owner-group --build -- "$root" "$folder/package" > /dev/null
  mv -f -- "$folder/package" "$out"
}

if [[ "${BASH_SOURCE[0]:-}" == "$0" ]]; then
  set -euo pipefail
  umask 022
  # The panel shows the last line only.
  die() {
    printf '%s\n' "${*//$'\n'/ }" >&2
    exit 1
  }
  [[ "${1:-}" =~ ^[5-9]\.[0-9]$ && -n "${2:-}" ]] || die "Name a PHP version and the package file."
  pack_ioncube_loader "$1" "$2"
fi
