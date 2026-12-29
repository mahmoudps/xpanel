#!/bin/bash
# PHP 5.4, which no package source carries: built from pinned upstream releases with the changes beside this file
# (SOURCES.md) and packed as one package of this system, in the places where the packaged versions have theirs.
# The agent runs this file in a unit with limits and installs the package it leaves in the folder of the builds, or in
# the folder given.

PHP_SOURCE_FOLDER="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=scripts/el-source-builds.sh
source "$PHP_SOURCE_FOLDER/../el-source-builds.sh"

# The number after the dash goes up with every change of the patches or of this file; the agent then builds it again.
PHP_SOURCE_VERSION="5.4.45-1"
# php.net lists the first digest itself. The others are what several distributions pin for the same files.
PHP_URL="https://www.php.net/distributions/php-5.4.45.tar.gz"
PHP_SHA256="25bc4723955f4e352935258002af14a14a9810b491a19400d76fcdfa9d04b28f"
PCRE_URL="https://downloads.sourceforge.net/project/pcre/pcre/8.45/pcre-8.45.tar.bz2"
PCRE_SHA256="4dae6fdcd2bb0bb6c37b5f97c33c2be954da743985369cddac3546e3218bffb8"
OPCACHE_URL="https://pecl.php.net/get/zendopcache-7.0.5.tgz"
OPCACHE_SHA256="c8e4a23bcc78e6280f41b5020eac4825a810d77684d0ce10608bfa5bece9e9c0"
TIMEZONES_URL="https://pecl.php.net/get/timezonedb-2026.6.tgz"
TIMEZONES_SHA256="17241d407602c04083b27d469b9c3362558bdac5e62b5940ac3dfdc430686d00"

PHP_MODULES=(bcmath curl exif fileinfo gd intl mbstring mcrypt mysql mysqli pdo_mysql pdo_sqlite soap sqlite3 timezonedb zip)
# The largest file of the source needs this much; a server without it would push out what it serves.
PHP_BUILD_MEMORY_MB=700
PHP_BUILD_DISK_MB=1200

# Everything that differs between the two families of systems.
php_layout() {
  if command -v dpkg > /dev/null; then
    PHP_PACKAGE="php5.4-fpm"
    PHP_LIBRARIES="lib/$(dpkg-architecture -qDEB_HOST_MULTIARCH)"
    PHP_CLI="/usr/bin/php5.4"
    PHP_FPM="/usr/sbin/php-fpm5.4"
    PHP_MODULE_DIR="/usr/lib/php/20100525"
    PHP_CONFIG="/etc/php/5.4/fpm"
    PHP_SCAN="$PHP_CONFIG/conf.d"
    PHP_MYSQL_SOCKET="/run/mysqld/mysqld.sock"
  else
    PHP_PACKAGE="php54-php-fpm"
    PHP_LIBRARIES="lib64"
    PHP_CLI="/opt/remi/php54/root/usr/bin/php"
    PHP_FPM="/opt/remi/php54/root/usr/sbin/php-fpm"
    PHP_MODULE_DIR="/opt/remi/php54/root/usr/lib64/php/modules"
    PHP_CONFIG="/etc/opt/remi/php54"
    PHP_SCAN="$PHP_CONFIG/php.d"
    PHP_MYSQL_SOCKET="/var/lib/mysql/mysql.sock"
  fi
}

assert_php_build_room() {
  local memory disk
  memory="$(awk '/^(MemAvailable|SwapFree):/ { sum += $2 } END { print int(sum / 1024) }' "${PHP_MEMINFO:-/proc/meminfo}")"
  disk="$(df -Pm -- "$EL_SOURCE_BUILD_DIR" | awk 'NR == 2 { print $4 }')"
  ((memory >= PHP_BUILD_MEMORY_MB)) || die "PHP 5.4 needs $PHP_BUILD_MEMORY_MB MB of free memory to build and this server has $memory MB."
  ((disk >= PHP_BUILD_DISK_MB)) || die "PHP 5.4 needs $PHP_BUILD_DISK_MB MB of free disk space to build and this server has $disk MB."
  # One compiler for each processor, as long as each has its memory.
  PHP_JOBS=$((memory / PHP_BUILD_MEMORY_MB))
  ((PHP_JOBS <= $(nproc))) || PHP_JOBS="$(nproc)"
}

