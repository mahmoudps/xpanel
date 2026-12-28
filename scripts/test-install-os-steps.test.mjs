import test from 'node:test'
import assert from 'node:assert/strict'
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { spawn, spawnSync } from 'node:child_process'
import { once } from 'node:events'
import { fileURLToPath } from 'node:url'

const source = readFileSync(fileURLToPath(new URL('./install.sh', import.meta.url)), 'utf8')
const step = source.match(/^os_systemd_step\(\) \{\n[\s\S]*?\n\}\n/m)?.[0]
const held = source.match(/^package_held_daemons\(\) \{\n[\s\S]*?\n\}\n/m)?.[0]
const assigned = source.match(/^assigned_address\(\) \{.*\}\n/m)?.[0]

/** Runs the installer's systemd step against a systemctl that logs its calls and says whether `failed.service` failed. */
function run(verb, unit, failed) {
  const stub = `systemctl() { echo "$*" >> "$LOG"; [[ "$1" != is-failed ]] || [[ "$4" == failed.service && -n "${failed ? 1 : ''}" ]]; }`
  const script = `LOG=$(mktemp); ${stub}\n${step}\nos_systemd_step ${verb} ${unit}; rc=$?; cat "$LOG"; rm -f "$LOG"; exit $rc`
  const out = spawnSync('bash', ['-c', script], { encoding: 'utf8' })
  return { status: out.status, calls: out.stdout.trim().split('\n').filter(Boolean) }
}

test('the installer clears a failed state only where the unit failed', { skip: process.platform !== 'linux' }, () => {
  assert.ok(step, 'os_systemd_step is missing from install.sh')
  // systemd refuses reset-failed on a unit that is not loaded, as lighttpd stays masked through the package install.
  assert.deepEqual(run('reset-failed', 'lighttpd.service', false), { status: 0, calls: ['is-failed --quiet -- lighttpd.service'] })
  assert.deepEqual(run('reset-failed', 'failed.service', true), {
    status: 0,
    calls: ['is-failed --quiet -- failed.service', 'reset-failed -- failed.service'],
  })
  assert.deepEqual(run('disable', 'lighttpd.service', false), { status: 0, calls: ['disable -- lighttpd.service'] })
})

/** Lists the daemons the installer keeps masked through the package install, given the units that run. */
function heldDaemons(active) {
  const stub = `systemctl() { [[ "$1 $2" == "is-active --quiet" && " ${active.join(' ')} " == *" $4 "* ]]; }`
  const out = spawnSync('bash', ['-c', `${stub}\n${held}\npackage_held_daemons`], { encoding: 'utf8' })
  return out.stdout.trim().split('\n').filter(Boolean)
}

