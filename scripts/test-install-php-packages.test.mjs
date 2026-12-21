import test from 'node:test'
import assert from 'node:assert/strict'
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { spawnSync } from 'node:child_process'
import { fileURLToPath } from 'node:url'

const script = fileURLToPath(new URL('./install.sh', import.meta.url))
const linux = { skip: process.platform !== 'linux' }
const systems = {
  jammy: 'ID=ubuntu\nVERSION_ID="22.04"\nID_LIKE=debian\nVERSION_CODENAME=jammy\n',
  ubuntu: 'ID=ubuntu\nVERSION_ID="24.04"\nID_LIKE=debian\nVERSION_CODENAME=noble\n',
  rocky: 'ID="rocky"\nVERSION_ID="9.5"\nID_LIKE="rhel centos fedora"\nPLATFORM_ID="platform:el9"\n',
}

/** The dry run of the installer on one system with one first PHP version. */
function dryRun(t, system, php, ...options) {
  const dir = mkdtempSync(join(tmpdir(), 'install-php-'))
  t.after(() => rmSync(dir, { recursive: true, force: true }))
  writeFileSync(join(dir, 'os-release'), systems[system])
  const run = spawnSync('bash', [script, '--dry-run', `--os-release=${join(dir, 'os-release')}`, `--php=${php}`, ...options], { encoding: 'utf8' })
  const line = run.stdout.split('\n').find((l) => l.startsWith('Package List')) ?? ''
  const names = line.split(/\s+/).filter(Boolean)
  return { status: run.status, stderr: run.stderr, packages: names.filter((p) => /php/.test(p)), names }
}

// Mirrors `php_packages` in rust/crates/xpanel-os: json is a package below 8.0, opcache below 8.5,
// and Remi's zip is a PECL build below 8.6.
const cases = [
  ['ubuntu', '5.6', ['php5.6-json', 'php5.6-opcache', 'php5.6-zip'], []],
  ['ubuntu', '8.3', ['php8.3-opcache', 'php8.3-zip'], ['php8.3-json']],
  ['ubuntu', '8.5', ['php8.5-zip'], ['php8.5-json', 'php8.5-opcache']],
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
})

// Jammy builds libmodsecurity3 but no libnginx-mod-http-modsecurity (jammy, -updates, -security and
// ppa:ondrej/php read on 2026-12-21); `assert_modsecurity_packaged` in rust/crates/xpanel-os agrees.
test('the installer refuses ModSecurity on Ubuntu 22.04 before anything is installed', linux, (t) => {
  const jammy = dryRun(t, 'jammy', '8.3', '--with-modsecurity')
  assert.equal(jammy.status, 1)
  assert.match(jammy.stderr, /ModSecurity for nginx is not packaged for Ubuntu 22\.04/)
  assert.equal(jammy.names.length, 0, 'no package list is planned')
  assert.equal(dryRun(t, 'jammy', '8.3').status, 0)
  const noble = dryRun(t, 'ubuntu', '8.3', '--with-modsecurity')
  assert.equal(noble.status, 0, noble.stderr)
  for (const name of ['libnginx-mod-http-modsecurity', 'modsecurity-crs']) assert.ok(noble.names.includes(name), name)
})