fetch_php_sources() {
  local folder="$1"
  mkdir -- "$folder/php" "$folder/pcre" "$folder/opcache" "$folder/timezonedb"
  fetch_el_source "$PHP_URL" "$PHP_SHA256" "$folder/php" \
    && fetch_el_source "$PCRE_URL" "$PCRE_SHA256" "$folder/pcre" \
    && fetch_el_source "$OPCACHE_URL" "$OPCACHE_SHA256" "$folder/opcache" \
    && fetch_el_source "$TIMEZONES_URL" "$TIMEZONES_SHA256" "$folder/timezonedb" \
    || die "The sources of PHP 5.4 could not be fetched or verified."
}

# Enterprise Linux 10 has the library in an enabled repository, its headers only in a disabled one of the same signer.
fetch_mcrypt_headers() {
  [[ "$PHP_PACKAGE" == php54-php-fpm && ! -e /usr/include/mcrypt.h ]] || return 0
  dnf -q -y --enablerepo=remi install libmcrypt-devel > /dev/null || die "The headers of mcrypt could not be installed."
}

patch_php_sources() {
  local folder="$1" name
  for name in security libraries openssl parsers; do
    patch -d "$folder/php" -p1 --fuzz=0 --no-backup-if-mismatch --silent < "$PHP_SOURCE_FOLDER/$name.patch" \
      || die "The change $name.patch does not fit the source of PHP 5.4."
  done
  patch -d "$folder/opcache" -p1 --fuzz=0 --no-backup-if-mismatch --silent < "$PHP_SOURCE_FOLDER/opcache.patch" \
    || die "The change opcache.patch does not fit the source of OPcache."
  # Newer than what they are generated from, or make would generate them again with the tools of this system.
  sed -n 's|^+++ b/||p' "$PHP_SOURCE_FOLDER/parsers.patch" | (cd "$folder/php" && xargs touch)
  mv -- "$folder/opcache" "$folder/php/ext/opcache"
  mv -- "$folder/timezonedb" "$folder/php/ext/timezonedb"
}

# Systems stopped shipping this library, and PHP 5.4 knows no other one.
build_pcre() {
  (
    cd "$1/pcre" \
      && CFLAGS="-O2 -fPIC -fstack-protector-strong -D_FORTIFY_SOURCE=2" ./configure --disable-shared --disable-cpp \
        --enable-utf --enable-unicode-properties > "$1/pcre.log" 2>&1 \
      && make -j "$PHP_JOBS" libpcre.la >> "$1/pcre.log" 2>&1
  ) || die "PCRE could not be built: $(tail -n 3 "$1/pcre.log")"
  mkdir -p -- "$1/private/include" "$1/private/$PHP_LIBRARIES"
  cp -- "$1/pcre/pcre.h" "$1/private/include/"
  cp -- "$1/pcre/.libs/libpcre.a" "$1/private/$PHP_LIBRARIES/"
}

# PHP 5.4 asks programs that ICU and FreeType no longer install, and looks for libcurl and libsystemd by older names.
write_build_helpers() {
  local folder="$1/private" library
  mkdir -p -- "$folder/bin"
  cat > "$folder/bin/icu-config" << 'HELPER'
#!/bin/sh
for argument; do
  case "$argument" in
    --version) pkg-config --modversion icu-uc ;;
    --prefix) echo /usr ;;
    --cppflags-searchpath) pkg-config --cflags icu-uc icu-io icu-i18n ;;
    --ldflags*) pkg-config --libs icu-uc icu-io icu-i18n ;;
  esac
