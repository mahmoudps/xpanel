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

/** How every package is installed: a settings file of the server stays, and a missing one is laid down. */
const installDebs = source.match(/^install_debs\(\) \{\n[\s\S]*?\n\}\n/m)?.[0]

test('the package install holds back the daemons that do not run yet', { skip: process.platform !== 'linux' }, () => {
  assert.ok(held, 'package_held_daemons is missing from install.sh')
  // A fresh install: apache2 would start on port 80, which nginx already holds, and stay failed.
  assert.deepEqual(heldDaemons([]), ['apache2.service', 'lighttpd.service', 'redis-server.service'])
  // A resumed install: the running apache2 stays free, so a package upgrade restarts it.
  assert.deepEqual(heldDaemons(['apache2.service', 'redis-server.service']), ['lighttpd.service'])
  // The mask is lifted before a failed install stops the script.
  assert.match(source, /mapfile -t held_daemons < <\(package_held_daemons\)\n.*mask --runtime -- "\$\{held_daemons\[@\]\}".*\n(?:\s*#.*\n)*\s*package_status=0\n\s*install_debs "\$\{PACKAGES\[@\]\}" \|\| package_status=\$\?\n.*unmask --runtime -- "\$\{held_daemons\[@\]\}".*\n\s*\(\(package_status == 0\)\) \|\| die /)
  assert.match(installDebs, /UCF_FORCE_CONFFMISS=1 apt_get install -y --no-install-recommends (?:-o Dpkg::Options::=--force-conf(?:def|old|miss) ){3}"\$@"\n/)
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
const [waiting, waitingToo] = [source, bootstrap].map((text) => text.match(/^missing_downloads\(\) \{\n[\s\S]*?\nread_package_lists\(\) \{\n[\s\S]*?\n\}\n/m)?.[0])
const holds = process.platform === 'linux' && ['apt-get', 'python3'].every((tool) => spawnSync('sh', ['-c', `command -v ${tool}`]).status === 0)

/** Runs `command`, with a limit of `limit` seconds, on an apt folder of its own whose `lock` another program holds for `held` seconds. */
async function lockedApt(lock, held, limit, command) {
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
status=0; (${command}) || status=$?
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
    const [waited, ended] = await Promise.all([lockedApt(lock, 1.2, 20, `apt_get ${args}`), lockedApt(lock, 20, 1, `apt_get ${args}`)])
    assert.equal(waited.status, 0, waited.said)
    assert.match(waited.said, /Waiting for .*Could not get lock .*It is held by process \d+/)
    assert.doesNotMatch(waited.said, /still holds its lock/)
    assert.equal(ended.status, 100, ended.said)
    assert.match(ended.said, /ERROR: another package job still holds its lock after .* Run this again once it ended\./)
  }))
})

test('a package change that seems cut off is left to the program at work, which is named at the limit', { skip: !holds }, async () => {
  const finishing = source.match(/^finish_package_change\(\) \{\n[\s\S]*?\n\}\n/m)?.[0]
  assert.ok(finishing, 'finish_package_change is missing from install.sh')
  // An unpacked package is what dpkg shows of another program's work, and of a run that was cut off.
  // The dpkg of Ubuntu 26.04 names the program that holds the lock; the ones before it say only "another process".
  const finish = (held, limit, needs = '') => lockedApt('var/lib/dpkg/lock-frontend', held, limit, `
mkdir "$root/var/lib/dpkg/info"; touch "$root/var/lib/dpkg/info/half.list"
printf '%s\\n' 'Package: half' 'Status: install ok unpacked' 'Architecture: all' 'Version: 1' 'Maintainer: a <a@a.test>' 'Description: a' ${needs && `'Depends: ${needs}'`} > "$root/var/lib/dpkg/status"
die() { echo "ERROR: $*" >&2; exit 1; }
package_held_daemons() { :; }
dpkg() { { command dpkg --admindir="$root/var/lib/dpkg" --force-not-root --log=/dev/null "$@" 2>&1 >&3 | sed 's/locked by [^ ]* process/locked by another process/' >&2; } 3>&1; }
${finishing.replaceAll('/var/lib/dpkg', '$root/var/lib/dpkg')}
finish_package_change && grep '^Status' "$root/var/lib/dpkg/status"`)
  const [waited, ended, broken] = await Promise.all([finish(1.2, 20), finish(20, 1), finish(0, 20, 'absent')])
  assert.equal(waited.status, 0, waited.said)
  assert.match(waited.said, /^Waiting for another package job to end: dpkg: error: dpkg frontend lock was locked by another process with pid \d+ \(python3\)$/m)
  assert.match(waited.said, /^Status: install ok installed$/m)
  assert.doesNotMatch(waited.said, /ERROR/)
  assert.notEqual(ended.status, 0)
  assert.match(ended.said.trim().split('\n').at(-1), /^ERROR: another package job still holds its lock after .* Run this again once it ended\. .* with pid \d+ \(python3\)$/)
  assert.doesNotMatch(ended.said, /cut off/)
  // What waiting does not mend keeps its own reason.
  assert.equal(broken.status, 1, broken.said)
  assert.equal(broken.said.trim().split('\n').at(-1), 'ERROR: dpkg could not end a package change that was cut off.')
})

/** Runs `command` where apt-get writes `errors` and ends with 100 the first `failing` times it is asked for what is not a list. */
function failingApt(failing, errors, { command = 'apt_get install --download-only php8.3-cli', lists = '' } = {}) {
  const script = `set -euo pipefail
calls=$(mktemp); trap 'rm -f "$calls"' EXIT
sleep() { echo "pause $1"; }
apt-get() {
  if [[ "$*" == *" update "* ]]; then
    echo lists; [[ -z "$LISTS" ]] || { echo "$LISTS" >&2; return 100; }
    return 0
  fi
  echo asked; echo >> "$calls"
  (($(wc -l < "$calls") > ${failing})) || { echo "$ERRORS" >&2; return 100; }
}
${waiting}
${command}`
  const run = spawnSync('bash', ['-c', script], { encoding: 'utf8', env: { ...process.env, ERRORS: errors, LISTS: lists } })
  const count = (line) => run.stdout.split('\n').filter((l) => l === line).length
  return { status: run.status, asked: count('asked'), pauses: count('pause 30'), lists: count('lists'), errors: run.stderr.trim().split('\n') }
}

/** What apt-get says of two packages its source did not give. */
const notGiven = (reason) => [...['php5.6-intl_5.6.40-109%2bubuntu24.04.1_amd64', 'php8.3-cli_8.3.37-2_amd64']
  .map((file) => `E: Failed to fetch https://archive.example/pool/main/p/php/${file}.deb  ${reason} [IP: 192.0.2.1 443]`),
'E: Unable to fetch some archives, maybe run apt-get update or try with --fix-missing?'].join('\n')

test('packages a source did not give are asked for again, and the last line says which are missing and why', { skip: process.platform !== 'linux' }, () => {
  const missing = '2 missing (503  Service Unavailable [IP: 192.0.2.1 443]): php5.6-intl, php8.3-cli'
  const came = failingApt(2, notGiven('503  Service Unavailable'))
  assert.deepEqual([came.status, came.asked, came.pauses, came.lists], [0, 3, 2, 0])
  assert.equal(came.errors[0], `Some packages did not arrive, asking again in 30 seconds: ${missing}`)
  assert.doesNotMatch(came.errors.join('\n'), /ERROR/)
  const never = failingApt(100, notGiven('503  Service Unavailable'))
  assert.deepEqual([never.status, never.asked, never.pauses], [100, 6, 5])
  assert.equal(never.errors.at(-1), `ERROR: packages did not arrive after 6 of 6 tries; run this again later, what arrived is kept. ${missing}`)
})

test('a download that stands still is ended and asked for again, and one that crawls is left alone', { skip: process.platform !== 'linux' }, async (t) => {
  const quick = waiting.replace('DOWNLOAD_SILENCE=300', 'DOWNLOAD_SILENCE=1').replaceAll('read -rt 5 -u', 'read -rt 0.2 -u')
  const run = (kind, command) => new Promise((done) => {
    const bin = mkdtempSync(join(tmpdir(), 'xpanel-silent-'))
    t.after(() => rmSync(bin, { recursive: true, force: true }))
    // "stuck" waits for ever at its first call, "dead" at each, "crawl" writes a byte now and then for longer than the limit.
    writeFileSync(join(bin, 'apt-get'), `#!/bin/bash
echo asked; exec 7<> <(:)
[[ ${kind} != stuck || ! -e ${bin}/before ]] || exit 0
: > ${bin}/before
if [[ ${kind} == crawl ]]; then for _ in {1..12}; do echo > ${bin}/part; read -rt 0.2 -u 7; done; exit 0; fi
read -rt 30 -u 7
`, { mode: 0o755 })
    const child = spawn('bash', ['-c', `set -euo pipefail\nPATH=${bin}:$PATH\n${quick}\nPACKAGE_TRIES=3\n${command}`])
    let said = ''
    for (const stream of [child.stdout, child.stderr]) stream.on('data', (part) => { said += part })
    child.on('close', (status) => done({ status, asked: said.match(/^asked$/gm)?.length, still: said.match(/^E: The download stood still, nothing arrived for 1 seconds\.$/gm)?.length ?? 0 }))
  })
  const [stuck, lists, dead, crawl, install] = await Promise.all([
    run('stuck', 'apt_get install --download-only hello'), run('stuck', 'read_package_lists'), run('dead', 'apt_get install --download-only hello'),
    run('crawl', 'apt_get install --download-only hello'), run('stuck', '(sleep 2.5; pkill -P $$ -x apt-get) & apt_get install hello'),
  ])
  assert.deepEqual(stuck, { status: 0, asked: 2, still: 1 })
  assert.deepEqual(lists, { status: 0, asked: 2, still: 1 })
  assert.deepEqual([dead.status !== 0, dead.asked, dead.still], [true, 3, 3])
  assert.deepEqual(crawl, { status: 0, asked: 1, still: 0 })
  // One that changes the server is never ended by the watch.
  assert.deepEqual([install.asked, install.still], [1, 0])
})

test('a package that was replaced at its source since the lists were read is asked for once more by new lists', { skip: process.platform !== 'linux' }, () => {
  const replaced = failingApt(1, notGiven('404  Not Found'))
  assert.deepEqual([replaced.status, replaced.asked, replaced.pauses, replaced.lists], [0, 2, 0, 1])
  // The source does not have the file by its new list either, so asking again brings nothing.
  const absent = failingApt(100, notGiven('404  Not Found'))
  assert.deepEqual([absent.status, absent.asked, absent.pauses, absent.lists], [100, 2, 0, 1])
  assert.match(absent.errors.at(-1), /^ERROR: packages did not arrive after 1 of 6 tries; .* 2 missing \(404  Not Found /)
})

test('a dead package source of another panel does not end an install, and a missing package names it', { skip: process.platform !== 'linux' }, () => {
  const unsigned = "E: The repository 'http://unsigned.example/el stable InRelease' is not signed."
  const command = 'read_package_lists; read_package_lists; apt_get install hello'
  const gone = failingApt(0, '', { command, lists: unsigned })
  assert.deepEqual([gone.status, gone.asked, gone.pauses, gone.lists], [0, 1, 0, 2])
  assert.equal(gone.errors.at(-1), 'Going on without the package sources that gave no list: 1 missing (is not signed.): unsigned.example/el')
  // One that may come back is waited for once, not at every reading.
  const away = `${unsigned}\nW: Failed to fetch http://away.example/debian/dists/stable/InRelease  Could not resolve 'away.example'`
  const unknown = failingApt(100, 'E: Unable to locate package hello', { command, lists: away })
  assert.deepEqual([unknown.status, unknown.asked, unknown.pauses, unknown.lists], [100, 1, 5, 7])
  assert.equal(unknown.errors.at(-1), 'ERROR: Unable to locate package hello These package sources gave no list: 2 missing (is not signed.): unsigned.example/el, away.example/debian')
  // Without the option apt-get ends well although a source gave nothing.
  for (const text of [source, bootstrap]) assert.match(text, /apt_get -o APT::Update::Error-Mode=any update -y/)
})

test('a package source is asked to be added as often as its packages are', { skip: process.platform !== 'linux' }, () => {
  const again = source.match(/^ask_again\(\) \{\n[\s\S]*?\n\}\n/m)?.[0]
  assert.ok(again, 'ask_again is missing from install.sh')
  const run = (failing) => spawnSync('bash', ['-c', `set -euo pipefail
PACKAGE_TRIES=4 calls=0
sleep() { echo "pause $1"; }
add() { calls=$((calls + 1)); ((calls > ${failing})); }
${again}
ask_again add one || echo "never, $calls times"`], { encoding: 'utf8' })
  assert.deepEqual([run(0).stdout, run(2).stdout], ['', 'pause 30\npause 30\n'])
  assert.match(run(9).stdout, /^(pause 30\n){3}never, 4 times\n$/)
})

test('a package file that was spoiled in the cache is found while the old panel still serves, and downloaded again', { skip: process.platform !== 'linux' }, (t) => {
  const testing = source.match(/^download_debs\(\) \{\n[\s\S]*?\n\}\n/m)?.[0]
  assert.ok(testing, 'download_debs is missing from install.sh')
  const cache = mkdtempSync(join(tmpdir(), 'xpanel-archives-'))
  t.after(() => rmSync(cache, { recursive: true, force: true }))
  const run = (arrives) => spawnSync('bash', ['-c', `set -euo pipefail
die() { echo "die $*"; exit 1; }
AFTER_REMOVAL=()
named="SHA256:$(printf whole | sha256sum | cut -d' ' -f1)"
apt_get() {
  case "$*" in
    *--print-uris*) echo "Reading"; [[ "$*" == *Acquire::ForceHash=SHA256* && ${arrives} != refused ]]; echo "'http://a.example/one.deb' one.deb 5 $named"; echo "'http://a.example/two.deb' two.deb 5 $named" ;;
    *--download-only*) if [[ ! -f ${cache}/two.deb ]]; then echo download; printf ${arrives} > ${cache}/two.deb; fi ;;
  esac
}
printf whole > ${cache}/one.deb; printf spoil > ${cache}/two.deb
PACKAGE_DOWNLOADS=${cache} after=${cache}
${testing}
download_debs install -y --no-install-recommends one two`], { encoding: 'utf8' })
  const mended = run('whole')
  assert.deepEqual([mended.status, mended.stdout, mended.stderr], [0, 'download\n', 'The package file two.deb is spoiled, downloading it again.\n'])
  const broken = run('spoil')
  assert.equal(broken.status, 1)
  assert.match(broken.stdout, /^die A package arrived spoiled twice\./m)
  // Files that could not be compared did not pass.
  assert.equal(run('refused').status, 1)
})

test('the downloads of the installation go at its end, and what the server had in the cache stays', { skip: process.platform !== 'linux' }, (t) => {
  const installing = source.match(/^ {2}install_debs "\$\{PACKAGES[\s\S]*?(?=^ {2}if \(\(new_redis\)\))/m)?.[0]
  assert.ok(installing, 'install.sh does not end its package installs before it looks at Redis')
  // The PHP versions of the sites come second, and their settings may have left with the old panel too.
  assert.equal(installing.match(/^ +install_debs /gm)?.length, 2)
  // Nothing brings a package after its folder is gone.
  const rest = source.slice(source.indexOf(installing) + installing.length).split('\nelse\n', 2)[1]
  assert.doesNotMatch(rest, /apt_get |install_debs /)
  const cache = mkdtempSync(join(tmpdir(), 'xpanel-archives-'))
  t.after(() => rmSync(cache, { recursive: true, force: true }))
  mkdirSync(join(cache, 'archives'))
  writeFileSync(join(cache, 'archives/before.deb'), '')
  const run = (status) => spawnSync('bash', ['-c', `set -euo pipefail
die() { echo "$*"; exit 1; }
systemctl() { :; }
offered_sites_php() { echo php8.1-fpm; }
apt-get() {
  local folder; folder="$(grep -o 'Dir::Cache::archives=[^ ]*' <<< "$*")"; mkdir -p "\${folder#*=}"
  touch "\${folder#*=}/\${!#}.deb"; echo "\${folder##*/} \${!#}"; return ${status}
}
PACKAGES=(nginx) held_daemons=() package_status=0
${waiting.replace('/var/cache/apt/xpanel-install', join(cache, 'xpanel-install'))}
${installDebs}
${installing}`], { encoding: 'utf8' })
  const left = () => ['archives/before.deb', 'xpanel-install/nginx.deb'].map((file) => existsSync(join(cache, file)))
  // One that is run again finds what arrived.
  assert.equal(run(100).stdout, 'xpanel-install nginx\nThe package install failed: apt-get ended with status 100.\n')
  assert.deepEqual(left(), [true, true])
  const done = run(0)
  assert.deepEqual([done.status, done.stdout], [0, 'xpanel-install nginx\nxpanel-install php8.1-fpm\n'])
  assert.deepEqual([...left(), existsSync(join(cache, 'xpanel-install'))], [true, false, false])
})

test('the quota modules come without the firmware of real devices where Ubuntu has a package that stands for it', { skip: process.platform !== 'linux' }, () => {
  const ensure = source.match(/^ensure_kernel_quota_format\(\) \{\n[\s\S]*?\n\}\n/m)?.[0]
  assert.ok(ensure, 'ensure_kernel_quota_format is missing from install.sh')
  const run = ({ installed = 'linux-image-virtual', offered = '1.0', lacks = true } = {}) => spawnSync('bash', ['-c', `set -euo pipefail
QUOTA_EXTRA_MODULES=1 RESUME_PREPARED=0 KERNEL_SNAPSHOT=""
die() { echo "die $*"; exit 1; }
bootable_kernel_releases() { echo 6.8.0-1-generic; }
kernel_lacks_quota_format() { ${lacks}; }
assert_bootable_kernel_quota_format() { echo checked; }
dpkg-query() {
  if [[ "\${!#}" == 'linux-image-virtual*' ]]; then for name in ${installed}; do [[ $name != linux-image-virtual* ]] || echo "ii  $name"; done
  elif [[ " ${installed} " == *" \${!#} "* ]]; then printf 'ii '; else return 1; fi
}
apt-cache() { if [[ "$2" == linux-firmware-minimal ]]; then printf '  Candidate: %s\n' '${offered}'; else echo '  Candidate: 6.8.0'; fi; }
apt_get() { echo "$*"; }
${ensure}
ensure_kernel_quota_format`], { encoding: 'utf8' }).stdout.trim().split('\n')
  const brings = (...names) => [`install -y --no-install-recommends ${names.join(' ')}`, 'checked']
  const modules = 'linux-modules-extra-6.8.0-1-generic'
  assert.deepEqual(run(), brings(modules, 'linux-image-extra-virtual', 'linux-firmware-minimal'))
  assert.deepEqual(run({ installed: 'linux-image-virtual-hwe-24.04', lacks: false }), brings('linux-image-extra-virtual-hwe-24.04', 'linux-firmware-minimal'))
  // Ubuntu 22.04 has no such package.
  assert.deepEqual(run({ offered: '(none)' }), brings(modules, 'linux-image-extra-virtual'))
  // The two exclude each other: a server that has the firmware keeps it.
  assert.deepEqual(run({ installed: 'linux-image-virtual linux-firmware' }), brings(modules, 'linux-image-extra-virtual'))
  // A server that has another kernel's package has its firmware by that.
  assert.deepEqual(run({ installed: 'linux-image-generic' }), brings(modules))
})

const [dnfWait, dnfWaitToo] = [source, bootstrap].map((text) => text.match(/^dnf_command\(\) \{\n[\s\S]*?\n\}\n/m)?.[0])

const dnfNeeds = 'PACKAGE_TRIES=6\nUNREAD_SOURCES=""\nDNF_LEFT_OUT=()\n'

/** Runs dnf_command, with a limit of `limit` seconds, where pgrep finds another dnf the first `busy` times. */
function busyDnf(busy, limit) {
  const script = `set -euo pipefail
left=${busy}
pgrep() { ((left-- > 0)); }
sleep() { SECONDS=$((SECONDS + $1)); }
dnf() { echo "dnf $*"; }
${dnfNeeds}${dnfWait.replaceAll('600', String(limit))}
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

test('dnf is asked again for what did not arrive, and goes on without a source that gives no list', { skip: process.platform !== 'linux' }, () => {
  const run = (body) => spawnSync('bash', ['-c', `set -euo pipefail
pgrep() { return 1; }
sleep() { echo "pause $1"; }
calls=0
${body}
${dnfNeeds}${dnfWait}
dnf_command install -y nginx`], { encoding: 'utf8' })
  const lines = (text) => text.trim().split('\n')
  const busy = run('dnf() { ((++calls > 2)) || { echo "Status code: 503 for https://a.example/x.rpm" >&2; return 1; }; echo "dnf $*"; }')
  assert.deepEqual([busy.status, lines(busy.stdout)], [0, ['pause 30', 'pause 30', 'dnf install -y nginx']])
  const list = `Curl error (6): Couldn't resolve host name for https://old.example/repodata/repomd.xml`
  const dead = run(`dnf() { [[ "$*" == *--setopt=old-panel.skip_if_unavailable=1* ]] || { printf '%s\\n' "  - ${list}" "Error: Failed to download metadata for repo 'old-panel': Cannot download repomd.xml" >&2; return 1; }; echo "dnf $*"; }`)
  assert.equal(dead.status, 0, dead.stderr)
  assert.equal(lines(dead.stdout).at(-1), 'dnf --setopt=old-panel.skip_if_unavailable=1 install -y nginx')
  assert.equal(lines(dead.stderr).at(-1), `Going on without the package source old-panel, which gave no list: ${list}`)
  // Another refusal is no matter of time.
  const refused = run('dnf() { echo "Error: Unable to find a match: nginx" >&2; return 1; }')
  assert.deepEqual([refused.status, refused.stdout, refused.stderr], [1, '', 'Error: Unable to find a match: nginx\n'])
})

test('what was fetched ahead is installed from the cache alone, whatever source of the old panel is dead', () => {
  assert.ok(source.includes('\n  dnf_with_fetched install -y --setopt=install_weak_deps=False "${PACKAGES[@]}"\n'))
  const fetched = source.match(/^dnf_with_fetched\(\) \{\n[\s\S]*?^\}\n/m)?.[0]
  assert.ok(fetched, 'dnf_with_fetched is missing from install.sh')
  const run = (ahead, cached) => spawnSync('bash', ['-c', `set -euo pipefail
PACKAGES_FETCHED=${ahead} PACKAGE_TRIES=20
dnf_command() { echo "$PACKAGE_TRIES $*"; [[ "$1" != -C ]] || return ${cached}; }
${fetched}
dnf_with_fetched install -y nginx`], { encoding: 'utf8' }).stdout.trim().split('\n')
  const cache = '3 -C --setopt=*.skip_if_unavailable=1 install -y nginx'
  assert.deepEqual(run(1, 0), [cache])
  // The sites stand still by then: a source that does not answer is left out, and the wait is short.
  assert.deepEqual(run(1, 1), [cache, '3 --setopt=*.skip_if_unavailable=1 install -y nginx'])
  assert.deepEqual(run(0, 0), ['20 install -y nginx'])
})

test('the module built on Enterprise Linux brings its compiler, whatever services are chosen', () => {
  assert.match(source, /\n  BUILD_PACKAGES=\([^)]*\bmake\b/)
  assert.match(source, /"rhel" && "\$APACHE_MPM" == "itk" \]\]; then\n[^\n]*\n\s*BUILD_PACKAGES\+=\([^)]*\bgcc\b/)
  assert.ok(source.includes('\n[[ "$OS_FAMILY" == "rhel" ]] && PACKAGES+=("${BUILD_PACKAGES[@]}")\n'))
})

