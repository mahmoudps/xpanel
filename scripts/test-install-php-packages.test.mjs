import test from 'node:test'
import assert from 'node:assert/strict'
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { spawnSync } from 'node:child_process'
import { fileURLToPath } from 'node:url'

const script = fileURLToPath(new URL('./install.sh', import.meta.url))
const source = readFileSync(script, 'utf8')
const linux = { skip: process.platform !== 'linux' }
const systems = {
  jammy: 'ID=ubuntu\nVERSION_ID="22.04"\nID_LIKE=debian\nVERSION_CODENAME=jammy\n',
  ubuntu: 'ID=ubuntu\nVERSION_ID="24.04"\nID_LIKE=debian\nVERSION_CODENAME=noble\n',
  resolute: 'ID=ubuntu\nVERSION_ID="26.04"\nID_LIKE=debian\nVERSION_CODENAME=resolute\nPRETTY_NAME="Ubuntu 26.04 LTS"\n',
  bookworm: 'ID=debian\nVERSION_ID="12"\nVERSION_CODENAME=bookworm\nPRETTY_NAME="Debian GNU/Linux 12 (bookworm)"\n',
  trixie: 'ID=debian\nVERSION_ID="13"\nVERSION_CODENAME=trixie\nPRETTY_NAME="Debian GNU/Linux 13 (trixie)"\n',
  el8: 'ID="almalinux"\nVERSION_ID="8.10"\nPLATFORM_ID="platform:el8"\n',
  rocky: 'ID="rocky"\nVERSION_ID="9.5"\nID_LIKE="rhel centos fedora"\nPLATFORM_ID="platform:el9"\n',
  rocky10: 'ID="rocky"\nVERSION_ID="10.1"\nID_LIKE="rhel centos fedora"\nPLATFORM_ID="platform:el10"\n',
}

const field = (stdout, name) => (stdout.split('\n').find((l) => l.startsWith(name)) ?? '').split(':').slice(1).join(':').trim()

/** The dry run of the installer on one system (a name above or os-release text), with one first PHP version unless it is the default. */
function dryRun(t, system, php, ...options) {
  const dir = mkdtempSync(join(tmpdir(), 'install-php-'))
  t.after(() => rmSync(dir, { recursive: true, force: true }))
  writeFileSync(join(dir, 'os-release'), systems[system] ?? system)
  const args = [script, '--dry-run', `--os-release=${join(dir, 'os-release')}`, ...(php ? [`--php=${php}`] : []), ...options]
  const run = spawnSync('bash', args, { encoding: 'utf8' })
  const all = field(run.stdout, 'Package List').split(/\s+/).filter(Boolean)
  return {
    status: run.status,
    stderr: run.stderr,
    php: field(run.stdout, 'PHP Version'),
    sources: field(run.stdout, 'Repository Sources'),
    bootstrap: field(run.stdout, 'Bootstrap Packages').split(/\s+/),
    all,
    packages: all.filter((p) => /php/.test(p)),
  }
}

// Mirrors `php_packages` in rust/crates/xpanel-os: json is a package below 8.0, opcache below 8.5,
// and Remi's zip is a PECL build below 8.6.
const cases = [
  ['ubuntu', '5.6', ['php5.6-json', 'php5.6-opcache', 'php5.6-zip'], []],
  ['ubuntu', '8.3', ['php8.3-opcache', 'php8.3-zip'], ['php8.3-json']],
  ['ubuntu', '8.5', ['php8.5-zip'], ['php8.5-json', 'php8.5-opcache']],
  ['bookworm', '5.6', ['php5.6-json', 'php5.6-opcache', 'php5.6-zip'], []],
  ['trixie', '8.6', ['php8.6-zip'], ['php8.6-json', 'php8.6-opcache']],
  ['resolute', '5.6', ['php5.6-json', 'php5.6-opcache', 'php5.6-zip'], []],
  ['resolute', '8.5', ['php8.5-fpm', 'php8.5-zip'], ['php8.5-opcache']],
  ['el8', '5.6', ['php56-php-pecl-jsonc', 'php56-php-pecl-libsodium', 'php56-php-pecl-zip'], ['php56-php-json', 'php56-php-sodium']],
  ['el8', '7.1', ['php71-php-json', 'php71-php-pecl-libsodium'], ['php71-php-sodium']],
  ['el8', '8.3', ['php83-php-sodium'], ['php83-php-json', 'php83-php-pecl-libsodium']],
  ['rocky', '7.4', ['php74-php-json', 'php74-php-opcache', 'php74-php-pecl-zip'], ['php74-php-zip']],
  ['rocky', '8.5', ['php85-php-pecl-zip'], ['php85-php-json', 'php85-php-opcache']],
  ['rocky', '8.6', ['php86-php-zip'], ['php86-php-json', 'php86-php-opcache', 'php86-php-pecl-zip']],
]