done
HELPER
  printf '#!/bin/sh\nexec pkg-config "$@" freetype2\n' > "$folder/bin/freetype-config"
  printf '#!/bin/sh\nexec /usr/bin/curl-config "$@"\n' > "$folder/bin/curl-config"
  chmod 0755 -- "$folder"/bin/*
  library="$(pkg-config --variable=includedir libcurl)"
  ln -s -- "$library/curl" "$folder/include/curl"
  library="$(pkg-config --variable=libdir libcurl)"
  ln -s -- "$library/libcurl.so" "$folder/$PHP_LIBRARIES/libcurl.so"
  ln -s -- "$library/libsystemd.so" "$folder/$PHP_LIBRARIES/libsystemd-daemon.so"
}

# The dialect and the switches keep today's compilers from refusing, or from optimising away, what this code relies on.
configure_php() {
  local private="$1/private" module
  local flags="-O2 -fcommon -fwrapv -fno-strict-aliasing -fstack-protector-strong -D_FORTIFY_SOURCE=2 -w"
  # shellcheck disable=SC2054 # the commas are part of the options
  local options=(
    "--build=$(gcc -dumpmachine)" --prefix=/usr "--with-libdir=$PHP_LIBRARIES" --localstatedir=/var
    "--with-config-file-path=$PHP_CONFIG" "--with-config-file-scan-dir=$PHP_SCAN"
    --enable-fpm --with-fpm-systemd --disable-cgi --enable-cli --without-pear --disable-phar --disable-rpath
    --with-openssl=/usr "--with-pcre-regex=$private" "--with-pcre-dir=$private" --with-zlib --with-libxml-dir=/usr
    --with-iconv --with-gettext --enable-calendar --enable-ftp --enable-sockets
    --enable-sysvsem --enable-sysvshm --enable-sysvmsg --enable-shmop
    --with-mysql=shared,mysqlnd --with-mysqli=shared,mysqlnd --with-pdo-mysql=shared,mysqlnd "--with-mysql-sock=$PHP_MYSQL_SOCKET"
    --with-gd=shared --with-jpeg-dir=/usr --with-png-dir=/usr --with-zlib-dir=/usr "--with-freetype-dir=$private" --enable-gd-native-ttf
    --enable-intl=shared "--with-icu-dir=$private" --enable-mbstring=shared --with-onig=/usr "--with-curl=shared,$private"
    --with-mcrypt=shared,/usr --with-sqlite3=shared,/usr --with-pdo-sqlite=shared,/usr
  )
  for module in bcmath exif fileinfo soap zip; do
    options+=("--enable-$module=shared")
  done
  (
    cd "$1/php" || exit
    export PATH="$private/bin:$PATH" EXTENSION_DIR="$PHP_MODULE_DIR"
    export CFLAGS="$flags -std=gnu99 -fpermissive" CXXFLAGS="$flags -std=gnu++17 -DU_USING_ICU_NAMESPACE=1"
    export CPPFLAGS="-DU_DEFINE_FALSE_AND_TRUE=1" LDFLAGS="-L$private/$PHP_LIBRARIES -Wl,-z,relro -Wl,--exclude-libs,ALL"
    ./configure "${options[@]}" > "$1/configure.log" 2>&1
  ) || die "PHP 5.4 could not be configured: $(tail -n 3 "$1/configure.log")"
}

compile_php() {
  local folder="$1/php" name
  # shellcheck disable=SC2054 # the commas are part of the options
  local flags=(-shared -fPIC -O2 -std=gnu99 -fcommon -fwrapv -fno-strict-aliasing -fpermissive -fstack-protector-strong
    -D_FORTIFY_SOURCE=2 -w -Wl,-z,relro -I. -Imain -IZend -ITSRM -Iext/date/lib)
  make -C "$folder" -j "$PHP_JOBS" > "$1/make.log" 2>&1 || die "PHP 5.4 could not be built: $(grep -m 3 -E 'error: |undefined reference|\*\*\*' "$1/make.log" || tail -n 3 "$1/make.log")"
  # The release does not hold these two, so its configure does not know them.
  (
    cd "$folder" && rm -- ext/opcache/shared_alloc_win32.c \
      && gcc "${flags[@]}" -DHAVE_SHM_IPC -DHAVE_SHM_MMAP_ANON -DHAVE_SHM_MMAP_ZERO -DHAVE_SHM_MMAP_POSIX -DHAVE_MPROTECT -DHAVE_FLOCK_LINUX \
        -DCOMPILE_DL_OPCACHE -Iext/opcache -o modules/opcache.so ext/opcache/*.c ext/opcache/Optimizer/zend_optimizer.c -lrt \
      && gcc "${flags[@]}" -DCOMPILE_DL_TIMEZONEDB -o modules/timezonedb.so ext/timezonedb/timezonedb.c
  ) > "$1/modules.log" 2>&1 || die "The opcode cache or the time zones could not be built: $(tail -n 3 "$1/modules.log")"
  for name in opcache "${PHP_MODULES[@]}"; do
    [[ -s "$folder/modules/$name.so" ]] || die "PHP 5.4 was built without its module $name."
  done
}

# What the package holds. Its php.ini is the one the release advises, except where noted.
stage_php() {
  local source="$1/php" root="$1/root" name zone where
  install -D -m 0755 -- "$source/sapi/cli/php" "$root$PHP_CLI"
  install -D -m 0755 -- "$source/sapi/fpm/php-fpm" "$root$PHP_FPM"
  install -d -m 0755 -- "$root$PHP_MODULE_DIR" "$root$PHP_SCAN"
  install -m 0755 -- "$source"/modules/*.so "$root$PHP_MODULE_DIR/"
  if [[ "$PHP_PACKAGE" == php54-php-fpm ]]; then
    # The short name that the packaged versions have there too.
    install -d -m 0755 -- "$root/usr/bin"
    ln -s -- "$PHP_CLI" "$root/usr/bin/php54"
  fi
  strip --strip-unneeded -- "$root$PHP_CLI" "$root$PHP_FPM" "$root$PHP_MODULE_DIR"/*.so
  # PHP 5.4 warns on every page that uses a date when no time zone is set.
  zone="$(readlink -f /etc/localtime)"
  zone="${zone#*/zoneinfo/}"
  [[ -f "/usr/share/zoneinfo/$zone" ]] || zone="UTC"
  sed -e "s|^;date.timezone =\$|date.timezone = $zone|" \
    "$source/php.ini-production" > "$root$PHP_CONFIG/php.ini"
  printf '[global]\nerror_log = /var/log/php54-fpm.log\n' > "$root$PHP_CONFIG/php-fpm.conf"
  where="$root$PHP_SCAN/"
  if [[ "$PHP_PACKAGE" == php5.4-fpm ]]; then
    # phpenmod links these for each program that is registered here.
    where="$root/etc/php/5.4/mods-available/"
    install -D -m 0644 -- /dev/null "$root/usr/lib/php/5.4/sapi/fpm"
  fi
  mkdir -p -- "$where"
  for name in opcache "${PHP_MODULES[@]}"; do
    if [[ "$PHP_PACKAGE" == php5.4-fpm ]]; then zone="$name.ini"; else zone="20-$name.ini"; fi
    if [[ "$name" == opcache ]]; then
      printf '; priority=10\nzend_extension=%s/opcache.so\n' "$PHP_MODULE_DIR" > "$where${zone/20-/10-}"
    else
      printf '; priority=20\nextension=%s.so\n' "$name" > "$where$zone"
    fi
  done
  where="$root/usr/share/doc/$PHP_PACKAGE"
  install -D -m 0644 -- "$source/LICENSE" "$where/LICENSE"
  install -m 0644 -- "$1/pcre/LICENCE" "$where/LICENSE.pcre"
  install -m 0644 -- "$PHP_SOURCE_FOLDER/SOURCES.md" "$where/SOURCES.md"
  # The agent compares it with the build of the installed release.
  printf '%s\n' "$PHP_SOURCE_VERSION" > "$where/build"
  find "$root" -type f ! -perm -0100 -exec chmod 0644 -- {} +
}