const serverSettings = (name) => {
  const code = [/^SERVER_SETTINGS=[\s\S]*?\nfi\n/m, /^installed_packages\(\) \{\n[\s\S]*?^\}\n/m, new RegExp(`^${name}\\(\\) \\{\\n[\\s\\S]*?^\\}\\n`, 'm')]
    .map((part) => source.match(part)?.[0])
  assert.ok(code.every(Boolean), `${name} or what it reads is missing from install.sh`)
  return code.join('')
}
const below = (root, code) => code.replaceAll(/(?<=[\s'"])\/(etc|usr)\//g, `${root}/$1/`)

test('on Enterprise Linux a newer package lays the settings, and the same one is laid again', { skip: process.platform !== 'linux' }, () => {
  const root = mkdtempSync(join(tmpdir(), 'xpanel-server-settings-'))
  try {
    const run = spawnSync('bash', ['-c', `set -euo pipefail
OS_FAMILY=rhel
mkdir -p ${root}/etc/postfix ${root}/etc/pdns ${root}/etc/dovecot; touch ${root}/etc/postfix/main.cf
die() { echo "die $*"; exit 1; }
rpm() { [[ "$*" == *pure-ftpd* ]] || echo "\${@: -1}"; }
dnf_with_fetched() { echo "$*"; case "$*" in install*dovecot) touch ${root}/etc/dovecot/dovecot.conf ;; reinstall*pdns) touch ${root}/etc/pdns/pdns.conf ;; esac; }
${below(root, serverSettings('restore_server_settings'))}
restore_server_settings`], { encoding: 'utf8' })
    assert.equal(run.status, 0, run.stdout + run.stderr)
    assert.deepEqual(run.stdout.trim().split('\n'), [
      'install -y --setopt=install_weak_deps=False --setopt=keepcache=True dovecot',
      'install -y --setopt=install_weak_deps=False --setopt=keepcache=True pdns',
      'reinstall -y --setopt=keepcache=True pdns'
    ])
  } finally {
    rmSync(root, { recursive: true, force: true })
  }
})

test('the settings packages of the servers that stay come before the old panel stops, or the conversion does not start', { skip: process.platform !== 'linux' }, () => {
  const root = mkdtempSync(join(tmpdir(), 'xpanel-server-settings-'))
  try {
    const fetch = (family, script) => spawnSync('bash', ['-c', `set -euo pipefail
OS_FAMILY=${family} AFTER_REMOVAL=(--without-the-old) PACKAGES_GONE=(dovecot-old) PATHS_GONE=(${root}/etc/dovecot)
mkdir -p ${root}/etc/postfix ${root}/etc/dovecot ${root}/etc/pdns ${root}/etc/powerdns ${root}/etc/mysql/conf.d
touch ${root}/etc/postfix/main.cf ${root}/etc/dovecot/dovecot.conf ${root}/etc/pdns/pdns.conf ${root}/etc/powerdns/pdns.conf ${root}/etc/mysql/mariadb.cnf
die() { echo "die $*"; exit 1; }
download_debs() { echo "download $*"; }
${script}
${below(root, serverSettings('fetch_server_settings'))}
fetch_server_settings`], { encoding: 'utf8' }).stdout.trim().split('\n')
    // Dovecot's folder goes with the old panel; Pure-FTPd has no settings file now, and is not installed.
    const debian = (found) => `dpkg-query() { case "$*" in *dovecot*) printf 'ii  dovecot-core\\nii  dovecot-old\\n' ;; *pure*) ;; *) echo 'ii  other' ;; esac; }
apt_get() { [[ "$*" != *' -s '* ]] || { echo '${found}'; return; }; echo "$*"; }`
    const asked = ['download install -y --no-install-recommends --reinstall dovecot-core']
    assert.deepEqual(fetch('debian', debian('Inst dovecot-core [1] (1 a)')), asked)
    assert.match(fetch('debian', debian('')).at(-1), /^die No package source has dovecot-core .*Update the package, then start again\.$/)
    const rhel = (newer, same) => `rpm() { [[ "$*" == *pure-ftpd* ]] || echo "\${@: -1}"; }
dnf_command() { [[ "$*" != *repoquery* ]] || { echo '${newer}'; return; }; echo "$1 \${@: -1}"; [[ "$1" != reinstall ]] || return ${same}; }`
    assert.deepEqual(fetch('rhel', rhel('dovecot-2', 0)), ['install dovecot'])
    assert.deepEqual(fetch('rhel', rhel('', 0)), ['reinstall dovecot'])
    assert.match(fetch('rhel', rhel('', 1)).at(-1), /^die No package source has dovecot /)
  } finally {
    rmSync(root, { recursive: true, force: true })
  }
})

test('a server that stays gets the settings of its own package back, and one that is not installed is left out', { skip: process.platform !== 'linux' }, () => {
  const restore = serverSettings('restore_server_settings')
  // A panel that builds MariaDB itself has the package of the folder alone, which holds no mariadb.cnf.
  for (const mariadb of ['ii  mariadb-common', '']) {
    const root = mkdtempSync(join(tmpdir(), 'xpanel-server-settings-'))
    try {
      const script = `set -euo pipefail
OS_FAMILY=debian
mkdir -p ${root}/etc/postfix ${root}/etc/dovecot/private ${root}/etc/powerdns ${root}/etc/mysql/mariadb.conf.d ${root}/usr/share/postfix
touch ${root}/etc/powerdns/pdns.conf ${root}/etc/dovecot/private/dovecot.pem; echo dist > ${root}/usr/share/postfix/master.cf.dist
mkdir -p ${root}/usr/sbin; printf '#!/bin/sh\necho "certificate $*"\n' > ${root}/usr/sbin/make-ssl-cert; chmod +x ${root}/usr/sbin/make-ssl-cert
die() { echo "die $*"; exit 1; }
install() { cp -- "\${@: -2:1}" "\${@: -1}"; }
debconf-set-selections() { cat > /dev/null; }
dpkg-query() { case "$*" in *dovecot*) printf 'ii  dovecot-core\\nrc  dovecot-lmtpd\\nii  dovecot-imapd\\n' ;; *pure-ftpd*) echo 'rc  pure-ftpd' ;; *mysql-common*) echo 'ii  mysql-common' ;; *mariadb-common*) echo '${mariadb}' ;; *) echo 'ii  postfix' ;; esac; }
apt_get() { echo "\${UCF_FORCE_CONFFMISS:-} $*"; case "$*" in *dovecot*) touch ${root}/etc/dovecot/dovecot.conf ;; *mysql-common) mkdir ${root}/etc/mysql/conf.d ;; *mariadb-common) touch ${root}/etc/mysql/mariadb.cnf ;; esac; }
package_command() { echo "$* with $(cat ${root}/etc/postfix/master.cf)"; touch ${root}/etc/postfix/main.cf; }
${below(root, restore)}
restore_server_settings
restore_server_settings`
      const run = spawnSync('bash', ['-c', script], { encoding: 'utf8' })
      assert.equal(run.status, 0, run.stdout + run.stderr)
      const certificate = 'certificate generate-default-snakeoil --no-overwrite'
      const again = '1 install -y --no-install-recommends --reinstall -o Dpkg::Options::=--force-confmiss -o Dpkg::Options::=--force-confold'
      assert.deepEqual(run.stdout.trim().split('\n'), [
        certificate,
        `${again} dovecot-core dovecot-imapd`,
        `${again} mysql-common`,
        ...(mariadb ? [`${again} mariadb-common`] : []),
        'dpkg-reconfigure --frontend=noninteractive postfix with dist',
        certificate
      ])
    } finally {
      rmSync(root, { recursive: true, force: true })
    }
  }
})

test('the log folder has the permissions of a boot once the packages are in', () => {
  const set = source.indexOf('\nsystemd-tmpfiles --create --prefix=/var/log || die ')
  assert.ok(set > source.lastIndexOf('dnf_with_fetched install -y --setopt=install_weak_deps=False "${PACKAGES[@]}"'))
  assert.ok(set > source.indexOf('--no-install-recommends -o Dpkg::Options::=--force-confdef'))
})

test('the package install leaves out what is held at its version, and gives Pure-FTPd the program its scripts call', () => {
  assert.match(source, /PACKAGES\+=\(pure-ftpd update-inetd\)/)
  const leave = source.match(/^leave_out_held_packages\(\) \{\n[\s\S]*?^\}\n/m)?.[0]
  assert.ok(leave, 'install.sh does not read the held packages')
  const left = (rows) => spawnSync('bash', ['-c', `set -euo pipefail
PACKAGES=(nginx mariadb-server acl) SITES_PHP=(mariadb-server)
dpkg-query() { printf '${rows}'; }
${leave}
leave_out_held_packages
echo "\${PACKAGES[*]}\${SITES_PHP[*]/#/, }"`], { encoding: 'utf8' }).stdout.trim()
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

test('a conversion hears from the dry run what stops the install on this server, and a plain dry run asks nothing', { skip: process.platform !== 'linux' }, () => {
  const check = source.match(/^assert_kernel_preflight\(\) \{\n[\s\S]*?\n\}\n/m)?.[0]
  const asks = source.match(/^if \[\[ "\$DRY_RUN" -eq 1 \]\]; then\n(?: *#.*\n)*(.*assert_kernel_preflight)\n/m)?.[1]
  assert.ok(check && asks, 'the dry run does not check the kernel')
  const dry = (converts, major, gone = '/sys/fs/cgroup') => {
    const script = `OS_FAMILY=rhel OS_MAJOR=${major} IN_PLACE_RUN=${converts}; die() { echo "$*"; exit 1; }\n${check.replaceAll(gone, '/nowhere')}\n${asks}`
    const out = spawnSync('bash', ['-c', `set -euo pipefail\n${script}`], { encoding: 'utf8' })
    return [out.status, out.stdout.trim()]
  }
  assert.deepEqual(dry(0, 8), [0, ''])
  assert.match(dry(1, 8).join(' '), /^1 .*grubby --update-kernel=ALL/)
  assert.match(dry(1, 9).join(' '), /^1 cgroup v2 unified hierarchy/)
  assert.match(dry(1, 9, '/proc/net/if_inet6').join(' '), /^1 This kernel runs without IPv6/)
})

test('a conversion on Enterprise Linux 8 changes the streams the old panel enabled, never that of a database server', { skip: process.platform !== 'linux' }, () => {
  const block = source.match(/^ {2}if \(\(\$\{#MODULE_STREAMS\[@\]\}\)\); then\n[\s\S]*?\n {2}fi\n/m)?.[0]
  assert.ok(block, 'install.sh enables no module streams')
  const enabled = (converts, installed) => {
    const stubs = `IN_PLACE_RUN=${converts}; MODULE_STREAMS=(nginx:1.24 mariadb:10.11 postgresql:16); dnf_command() { echo "$*"; }; die() { exit 1; }
      rpm() { [[ " ${installed} " == *" \${!#} "* ]]; }`
    const out = spawnSync('bash', ['-c', `set -euo pipefail\n${stubs}\n${block}`], { encoding: 'utf8' })
    assert.equal(out.status, 0, out.stderr)
    return out.stdout.trim()
  }
  assert.equal(enabled(0, 'mariadb-server'), 'module enable -y nginx:1.24 mariadb:10.11 postgresql:16')
  assert.equal(enabled(1, ''), 'module enable -y --setopt=module_stream_switch=True nginx:1.24 mariadb:10.11 postgresql:16')
  assert.equal(enabled(1, 'mariadb-server'), 'module enable -y --setopt=module_stream_switch=True nginx:1.24 postgresql:16')
})

test('a new server gets daily security updates; a converted one and a saved choice are left alone', { skip: process.platform !== 'linux' }, () => {
  const choose = source.match(/^choose_daily_security_updates\(\) \{\n[\s\S]*?^\}/m)?.[0]
  assert.ok(choose, 'choose_daily_security_updates is missing from install.sh')
  const chosen = (converted, before) => {
    const script = `D=$(mktemp -d); F=$D/server/repair-center.json; runuser() { shift 3; "$@"; }; IN_PLACE_RUN=${converted ? 1 : 0}
${before ? `mkdir -p "$D/server"; printf '%s' '${before}' > "$F"` : ''}
${choose.replace('/var/lib/xpanel/state', '$D')}
choose_daily_security_updates; rc=$?; cat "$F" 2>/dev/null || true; rm -r "$D"; exit $rc`
    const out = spawnSync('bash', ['-ec', script], { encoding: 'utf8' })
    assert.equal(out.status, 0, out.stderr)
    return out.stdout
  }
  assert.deepEqual(JSON.parse(chosen(false)), { check: true, updates: true, folders: false, space: false })
  assert.equal(chosen(true), '')
  assert.equal(chosen(false, '{"updates":false}'), '{"updates":false}')
})