for (const [system, php, wanted, absent] of cases) {
  test(`the installer asks ${system} for the packages PHP ${php} has`, linux, (t) => {
    const run = dryRun(t, system, php)
    assert.equal(run.status, 0, run.stderr)
    for (const name of wanted) assert.ok(run.packages.includes(name), `${name} is missing from ${run.packages.join(' ')}`)
    for (const name of absent) assert.ok(!run.packages.includes(name), `${name} does not exist for PHP ${php}`)
  })
}

test('the installer refuses a PHP version the system cannot build', linux, (t) => {
  const old = dryRun(t, 'rocky', '5.6')
  assert.equal(old.status, 1)
  assert.match(old.stderr, /PHP 5\.6 is not built for this system: its package source builds PHP 7\.4 to 8\.6/)
  const unknown = dryRun(t, 'ubuntu', '9.0')
  assert.equal(unknown.status, 1)
  assert.match(unknown.stderr, /--php takes a version from 5\.6 to 8\.6/)
  for (const system of ['resolute', 'trixie']) assert.equal(dryRun(t, system).php, '8.3')
})

// Mirrors `apt_profile_for_os` in rust/crates/xpanel-os: where PHP comes from, the mail packages
// every release installs, which systems still ship Webalizer, and the dig package every release has.
test('each Debian-family system takes PHP, mail and statistics from its own archives', linux, (t) => {
  const noble = dryRun(t, 'ubuntu', '', '--with-mail', '--with-dns')
  assert.equal(noble.status, 0, noble.stderr)
  assert.equal(noble.sources, 'universe ppa:ondrej/php')
  assert.ok(noble.bootstrap.includes('software-properties-common'))
  assert.ok(noble.all.includes('webalizer') && noble.all.includes('dovecot-core'))

  const bookworm = dryRun(t, 'bookworm', '', '--with-mail', '--with-dns')
  assert.equal(bookworm.status, 0, bookworm.stderr)
  assert.equal(bookworm.sources, 'https://packages.sury.org/php/ bookworm')
  assert.ok(!bookworm.bootstrap.includes('software-properties-common'))
  for (const name of ['debsuryorg-archive-keyring', 'webalizer', 'dovecot-core', 'bind9-dnsutils']) {
    assert.ok(bookworm.all.includes(name), `${name} is missing from ${bookworm.all.join(' ')}`)
  }
  assert.ok(!bookworm.all.includes('dnsutils'))

  for (const [system, sources] of [['resolute', 'universe https://packages.sury.org/php/ resolute'], ['trixie', 'https://packages.sury.org/php/ trixie']]) {
    const run = dryRun(t, system, '', '--with-dns')
    assert.equal(run.status, 0, run.stderr)
    assert.equal(run.sources, sources)
    assert.ok(!run.all.includes('webalizer'), `${system} ships no webalizer`)
    // Sury's suite for Ubuntu 26.04 has no keyring package.
    assert.equal(run.all.includes('debsuryorg-archive-keyring'), system === 'trixie')
    const mail = dryRun(t, system, '', '--with-mail')
    assert.equal(mail.status, 0, mail.stderr)
    for (const name of ['postfix', 'dovecot-core', 'dovecot-sieve', 'dovecot-fts-xapian']) {
      assert.ok(mail.all.includes(name), `${name} is missing on ${system}`)
    }
  }
})