# The programs answer before anything is packed, with every module. None reads the settings on this server: those of a
# version that was removed stay, and name modules that are gone.
assert_php_runs() {
  local root="$1/root" ini="$1/check" loaded name
  # Root's PHP would load libraries from the folder of the build, which is gone and which others could make again.
  loaded="$(readelf -d -- "$root$PHP_CLI" "$root$PHP_FPM" "$root$PHP_MODULE_DIR"/*.so)" || die "The programs of PHP 5.4 could not be read."
  ! grep -E '\((RPATH|RUNPATH)\)' <<< "$loaded" >&2 || die "PHP 5.4 was built with a folder of its own for libraries."
  mkdir -- "$ini"
  { echo "extension_dir=$root$PHP_MODULE_DIR"; echo "zend_extension=$root$PHP_MODULE_DIR/opcache.so"; printf 'extension=%s.so\n' "${PHP_MODULES[@]}"; } > "$ini/all.ini"
  loaded="$(PHP_INI_SCAN_DIR="$ini" "$root$PHP_CLI" -n -v 2>&1)" && [[ "$loaded" == "PHP 5.4.45 "* ]] || die "PHP 5.4 was built but does not run: $loaded"
  loaded="$(PHP_INI_SCAN_DIR="$ini" "$root$PHP_CLI" -c "$ini/all.ini" -m 2>&1)" || die "PHP 5.4 was built but does not run: $loaded"
  for name in openssl pcre "Zend OPcache" "${PHP_MODULES[@]}"; do
    grep -qixF -- "$name" <<< "$loaded" || die "PHP 5.4 does not load its module $name: ${loaded:0:400}"
  done
  loaded="$(PHP_INI_SCAN_DIR="$ini" "$root$PHP_FPM" -n -v 2>&1)" && [[ "$loaded" == "PHP 5.4.45 "* ]] || die "$PHP_FPM was built but does not run: ${loaded:0:400}"
}

