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
  for (const name of ['libnginx-mod-http-modsecurity', 'modsecurity-crs']) assert.ok(noble.all.includes(name), name)
})

test('the package job before a conversion installs PHP and only downloads the rest', linux, () => {
  const block = source.match(/^if \[\[ "\$PACKAGE_JOB" -eq 1 \]\]; then\n[\s\S]*?\n  exit 0\nfi\n/m)?.[0]
  assert.ok(block, 'the package job is missing from install.sh')
  const stub = `set -euo pipefail
OS_FAMILY=debian PACKAGE_JOB=1 PHP_VERSION=8.3 PACKAGES=(nginx php8.3-fpm php8.3-cli php-pear) PACKAGES_AHEAD=(php5.6-fpm php5.6-none)
leave_out_held_packages() { echo held; }
id() { echo 0; }
die() { echo "$1" >&2; exit 1; }
finish_package_change() { echo finish; }
add_package_sources() { echo sources; }
ensure_kernel_quota_format() { echo kernel; }
apt-cache() { shift 2; for name in "$@"; do [[ "$name" == *-none ]] || echo " $name | 1.0 | http://archive.example"; done; }
apt_get() { echo "$*"; }
`
  const run = spawnSync('bash', ['-c', stub + block], { encoding: 'utf8' })
  assert.equal(run.status, 0, run.stderr)
  assert.deepEqual(run.stdout.trim().split('\n'), [
    'finish', 'sources', 'kernel', 'held',
    'install -y --no-install-recommends php5.6-fpm php8.3-cli php8.3-fpm',
    'install -y --no-install-recommends --download-only nginx php8.3-fpm php8.3-cli php-pear',
  ])
})