// Mirrors `render_dovecot_auth_conf` and `render_dovecot_mailbox_conf`: the Dovecot 2.4 of Ubuntu
// 26.04 and Debian 13 reads named databases and %{...} variables.
test('the installer writes Dovecot settings in the syntax each system reads', linux, () => {
  const render = (syntax, fn) => {
    // the function's lines up to the next function: its Dovecot blocks close at column one
    const body = `awk -v f='${fn}() {' '$0 == f { p = 1 } p && $0 != f && /^[a-z_]+\\(\\) \\{$/ { exit } p' "$1"`
    const run = spawnSync('bash', ['-c', `eval "$(${body})"; DOVECOT_SYNTAX=${syntax} ${fn}`, 'render', script], { encoding: 'utf8' })
    assert.equal(run.status, 0, run.stderr)
    return run.stdout
  }
  assert.match(render('unnamed', 'render_dovecot_mailboxes'), /\n  args = username_format=%Lu \/etc\/dovecot\/xpanel\/domains\/%Ld\.passwd\n[^]*vsz_limit = 0\n/)
  assert.match(render('unnamed', 'render_dovecot_auth'), /\ndisable_plaintext_auth = yes\n[^]*auth_username_format = %Lu\n/)
  const named = render('named', 'render_dovecot_mailboxes')
  assert.match(named, /\npassdb passwd-file \{\n  passwd_file_path = \/etc\/dovecot\/xpanel\/domains\/%\{user \| domain \| lower\}\.passwd\n/)
  assert.match(named, /\n  vsz_limit = unlimited\n/)
  assert.doesNotMatch(named, /%L|driver =|args =/)
  assert.match(render('named', 'render_dovecot_auth'), /\nauth_allow_cleartext = no\nauth_mechanisms = plain login\nauth_username_format = %\{user \| lower\}\n/)
})

test('the installer refuses Debian and Ubuntu releases it does not install on', linux, (t) => {
  for (const [osRelease, refusal] of [
    ['ID=debian\nVERSION_ID="11"\nVERSION_CODENAME=bullseye\n', /Unsupported Debian version '11' \(supported: 12, 13\)/],
    ['ID=debian\nVERSION_ID="13"\nVERSION_CODENAME=bookworm\n', /Codename 'bookworm' does not match VERSION_ID '13'/],
    ['ID=ubuntu\nVERSION_ID="25.10"\nVERSION_CODENAME=questing\n', /Unsupported Ubuntu version '25\.10' \(supported: 22\.04, 24\.04, 26\.04\)/],
  ]) {
    const run = dryRun(t, osRelease, '')
    assert.equal(run.status, 1)
    assert.match(run.stderr, refusal)
  }
})

test('only a system that takes PHP from Sury gets that repository added later', linux, (t) => {
  const noble = dryRun(t, 'ubuntu', '', '--add-php-repository')
  assert.equal(noble.status, 1)
  assert.match(noble.stderr, /The PHP repository is added as root, on Debian and Ubuntu 26\.04 only\./)
})

// The Software center runs these on a server that was installed without the service.
test('a service is added as root, by its name, with the packages, settings and ports of a new install', linux, (t) => {
  for (const service of ['mail', 'ftp']) {
    const run = dryRun(t, 'ubuntu', '', `--add-service=${service}`)
    assert.equal(run.status, 1)
    assert.match(run.stderr, /A service is added as root only\./)
  }
  assert.match(dryRun(t, 'ubuntu', '', '--add-service=dns').stderr, /Unknown service: dns/)
  const text = readFileSync(script, 'utf8')
  assert.match(text, /\nPACKAGES\+=\("\$\{SERVICE_PACKAGES\[@\]\}"\)\n/)
  const job = text.slice(text.indexOf('|| die "A service is added as root only."'))
  assert.match(job, /^[^]*?\n  PACKAGES=\("\$\{SERVICE_PACKAGES\[@\]\}"\)\n[^]*?\n    install_local_mail\n[^]*?ufw allow "\$port\/tcp"[^]*?\n  exit 0\nfi\n/)
})

// Jammy builds libmodsecurity3 but no libnginx-mod-http-modsecurity (jammy, -updates, -security and
// ppa:ondrej/php read on 2026-12-21); `assert_modsecurity_packaged` in rust/crates/xpanel-os agrees.
test('the installer refuses ModSecurity on Ubuntu 22.04 before anything is installed', linux, (t) => {
  const jammy = dryRun(t, 'jammy', '8.3', '--with-modsecurity')
  assert.equal(jammy.status, 1)
  assert.match(jammy.stderr, /ModSecurity for nginx is not packaged for Ubuntu 22\.04/)
  assert.equal(jammy.all.length, 0, 'no package list is planned')
  assert.equal(dryRun(t, 'jammy', '8.3').status, 0)
  const noble = dryRun(t, 'ubuntu', '8.3', '--with-modsecurity')
  assert.equal(noble.status, 0, noble.stderr)
  assert.ok(noble.all.includes('libnginx-mod-http-modsecurity'))
})

// EPEL 9 builds nginx-mod-modsecurity; EPEL 8 and 10 do not (read on 2026-12-31).
test('the installer refuses ModSecurity on Enterprise Linux 8 and 10 before anything is installed', linux, (t) => {
  for (const [system, major] of [['el8', 8], ['rocky10', 10]]) {
    const refused = dryRun(t, system, '8.3', '--with-modsecurity')
    assert.equal(refused.status, 1)
    assert.match(refused.stderr, new RegExp(`ModSecurity for nginx is not packaged for Enterprise Linux ${major}\\.`))
    assert.equal(refused.all.length, 0, 'no package list is planned')
    assert.equal(dryRun(t, system, '8.3').status, 0)
  }
  const nine = dryRun(t, 'rocky', '8.3', '--with-modsecurity')
  assert.equal(nine.status, 0, nine.stderr)
  assert.ok(nine.all.includes('nginx-mod-modsecurity'))
})

const packageJob = source.match(/^if \[\[ "\$PACKAGE_JOB" -eq 1 \]\]; then\n[\s\S]*?\n  exit 0\nfi\n/m)?.[0]

const offeredSitesPhp = source.match(/^offered_sites_php\(\) \{\n[\s\S]*?\n\}\n/m)?.[0]

test('the package job before a conversion installs PHP and only downloads the rest', linux, () => {
  assert.ok(packageJob && offeredSitesPhp, 'the package job is missing from install.sh')
  const stub = `set -euo pipefail
OS_FAMILY=debian PACKAGE_JOB=1 INSTALL_AHEAD="$INSTALL" PHP_VERSION=8.3 PACKAGES=(nginx php8.3-fpm php8.3-cli php-pear) SITES_PHP=(php5.6-fpm php5.6-none "$@")
${offeredSitesPhp}leave_out_held_packages() { echo held; }
SCRIPT_DIR=/release/scripts UNREAD_SOURCES=""
download_debs() { echo "download $*"; }
fetch_server_settings() { echo settings; }
see_after_removal() { AFTER_REMOVAL=(--without-the-old); }
mktemp() { echo /after; }
systemctl() { return 5; }
systemd-run() { echo "build \${*: -2}"; [[ "$*" == *" --property=TemporaryFileSystem=/usr/local "* ]]; }
rm() { :; }
id() { echo 0; }
die() { echo "$1" >&2; exit 1; }
finish_package_change() { echo finish; }
add_package_sources() { echo sources; }
ensure_kernel_quota_format() { echo kernel; }
apt-cache() { while [[ "$1" != -- ]]; do shift; done; shift; for name in "$@"; do [[ "$name" == *-none || "$name" == php5.4-* ]] || echo " $name | 1.0 | http://archive.example"; done; }
apt_get() { if [[ " $* " == *" -s "* ]]; then [[ "$*" != *gmagick*imagick* ]]; else echo "$*"; fi; }
`
  const run = (install, ...ahead) => {
    const run = spawnSync('bash', ['-c', stub + packageJob, 'job', ...ahead], { encoding: 'utf8', env: { ...process.env, INSTALL: install } })
    assert.equal(run.status, 0, run.stderr)
    return run.stdout.trim().split('\n')
  }
  const job = (...ahead) => run('1', ...ahead)
  const before = ['finish', 'sources', 'kernel', 'held']
  const rest = (...php) => [['download install -y --no-install-recommends nginx php8.3-fpm php8.3-cli php-pear', ...php].join(' ')]
  const php = ['php5.6-fpm', 'php8.3-cli', 'php8.3-fpm']
  assert.deepEqual(job(), [...before, `install -y --no-install-recommends ${php.join(' ')}`, ...rest(...php), 'settings'])
  // PHP 5.4 is in no source: it is built between the packages it needs and the ones only downloaded.
  const folder = '/var/lib/xpanel-inplace/php-build'
  assert.deepEqual(job('gcc', 'php5.4-fpm').slice(5), [
    `build /release/scripts/php-source/build.sh ${folder}`,
    `install -y --no-install-recommends ${folder}/php5.4-fpm.deb`,
    ...rest('gcc', ...php),
    'settings',
  ])
  // Beside servers that come from packages nothing is installed. Of two builds that exclude each other the first comes.
  assert.deepEqual(run('0'), [...before, ...rest('php5.6-fpm'), 'settings'])
  assert.deepEqual(run('0', 'php5.6-imagick', 'php5.6-gmagick').slice(4), [...rest('php5.6-fpm', 'php5.6-gmagick'), 'settings'])
})

test('on Enterprise Linux the package job also installs what the source builds need, whatever the old panel keeps out', linux, () => {
  const stub = `set -euo pipefail
OS_FAMILY=rhel INSTALL_AHEAD="$INSTALL" PACKAGE_JOB=1 PHP_VERSION=8.3 PHP_COMPACT=83 BUILD_PACKAGES=(make gcc) SITES_PHP=(php56-php-fpm)
PACKAGES=(httpd php-fpm php83-php-fpm make gcc)
id() { echo 0; }
die() { echo "$1" >&2; exit 1; }
add_dnf_sources() { echo sources; }
ensure_kernel_quota_format() { echo kernel; }
build_el_webalizer_ahead() { echo webalizer; }
fetch_el_sources_ahead() { echo source; }
fetch_server_settings() { echo settings; }
see_after_removal() { AFTER_REMOVAL=(--without-the-old); }
mktemp() { echo /after; }
rm() { :; }
dnf_command() { echo "$*"; }
`
  const job = (install) => {
    const run = spawnSync('bash', ['-c', stub + packageJob], { encoding: 'utf8', env: { ...process.env, INSTALL: install } })
    assert.equal(run.status, 0, run.stderr)
    return run.stdout.trim().split('\n')
  }
  const fetch = 'install -y --without-the-old --disableexcludes=all --setopt=install_weak_deps=False --setopt=keepcache=True --downloadonly'
  const fetched = `${fetch} httpd php-fpm php83-php-fpm make gcc`
  assert.deepEqual(job('0'), ['kernel', 'sources', fetched, `${fetch} --skip-broken php56-php-fpm`, 'settings', 'source'])
  assert.deepEqual(job('1'), [
    'kernel', 'sources',
    'install -y --disableexcludes=all --setopt=install_weak_deps=False --skip-broken make gcc php83-php-fpm php56-php-fpm',
    fetched, 'settings', 'source', 'webalizer',
  ])
})

test('packages are fetched for the server without the old panel: its records and sources stay out, and nothing of the server changes', linux, (t) => {
  const see = source.match(/^see_after_removal\(\) \{\n[\s\S]*?\n\}\n/m)?.[0]
  assert.ok(see, 'see_after_removal is missing from install.sh')
  const dir = mkdtempSync(join(tmpdir(), 'after-removal-'))
  t.after(() => rmSync(dir, { recursive: true, force: true }))
  const records = ['web', 'web-common', 'kept'].map((name) => `Package: ${name}\nArchitecture: all\nStatus: install ok installed\nDescription: a\n web\n`).join('\n')
    + '\nPackage: web\nArchitecture: i386\nStatus: install ok installed\n'
  const run = spawnSync('bash', ['-c', `set -euo pipefail
mkdir ${dir}/apt ${dir}/after; touch ${dir}/apt/old.list ${dir}/apt/own.sources; printf '%s' "$RECORDS" > ${dir}/status
OS_FAMILY=debian PACKAGES_REMOVE=(web) PACKAGES_GONE=(web) SOURCES_GONE=(/etc/apt/sources.list.d/old.list)
apt_get() { if [[ " $* " == *' -s '* ]]; then echo 'Remv web [1]'; fi; }
download_debs() { CHECKED_DEBS=(); }
dpkg() { echo amd64; }
${source.match(/^project_apt_removal\(\) \{\n[\s\S]*?\n\}\n/m)[0]}
${see.replaceAll('/etc/apt/sources.list.d/.', `${dir}/apt/.`).replaceAll('/var/lib/dpkg/status', `${dir}/status`)}
see_after_removal ${dir}/after
grep ^Package ${dir}/after/status; ls ${dir}/after/sources; ls ${dir}/apt; printf '%s\n' "\${AFTER_REMOVAL[@]}" | grep =`],
  { encoding: 'utf8', env: { ...process.env, RECORDS: records } })
  assert.equal(run.status, 0, run.stderr)
  assert.deepEqual(run.stdout.trim().split('\n'), [
    'Package: web-common', 'Package: kept', 'Package: web', 'own.sources', 'old.list', 'own.sources',
    `Dir::State::status=${dir}/after/status`, `Dir::Etc::sourceparts=${dir}/after/sources`, 'Dir::Cache::pkgcache=', 'Dir::Cache::srcpkgcache=',
  ])
})

// A local copy: repository exercises apt's real resolver and archive cache without system package lists.
function removal(t, scenario) {
  const root = mkdtempSync(join(tmpdir(), 'xpanel-apt-'))
  t.after(() => rmSync(root, { recursive: true, force: true }))
  const functions = ['see_after_removal', 'project_apt_removal', 'download_debs'].map(name =>
    source.match(new RegExp('^' + name + '\\(\\) \\{\\n[\\s\\S]*?\\n\\}\\n', 'm'))[0],
  ).join('\n').replaceAll('/etc/apt/sources.list.d/.', '"$PWD/etc/apt/sources.list.d/."')
    .replaceAll('/var/lib/dpkg/status', '"$PWD/var/lib/dpkg/status"')
  const fixture = String.raw`set -euo pipefail
export LC_ALL=C APT_CONFIG="$PWD/apt.conf"
mkdir -p etc/apt/{apt.conf.d,preferences.d,sources.list.d,trusted.gpg.d} var/lib/{apt/lists/partial,dpkg/updates} cache/partial after repo pkg/DEBIAN
chmod 755 pkg/DEBIAN
printf 'Dir "%s";\nDir::State::status "%s/var/lib/dpkg/status";\nAPT::Sandbox::User "";\n' "$PWD" "$PWD" > apt.conf
printf 'deb [trusted=yes] copy:%s/repo ./\n' "$PWD" > etc/apt/sources.list
arch=$(dpkg --print-architecture)
control() { printf 'Package: %s\nVersion: 1.0\nArchitecture: %s\nMaintainer: Test <test@example.test>\nDescription: sample\n%s\n' "$1" "$arch" "$2"; }
installed() { control "$1" "$2"; printf 'Status: install ok installed\n\n'; }
OS_FAMILY=debian PACKAGES_REMOVE=(old-mta) PACKAGES_GONE=(old-mta) SOURCES_GONE=()
PACKAGE_DOWNLOADS=$PWD/cache after=$PWD/after
apt_get() { apt-get -o Dir::Cache::archives="$PACKAGE_DOWNLOADS" "$@"; }
die() { echo "$*" >&2; exit 1; }
{
  installed old-mta 'Provides: mail-transport-agent'
  installed kept 'Section: mail'
  if [[ $1 == unrelated ]]; then installed damaged 'Depends: absent'; fi
  for i in {1..7}; do
    # Older apt resolvers need the preferred provider named before the virtual package.
    if ((i == 1)); then dependency="replacement | mail-transport-agent"; else dependency=client-$((i-1)); fi
    installed "client-$i" "Depends: $dependency"
    if [[ $1 == chain ]]; then PACKAGES_GONE+=("client-$i"); fi
  done
} >var/lib/dpkg/status
cp var/lib/dpkg/status before
: >repo/Packages
if [[ $1 == provider || $1 == missing ]]; then
  control replacement 'Provides: mail-transport-agent' >pkg/DEBIAN/control
  dpkg-deb --build pkg repo/replacement.deb >/dev/null
  {
    cat pkg/DEBIAN/control
    printf 'Filename: replacement.deb\nSize: %s\nSHA256: %s\n\n' "$(stat -c%s repo/replacement.deb)" "$(sha256sum <repo/replacement.deb | cut -d' ' -f1)"
  } >repo/Packages
fi
apt_get -qq update
if [[ $1 == missing ]]; then rm repo/replacement.deb; fi
`
  const verify = String.raw`
see_after_removal "$PWD/after"
if [[ $1 == provider ]]; then
  cmp repo/replacement.deb "cache/replacement_1.0_$arch.deb"
  mv repo hidden
  apt_get -y -q --no-download --allow-change-held-packages --download-only remove old-mta >/dev/null
fi
grep '^Package: ' after/status
`
  const result = spawnSync('bash', ['-c', fixture + functions + verify, 'projection', scenario], { cwd: root, encoding: 'utf8' })
  assert.deepEqual(readFileSync(join(root, 'var/lib/dpkg/status')), readFileSync(join(root, 'before')))
  return result
}

const apt = { skip: process.platform !== 'linux' || spawnSync('apt-get', ['--version']).status !== 0 }

test('a provider is cached for offline removal and seven dependent packages stay installed', apt, (t) => {
  const result = removal(t, 'provider')
  assert.equal(result.status, 0, result.stderr)
  assert.deepEqual(result.stdout.match(/^Package: .*/gm), [
    'Package: kept', ...Array.from({ length: 7 }, (_, i) => 'Package: client-' + (i + 1)), 'Package: replacement',
  ])
})

test('apt removes the entire dependency chain only when the snapshot covers every removal', apt, (t) => {
  const taken = removal(t, 'chain')
  assert.equal(taken.status, 0, taken.stderr)
  assert.deepEqual(taken.stdout.match(/^Package: .*/gm), ['Package: kept'])
  const drift = removal(t, 'drift')
  assert.notEqual(drift.status, 0)
  assert.match(drift.stderr, /differ from the snapshot/)
})

test('an unrelated unmet dependency and an unavailable replacement each stop the conversion', apt, (t) => {
  const broken = removal(t, 'unrelated')
  assert.notEqual(broken.status, 0)
  assert.match(broken.stderr, /absent|unmet dependencies/i)
  const missing = removal(t, 'missing')
  assert.notEqual(missing.status, 0)
  assert.match(missing.stderr, /replacement\.deb/)
})

test('Webalizer built ahead lies in the folder of the in-place engine, and a failed build ends nothing', linux, (t) => {
  const dir = mkdtempSync(join(tmpdir(), 'webalizer-ahead-'))
  t.after(() => rmSync(dir, { recursive: true, force: true }))
  const builds = readFileSync(fileURLToPath(new URL('./el-source-builds.sh', import.meta.url)), 'utf8')
  const ahead = builds.match(/^EL_WEBALIZER_AHEAD=[\s\S]*?\n\}\n/m)?.[0].replace('/var/lib/xpanel-inplace', dir)
  assert.ok(ahead, 'build_el_webalizer_ahead is missing')
  const build = (body) => spawnSync('bash', ['-c', `set -euo pipefail
EL_WEBALIZER_BINARY=/usr/bin/webalizer EL_SOURCE_BUILD_DIR=/var/lib/xpanel/source-builds
install_el_webalizer() { ${body}; }
${ahead}
build_el_webalizer_ahead; echo "then $EL_WEBALIZER_BINARY"; ls ${dir}`], { encoding: 'utf8' })
  const built = build('mkdir -p "$EL_SOURCE_BUILD_DIR"; echo built > "$EL_WEBALIZER_BINARY"')
  assert.deepEqual([built.status, built.stdout], [0, 'then /usr/bin/webalizer\nwebalizer\n'], built.stderr)
  const failed = build('false; echo built > "$EL_WEBALIZER_BINARY"')
  assert.deepEqual([failed.status, failed.stdout], [0, 'then /usr/bin/webalizer\n'], failed.stderr)
})

test('a source build of the agent leaves its version, so a later update of its package is noticed', () => {
  const job = source.match(/^if \[\[ -n "\$EL_SOURCE_BUILD" \]\]; then\n[\s\S]*?\nfi\n/m)?.[0] ?? ''
  for (const [name, bound] of [['webalizer', ''], ['awstats', ''], ['fts-xapian', ' dovecot']]) {
    assert.ok(job.includes(`${name}) install_el_${name.replace('-', '_')}; record_el_source_build ${name}${bound} ;;`), name)
  }
})