pack_deb() {
  local root="$1/root" out="$2" depends
  mkdir -p -- "$1/debian" "$root/DEBIAN"
  printf 'Source: %s\n\nPackage: %s\nArchitecture: any\n' "$PHP_PACKAGE" "$PHP_PACKAGE" > "$1/debian/control"
  depends="$(cd "$1" && find root -type f -perm -0100 -print0 | xargs -0 dpkg-shlibdeps -O 2> shlibs.log)" || die "The libraries of PHP 5.4 could not be read: $(tail -n 3 "$1/shlibs.log")"
  cat > "$root/DEBIAN/control" << CONTROL
Package: $PHP_PACKAGE
Version: $PHP_SOURCE_VERSION
Architecture: $(dpkg --print-architecture)
Maintainer: xPanel <root@localhost>
Section: php
Priority: optional
Installed-Size: $(du -sk -- "$root" | cut -f1)
Depends: php-common, ${depends#shlibs:Depends=}
Description: PHP 5.4 with FPM, built on this server
 Built from the release 5.4.45 with the security fixes of later versions.
 PHP 5.4 has no updates of its own any more; use it for old sites only.
CONTROL
  (cd "$root" && find etc -type f -printf '/%p\n') > "$root/DEBIAN/conffiles"
  # On an update the switches of the administrator stay as they are.
  cat > "$root/DEBIAN/postinst" << 'SCRIPT'
#!/bin/sh
set -e
if [ "$1" = configure ] && [ -z "$2" ]; then
  for ini in /etc/php/5.4/mods-available/*.ini; do
    phpenmod -v 5.4 -s fpm "$(basename "$ini" .ini)"
  done
fi
SCRIPT
  cat > "$root/DEBIAN/postrm" << 'SCRIPT'
#!/bin/sh
set -e
if [ "$1" = purge ]; then
  rm -rf /etc/php/5.4/fpm/conf.d /var/lib/php/modules/5.4 /var/log/php54-fpm.log
fi
SCRIPT
  chmod 0755 -- "$root/DEBIAN/postinst" "$root/DEBIAN/postrm"
  dpkg-deb --root-owner-group --build -- "$root" "$out" > /dev/null
}

pack_rpm() {
  local root="$1/root" out="$2"
  cat > "$1/package.spec" << SPEC
%global debug_package %{nil}
%global _build_id_links none
%global __brp_mangle_shebangs %{nil}
%global __provides_exclude_from ^$PHP_MODULE_DIR/.*$
Name: $PHP_PACKAGE
Version: ${PHP_SOURCE_VERSION%-*}
Release: ${PHP_SOURCE_VERSION#*-}
Summary: PHP 5.4 with FPM, built on this server
License: PHP-3.01
%description
Built from the release 5.4.45 with the security fixes of later versions.
PHP 5.4 has no updates of its own any more; use it for old sites only.
%install
cp -a -- "$root/." "%{buildroot}/"
%post
# The labels of the system's own folders, as the packaged versions have them.
if selinuxenabled 2> /dev/null; then
  semanage fcontext -a -e / /opt/remi/php54/root > /dev/null 2>&1 || :
  semanage fcontext -a -e /etc /etc/opt/remi/php54 > /dev/null 2>&1 || :
  restorecon -R /opt/remi/php54 /etc/opt/remi/php54 || :
fi
%files
%defattr(-,root,root,-)
/usr/bin/php54
/opt/remi/php54
%dir $PHP_CONFIG
%dir $PHP_SCAN
%config(noreplace) $PHP_CONFIG/*.*
%config(noreplace) $PHP_SCAN/*.ini
/usr/share/doc/$PHP_PACKAGE
SPEC
  rpmbuild -bb --quiet --define "_topdir $1/rpm" "$1/package.spec" > "$1/rpm.log" 2>&1 || die "The package of PHP 5.4 could not be written: $(tail -n 3 "$1/rpm.log")"
  mv -f -- "$1"/rpm/RPMS/*/*.rpm "$out"
}

# A build that ends early leaves nothing: its folder goes, and the package appears only when it is whole.
build_php() {
  local folder format=rpm out
  php_layout
  install -d -o root -g root -m 0755 -- "$EL_SOURCE_BUILD_DIR"
  exec 9> "$EL_SOURCE_BUILD_DIR/.php.lock"
  flock -n 9 || die "PHP 5.4 is being built already."
  assert_php_build_room
  folder="$EL_SOURCE_BUILD_DIR/.php"
  rm -rf -- "$folder"
  mkdir -m 0700 -- "$folder"
  # The folder above hands its group on; dpkg packs nothing from a folder that does.
  chmod g-s -- "$folder"
  # shellcheck disable=SC2064 # the folder of this run
  trap "rm -rf -- '$folder'" EXIT
  echo "Fetching and checking the sources of PHP $PHP_SOURCE_VERSION."
  fetch_php_sources "$folder"
  fetch_mcrypt_headers
  patch_php_sources "$folder"
  echo "Compiling with $PHP_JOBS at a time; this takes minutes to an hour."
  build_pcre "$folder"
  write_build_helpers "$folder"
  configure_php "$folder"
  compile_php "$folder"
  echo "Packing."
  stage_php "$folder"
  assert_php_runs "$folder"
  [[ "$PHP_PACKAGE" != php5.4-fpm ]] || format=deb
  out="$EL_SOURCE_BUILD_DIR/$PHP_PACKAGE.$format"
  "pack_$format" "$folder" "$folder/package"
  mv -f -- "$folder/package" "$out"
  echo "Built $out."
}

if [[ "${BASH_SOURCE[0]:-}" == "$0" ]]; then
  set -euo pipefail
  umask 022
  # The panel shows the last line only.
  die() {
    printf '%s\n' "${*//$'\n'/ }" >&2
    exit 1
  }
  [[ $# -eq 0 ]] || EL_SOURCE_BUILD_DIR="$1"
  build_php
fi