test('the package install holds back the daemons that do not run yet', { skip: process.platform !== 'linux' }, () => {
  assert.ok(held, 'package_held_daemons is missing from install.sh')
  // A fresh install: apache2 would start on port 80, which nginx already holds, and stay failed.
  assert.deepEqual(heldDaemons([]), ['apache2.service', 'lighttpd.service', 'redis-server.service'])
  // A resumed install: the running apache2 stays free, so a package upgrade restarts it.
  assert.deepEqual(heldDaemons(['apache2.service', 'redis-server.service']), ['lighttpd.service'])
  // The mask is lifted before a failed install stops the script.
  assert.match(source, /mapfile -t held_daemons < <\(package_held_daemons\)\n.*mask --runtime -- "\$\{held_daemons\[@\]\}".*\n(?:\s*#.*\n)*\s*package_status=0\n\s*apt_get install -y --no-install-recommends (?:-o Dpkg::Options::=--force-conf(?:def|old|miss) ){3}\\\n\s*"\$\{PACKAGES\[@\]\}" \|\| package_status=\$\?\n.*unmask --runtime -- "\$\{held_daemons\[@\]\}".*\n\s*\(\(package_status == 0\)\) \|\| die /)
})

test('a new server-wide Redis stays off, and one the server had before stays as it was', { skip: process.platform !== 'linux' }, () => {
  const before = source.match(/^ {2}new_redis=1\n.*\n/m)?.[0]
  const after = source.match(/^ {2}if \(\(new_redis\)\); then .*\n/m)?.[0]
  assert.ok(before && after, 'install.sh does not look at the server-wide Redis')
  assert.ok(source.indexOf(before) < source.indexOf('mapfile -t held_daemons') && source.indexOf(after) > source.indexOf('((package_status == 0))'))
  const calls = (known) => {
    const stub = `systemctl() { if [[ "$1" == cat ]]; then return ${known ? 0 : 1}; fi; echo "$*"; }`
    return spawnSync('bash', ['-c', `set -e\n${stub}\n${before}${after}`], { encoding: 'utf8' }).stdout.trim()
  }
  assert.equal(calls(false), 'disable -- redis-server.service')
  assert.equal(calls(true), '')
})

const bootstrap = readFileSync(fileURLToPath(new URL('./xpanel-install.sh', import.meta.url)), 'utf8')
const [waiting, waitingToo] = [source, bootstrap].map((text) => text.match(/^package_command\(\) \{\n[\s\S]*?\n\}\n\napt_get\(\) \{\n.*\n\}\n/m)?.[0])
const holds = process.platform === 'linux' && ['apt-get', 'python3'].every((tool) => spawnSync('sh', ['-c', `command -v ${tool}`]).status === 0)

/** Runs apt_get, with a limit of `limit` seconds, on an apt folder of its own whose `lock` another program holds for `held` seconds. */
async function lockedApt(lock, held, limit, args) {
  const script = `set -euo pipefail
root=$(mktemp -d); trap 'rm -rf "$root"' EXIT
mkdir -p "$root"/etc/apt/{apt.conf.d,preferences.d,sources.list.d,trusted.gpg.d} "$root"/var/{lib/apt/lists,cache/apt/archives,lib/dpkg}/partial "$root"/var/lib/dpkg/updates
touch "$root/var/lib/dpkg/status"
printf 'Dir "%s";\nDir::State::status "%s/var/lib/dpkg/status";\nAPT::Sandbox::User "";\n' "$root" "$root" > "$root/apt.conf"
export APT_CONFIG="$root/apt.conf"
python3 -c 'import fcntl,sys,time
f = open(sys.argv[1], "a"); fcntl.lockf(f, fcntl.LOCK_EX); print("held", flush=True); time.sleep(float(sys.argv[2]))' "$root/${lock}" ${held} > "$root/holder" &
until [[ -s "$root/holder" ]]; do sleep 0.05; done
${waiting.replaceAll('600', String(limit)).replace('sleep 5', 'sleep 0.2')}
status=0; apt_get ${args} || status=$?
kill %1 2> /dev/null || true
exit $status`
  const shell = spawn('bash', ['-c', script])
  let said = ''
  for (const stream of [shell.stdout, shell.stderr]) stream.on('data', (text) => { said += text })
  const [status] = await once(shell, 'close')
  return { status, said }
}

test('a MariaDB server that was there is taken over by either path of its socket, and one at another socket is not', { skip: process.platform !== 'linux' }, (t) => {
  const provision = source.match(/^provision_mariadb_admin\(\) \{\n[\s\S]*?\n\}\n/m)?.[0]
  assert.ok(provision, 'provision_mariadb_admin is missing from install.sh')
  const dir = mkdtempSync(join(tmpdir(), 'xpanel-mariadb-'))
  t.after(() => rmSync(dir, { recursive: true, force: true }))
  const take = (named, told) => {
    const admin = join(dir, named)
    const stubs = `OS_FAMILY=debian FRESH_MARIADB=0; systemctl() { :; }; assert_root_file() { :; }; assert_root_owned_path() { :; }
      stat() { echo root:root:600:1; }; die() { echo "$*"; exit 1; }
      mariadb() { case "\${!#}" in *@@socket*) echo ${told} ;; *) echo 1 ;; esac; }`
    const out = spawnSync('bash', ['-c', `set -euo pipefail\n${stubs}\n${provision.replace('/etc/xpanel/mariadb-admin.cnf', admin)}\nprovision_mariadb_admin; provision_mariadb_admin`], { encoding: 'utf8' })
    return { status: out.status, said: out.stdout.trim(), sign: existsSync(admin) && readFileSync(admin, 'utf8') }
  }
  const taken = { status: 0, said: '', sign: '[client]\nuser=root\nprotocol=SOCKET\nsocket=/run/mysqld/mysqld.sock\n' }
  assert.deepEqual(take('own', '/run/mysqld/mysqld.sock'), taken)
  assert.deepEqual(take('older', '/var/run/mysqld/mysqld.sock'), taken)
  assert.deepEqual(take('other', '/tmp/mysql.sock'), { status: 1, said: 'MariaDB reported another socket; no administrator configuration was created.', sign: false })
})

test('both installers run every package command through the wait for its lock', () => {
  assert.ok(waiting, 'package_command is missing from install.sh')
  assert.equal(waiting, waitingToo)
  for (const text of [source, bootstrap]) {
    const direct = text.split('\n').filter((line) => /(^|[\s;(])(apt-get|dpkg-reconfigure) /.test(line) && !/^\s*#|package_command |^#|echo |die /.test(line))
    assert.deepEqual(direct, [])
  }
})

test('a package command waits for the lock of another one, says so, and ends with a reason at the limit', { skip: !holds }, async () => {
  // apt-get waits for dpkg's lock by itself, for the package lists' never.
  await Promise.all([['var/lib/dpkg/lock-frontend', 'check'], ['var/lib/apt/lists/lock', 'update']].map(async ([lock, args]) => {
    const [waited, ended] = await Promise.all([lockedApt(lock, 1.2, 20, args), lockedApt(lock, 20, 1, args)])
    assert.equal(waited.status, 0, waited.said)
    assert.match(waited.said, /Waiting for .*Could not get lock .*It is held by process \d+/)
    assert.doesNotMatch(waited.said, /still holds its lock/)
    assert.equal(ended.status, 100, ended.said)
    assert.match(ended.said, /ERROR: another package job still holds its lock after .* Run this again once it ended\./)
  }))
})

const [dnfWait, dnfWaitToo] = [source, bootstrap].map((text) => text.match(/^dnf_command\(\) \{\n[\s\S]*?\n\}\n/m)?.[0])

/** Runs dnf_command, with a limit of `limit` seconds, where pgrep finds another dnf the first `busy` times. */
function busyDnf(busy, limit) {
  const script = `set -euo pipefail
left=${busy}
pgrep() { ((left-- > 0)); }
sleep() { SECONDS=$((SECONDS + $1)); }
dnf() { echo "dnf $*"; }
${dnfWait.replaceAll('600', String(limit))}
dnf_command install -y nginx`
  return spawnSync('bash', ['-c', script], { encoding: 'utf8' })
}

test('both installers start dnf only when no other package job runs', () => {
  assert.ok(dnfWait, 'dnf_command is missing from install.sh')
  assert.equal(dnfWait, dnfWaitToo)
  for (const text of [source, bootstrap]) {
    const direct = text.replace(/^dnf_command\(\) \{\n[\s\S]*?\n\}\n/m, '').split('\n').filter((line) => /(^|[\s;(])(dnf|yum) [a-z-]/.test(line) && !/^\s*#|echo |die /.test(line))
    assert.deepEqual(direct, [])
  }
  const free = busyDnf(0, 600)
  assert.deepEqual([free.status, free.stdout, free.stderr], [0, 'dnf install -y nginx\n', ''])
  const waited = busyDnf(3, 600)
  assert.deepEqual([waited.status, waited.stdout], [0, 'dnf install -y nginx\n'])
  assert.equal(waited.stderr, 'Waiting for another package job to end: dnf\n')
  const ended = busyDnf(1000, 20)
  assert.deepEqual([ended.status, ended.stdout], [1, ''])
  assert.match(ended.stderr, /ERROR: another package job still runs after .* Run this again once it ended\./)
})

test('the module built on Enterprise Linux brings its compiler, whatever services are chosen', () => {
  assert.match(source, /"rhel" && "\$APACHE_MPM" == "itk" \]\]; then\n\s*PACKAGES\+=\([^)]*\bgcc\b[^)]*\bmake\b[^)]*\)/)
})

test('a server that stays gets the settings of its own package back, and one that is not installed is left out', { skip: process.platform !== 'linux' }, () => {
  const restore = source.match(/^restore_server_settings\(\) \{\n[\s\S]*?^\}\n/m)?.[0]
  assert.ok(restore, 'restore_server_settings is missing from install.sh')
  const root = mkdtempSync(join(tmpdir(), 'xpanel-server-settings-'))
  try {
    const script = `set -euo pipefail
OS_FAMILY=debian
mkdir -p ${root}/etc/postfix ${root}/etc/dovecot/private ${root}/etc/powerdns ${root}/etc/mysql/mariadb.conf.d ${root}/usr/share/postfix
touch ${root}/etc/powerdns/pdns.conf ${root}/etc/dovecot/private/dovecot.pem; echo dist > ${root}/usr/share/postfix/master.cf.dist
die() { echo "die $*"; exit 1; }
install() { cp -- "\${@: -2:1}" "\${@: -1}"; }
debconf-set-selections() { cat > /dev/null; }
dpkg-query() { case "$*" in *dovecot*) printf 'ii  dovecot-core\\nrc  dovecot-lmtpd\\nii  dovecot-imapd\\n' ;; *pure-ftpd*) echo 'rc  pure-ftpd' ;; *mysql*) printf 'ii  mysql-common\\nii  mariadb-common\\n' ;; *) echo 'ii  postfix' ;; esac; }
apt_get() { echo "\${UCF_FORCE_CONFFMISS:-} $*"; case "$*" in *dovecot*) touch ${root}/etc/dovecot/dovecot.conf ;; *) touch ${root}/etc/mysql/mariadb.cnf ;; esac; }
package_command() { echo "$* with $(cat ${root}/etc/postfix/master.cf)"; touch ${root}/etc/postfix/main.cf; }
${restore.replaceAll(/(?<=[\s'"])\/(etc|usr)\//g, `${root}/$1/`)}
restore_server_settings
restore_server_settings`
    const run = spawnSync('bash', ['-c', script], { encoding: 'utf8' })
    assert.equal(run.status, 0, run.stdout + run.stderr)
    assert.deepEqual(run.stdout.trim().split('\n'), [
      '1 install -y --no-install-recommends --reinstall -o Dpkg::Options::=--force-confmiss -o Dpkg::Options::=--force-confold dovecot-core dovecot-imapd',
      '1 install -y --no-install-recommends --reinstall -o Dpkg::Options::=--force-confmiss -o Dpkg::Options::=--force-confold mysql-common mariadb-common',
      'dpkg-reconfigure --frontend=noninteractive postfix with dist'
    ])
  } finally {
    rmSync(root, { recursive: true, force: true })
  }
})

test('the log folder has the permissions of a boot once the packages are in', () => {
  const set = source.indexOf('\nsystemd-tmpfiles --create --prefix=/var/log || die ')
  assert.ok(set > source.lastIndexOf('dnf_command install -y --setopt=install_weak_deps=False "${PACKAGES[@]}"'))
  assert.ok(set > source.indexOf('--no-install-recommends -o Dpkg::Options::=--force-confdef'))
})

test('the package install leaves out what is held at its version, and gives Pure-FTPd the program its scripts call', () => {
  assert.match(source, /PACKAGES\+=\(pure-ftpd update-inetd\)/)
  const leave = source.match(/^leave_out_held_packages\(\) \{\n[\s\S]*?^\}\n/m)?.[0]
  assert.ok(leave, 'install.sh does not read the held packages')
  const left = (rows) => spawnSync('bash', ['-c', `set -euo pipefail
PACKAGES=(nginx mariadb-server acl) PACKAGES_AHEAD=(mariadb-server)
dpkg-query() { printf '${rows}'; }
${leave}
leave_out_held_packages
echo "\${PACKAGES[*]}\${PACKAGES_AHEAD[*]/#/, }"`], { encoding: 'utf8' }).stdout.trim()
  assert.equal(left('ii  nginx\\nhi  mariadb-server\\nhn  acl\\n'), 'nginx acl')
  assert.equal(left('ii  nginx\\n'), 'nginx mariadb-server acl, mariadb-server')
})

test('the DNS address check accepts an address the server holds, however much ip prints after it', { skip: process.platform !== 'linux' }, () => {
  assert.ok(assigned, 'assigned_address is missing from install.sh')
  // ip prints the held address first, then more than a pipe holds once grep has already found it.
  const ip = `ip() { printf '1: lo    inet 127.0.0.1/8 scope host lo\\n2: eth0    inet 192.0.2.10/24 brd 192.0.2.255 scope global eth0\\n'; sleep 0.3; for i in $(seq 4000); do printf '3: eth0    inet6 2001:db8::%x/64 scope global\\n' "$i"; done; }`
  const check = (address) => spawnSync('bash', ['-c', `set -euo pipefail\n${ip}\n${assigned}\nassigned_address ${address}`]).status
  assert.equal(check('192.0.2.10'), 0)
  assert.equal(check('2001:db8::fa0'), 0)
  assert.equal(check('192.0.2.1'), 1)
  assert.equal(check('192.0.2.100'), 1)
})

test('the SELinux rules name the runtime folder as the policy of the system does', { skip: process.platform !== 'linux' }, () => {
  const step = source.match(/^selinux_runtime_root\(\) \{\n[\s\S]*?\n\}\n/m)?.[0]
  assert.ok(step, 'selinux_runtime_root is missing from install.sh')
  const root = (aliases) => spawnSync('bash', ['-c', `set -euo pipefail\n${step}\nselinux_runtime_root <(printf '${aliases}')`], { encoding: 'utf8' }).stdout.trim()
  assert.equal(root('# aliases\\n/run /var/run\\n/run/lock /var/lock\\n'), '/var/run')
  assert.equal(root('# aliases\\n/var/run /run\\n/var/lock /run/lock\\n'), '/run')
  // No rule goes round the step.
  assert.doesNotMatch(source, /semanage fcontext .*["']\/(?:var\/)?run\//)
})

test('a repeated install takes over the DNS files its stopped run left, and nobody else\'s', { skip: process.platform !== 'linux' }, () => {
  const steps = ['render_empty_named_catalog', 'package_file_untouched', 'stopped_install_dns'].map((name) => source.match(new RegExp(`^${name}\\(\\) \\{\\n[\\s\\S]*?\\n\\}\\n`, 'm'))?.[0])
  steps.push(source.match(/^own_pdns_config\(\) \{.*\}\n/m)?.[0])
  assert.ok(steps.every(Boolean), 'a DNS step is missing from install.sh')
  const root = mkdtempSync(join(tmpdir(), 'xpanel-stopped-dns-'))
  try {
    const own = "echo '# Managed by xPanel fresh BIND installation v1.' > pdns.conf"
    const accepts = (change, family = 'debian') => spawnSync('bash', ['-c', `set -euo pipefail
rm -rf ${root}/*; mkdir -p ${root}/var/lib/xpanel ${root}/etc/powerdns/pdns.d ${root}/etc/powerdns/xpanel.d; cd ${root}/etc/powerdns
OS_FAMILY=${family}
echo vendor | tee pdns.conf > pdns.d/bind.conf
dpkg-query() { case "$*" in -S*pdns.conf) echo "pdns-server: x" ;; -S*bind.conf) echo "pdns-backend-bind:amd64: x" ;; -W*) for f in pdns.conf pdns.d/bind.conf; do echo " ${root}/etc/powerdns/$f $(echo vendor | md5sum | cut -d' ' -f1)"; done ;; *) return 1 ;; esac; }
rpm() { [[ "\${*: -1}" == */pdns.conf ]] || return 1; case "$*" in *ALGO*) echo -n 8 ;; *) echo "\${*: -1} $(echo vendor | sha256sum | cut -d' ' -f1)" ;; esac; }
${steps.join('\n').replaceAll(/(?<=\s)\/(etc|var)\//g, `${root}/$1/`)}
${change}
stopped_install_dns`]).status === 0
    // Stopped after the packages, between the two files, and after both; a backup of an earlier step is not read.
    assert.ok(accepts(''))
    assert.ok(accepts('rm -r pdns.d', 'rhel'))
    assert.ok(accepts(`cp pdns.conf pdns.conf.bak.1; ${own}`))
    assert.ok(accepts(`${own}; render_empty_named_catalog > named.conf.xpanel-zones`))
    // No earlier run, an edited or added file, a link, or a catalog with a zone: someone's DNS.
    assert.ok(!accepts(`rmdir ${root}/var/lib/xpanel`))
    assert.ok(!accepts('echo launch=gmysql >> pdns.conf'))
    assert.ok(!accepts('rm -r pdns.d; echo launch=gmysql >> pdns.conf', 'rhel'))
    assert.ok(!accepts('echo launch=gmysql > pdns.d/mysql.conf'))
    assert.ok(!accepts(`${own}; echo allow-axfr-ips=192.0.2.1 > xpanel.d/peers.conf`))
    assert.ok(!accepts('mv pdns.conf ../mine; ln -s ../mine pdns.conf'))
    assert.ok(!accepts(`${own}; { render_empty_named_catalog; echo 'zone "example.test" { type master; };'; } > named.conf.xpanel-zones`))
  } finally {
    rmSync(root, { recursive: true, force: true })
  }
})

test('another entry for the PHP repository is switched off, for apt refuses two keys for one address', { skip: process.platform !== 'linux' }, (t) => {
  const steps = source.match(/^render_without_sury_php\(\) \{\n[\s\S]*?^switch_off_other_sury_php\(\) \{\n[\s\S]*?\n\}\n/m)?.[0]
  assert.ok(steps, 'switch_off_other_sury_php is missing from install.sh')
  assert.ok(source.indexOf('  switch_off_other_sury_php\n') < source.indexOf('  write_config "$SURY_PHP_SOURCES"'))
  const apt = mkdtempSync(join(tmpdir(), 'install-sury-'))
  t.after(() => rmSync(apt, { recursive: true, force: true }))
  mkdirSync(join(apt, 'sources.list.d'))
  const php = 'deb [arch=amd64 signed-by=/usr/share/keyrings/sury-keyring.gpg] https://packages.sury.org/php/ resolute main\n'
  const others = '# deb https://packages.sury.org/php/ resolute main\ndeb https://packages.sury.org/apache2/ resolute main\n'
  const entry = (path, suites, more = '') => `Types: deb\nURIs: https://packages.sury.org/${path}/\nSuites: ${suites}\nComponents: main\n${more}Signed-By:\n -----BEGIN PGP PUBLIC KEY BLOCK-----\n .\n -----END PGP PUBLIC KEY BLOCK-----\n`
  const files = {
    'sources.list': [others, others],
    'sources.list.d/php.list': [php, `# ${php}`],
    'sources.list.d/web.list': [others + php, `${others}# ${php}`],
    'sources.list.d/sury.sources': [
      `# PHP\n${entry('php', 'resolute')}\n\n${entry('apache2', 'resolute')}`,
      `# PHP\n${entry('php', 'resolute')}Enabled: no\n\n\n${entry('apache2', 'resolute')}`,
    ],
    'sources.list.d/on.sources': [entry('php', 'noble resolute', 'enabled: yes\n'), entry('php', 'noble resolute', 'Enabled: no\n')],
    'sources.list.d/off.sources': [entry('php', 'resolute', 'Enabled: no\n'), entry('php', 'resolute', 'Enabled: no\n')],
    // Without a last line end, as an editor may leave it.
    'sources.list.d/noble.sources': [entry('php', 'noble').trimEnd(), entry('php', 'noble').trimEnd()],
    // The installer's own file is written right after, with a copy of what was there.
    'sources.list.d/php.sources': [entry('php', 'resolute'), entry('php', 'resolute')],
  }
  for (const [name, [text]] of Object.entries(files)) writeFileSync(join(apt, name), text)
  const stub = 'write_config() { "$2" > "$1.new"; mv "$1.new" "$1"; }'
  const script = `set -euo pipefail\nSURY_CODENAME=resolute SURY_PHP_URI=x BACKUP_STAMP=y SURY_PHP_SOURCES=$1/sources.list.d/php.sources\n${stub}\n${steps}\nswitch_off_other_sury_php > /dev/null; printf '%s\n' "\${SWITCHED_SOURCES[@]##*/}"`
  const run = spawnSync('bash', ['-c', script, 'install', apt], { encoding: 'utf8' })
  assert.deepEqual([run.status, run.stdout.trim().split('\n').sort(), run.stderr], [0, ['on.sources', 'php.list', 'sury.sources', 'web.list'], ''])
  for (const [name, [, wanted]] of Object.entries(files)) assert.equal(readFileSync(join(apt, name), 'utf8'), wanted, name)
})
