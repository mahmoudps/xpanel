import test from 'node:test'
import assert from 'node:assert/strict'
import { chmodSync, existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, statSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { dirname, join } from 'node:path'
import { spawnSync } from 'node:child_process'
import { fileURLToPath } from 'node:url'

const script = fileURLToPath(new URL('./convert-server.sh', import.meta.url))
const linux = { skip: process.platform !== 'linux' }

const put = (root, path, content = '', mode = 0o644) => {
  mkdirSync(dirname(join(root, path)), { recursive: true })
  writeFileSync(join(root, path), content, { mode })
}
const stub = (root, path, body) => put(root, path, '#!/bin/bash\nR="$XPANEL_CONVERT_ROOT"\n' + body + '\n', 0o755)

/** A server as the converter sees it: an operating system, its tools and nothing else. */
function server(t, { os = 'ID=ubuntu\nVERSION_ID="22.04"\nPRETTY_NAME="Ubuntu 22.04.5 LTS"\n', units = [], packages = [], virt = 'none' } = {}) {
  const root = mkdtempSync(join(tmpdir(), 'convert-server-'))
  t.after(() => rmSync(root, { recursive: true, force: true }))
  put(root, 'etc/os-release', os)
  put(root, 'etc/passwd', 'root:x:0:0:root:/root:/bin/bash\n')
  put(root, 'units', units.map(u => u + '.service').join('\n') + '\n')
  put(root, 'packages', packages.join('\n') + '\n')
  put(root, 'calls.log')
  // What the survey asks the system; anything that would change it is written to calls.log.
  stub(root, 'usr/bin/systemctl', `case "$1" in
    list-unit-files|list-units) while read -r u; do for p in "$@"; do [[ -n "$u" && "$u" == $p ]] && echo "$u enabled" && break; done; done < "$R/units" ;;
    is-active) exit 0 ;;
    *) echo "systemctl $*" >> "$R/calls.log" ;;
  esac`)
  const listed = `for p in "$@"; do [[ "$p" == -* ]] && continue; while read -r n; do [[ -n "$n" && "$n" == $p ]] && echo "$n"; done < "$R/packages"; done | sort -u`
  stub(root, 'usr/bin/dpkg-query', `if [[ "$*" == "-W" ]]; then cat "$R/packages"; else ${listed} | sed 's/^/ii \\t/'; fi`)
  stub(root, 'usr/bin/rpm', listed)
  stub(root, 'usr/bin/apt-get', `if [[ "$1" == -s ]]; then while [[ "$1" != -- ]]; do shift; done; shift; for n in "$@"; do echo "Purg $n [1.0]"; done; else echo "apt-get $*" >> "$R/calls.log"; fi`)
  stub(root, 'usr/bin/dnf', `if [[ "$*" == *--assumeno* ]]; then exit 1; else echo "dnf $*" >> "$R/calls.log"; fi`)
  stub(root, 'usr/bin/systemd-detect-virt', `echo ${virt}`)
  stub(root, 'usr/bin/crontab', `[[ "$1" == -l ]] && cat "$R/root-crontab" 2>/dev/null || echo "crontab $*" >> "$R/calls.log"`)
  stub(root, 'usr/bin/curl', 'printf 200')
  stub(root, 'usr/bin/docker', 'exit 1')
  stub(root, 'usr/bin/ip', 'echo "1.1.1.1 via 10.0.0.1 dev eth0 src 10.0.0.5 uid 0"')
  stub(root, 'usr/bin/mariadb', 'exit 0')
  for (const name of ['iptables-save', 'ip6tables-save', 'ufw', 'firewall-cmd']) stub(root, 'usr/bin/' + name, 'echo "-A INPUT -p tcp --dport 8083 -j ACCEPT"')
  stub(root, 'usr/bin/nft', '[[ "$1" == list ]] && exit 1; echo "nft $*" >> "$R/calls.log"')
  for (const name of ['userdel', 'pkill', 'umount']) stub(root, 'usr/bin/' + name, `echo "${name} $*" >> "$R/calls.log"`)
  // The backup reader: accepts every file but one that holds the word bad.
  stub(root, 'reader', `[[ "$1" == read-backup ]] || exit 9
    grep -q bad "$2" && { echo "the archive is not a panel backup" >&2; exit 1; }
    echo '{"bytes":3,"plan":{"account":{"username":"u"},"domains":[{"name":"alice.test","phpVersion":"8.2"}],"databases":[{}],"mailboxes":[{}],"cleanup":[{},{}],"mail":[]},"unmapped":[{"tag":"reset","code":"password-not-kept","message":"the password of alice was not kept"}]}'`)
  const run = (...args) => spawnSync('bash', [script, ...args], {
    encoding: 'utf8',
    env: { PATH: process.env.PATH, XPANEL_CONVERT_ROOT: root, XPANEL_CONVERT_READER: join(root, 'reader') },
  })
  return { root, run }
}

/** HestiaCP with the accounts alice (a site, a database, a mailbox, an FTP user) and carol. */
function hestia(t) {
  const s = server(t, {
    units: ['hestia', 'apache2', 'nginx', 'php8.2-fpm', 'mariadb', 'exim4', 'dovecot', 'ssh'],
    packages: ['hestia', 'hestia-nginx', 'apache2', 'php8.2-fpm', 'mariadb-server', 'openssh-server', 'libc6'],
  })
  const { root } = s
  put(root, 'usr/local/hestia/conf/hestia.conf', "BACKUP='/backup'\nVERSION='1.10.11'\n")
  put(root, 'etc/passwd', ['root:x:0:0:root:/root:/bin/bash', 'ubuntu:x:1000:1000::/home/ubuntu:/bin/bash',
    'hestiaweb:x:1001:1001::/home/hestiaweb:/bin/bash', 'alice:x:1002:1002::/home/alice:/bin/bash',
    'alice_ftp:x:1003:1002::/home/alice/web/alice.test/public_html/uploads:/bin/false',
    'carol:x:1004:1004::/home/carol:/bin/bash', ''].join('\n'))
  for (const user of ['alice', 'carol']) {
    const base = `usr/local/hestia/data/users/${user}/`
    put(root, base + 'user.conf', "PACKAGE='default'\n")
    put(root, base + 'web.conf', `DOMAIN='${user}.test' IP='10.0.0.5' ALIAS='www.${user}.test' BACKEND='default'\n`)
    put(root, base + 'db.conf', `DB='${user}_shop' DBUSER='${user}_shop' TYPE='mysql'\n`)
    put(root, base + `mail/${user}.test.conf`, "ACCOUNT='info' ALIAS='' QUOTA='unlimited'\n")
    put(root, `home/${user}/web/${user}.test/public_html/index.php`, '<?php echo 1;')
    put(root, `home/${user}/mail/${user}.test/info/cur/1`, 'Subject: hi\n')
  }
  put(root, 'home/ubuntu/notes.txt', 'the administrator')
  put(root, 'etc/php/8.2/fpm/pool.d/alice.test.conf')
  put(root, 'etc/php/5.5/fpm/pool.d/carol.test.conf')
  put(root, 'etc/php/8.2/fpm/pool.d/www.conf')
  put(root, 'etc/apt/sources.list.d/hestia.list', 'deb https://apt.hestiacp.com/ jammy main\n')
  put(root, 'etc/cron.d/hestia-proc')
  put(root, 'var/lib/mysql/ibdata1', 'data')
  put(root, 'root-crontab', '0 3 * * * /root/own-job.sh\n15 02 * * * sudo /usr/local/hestia/bin/v-update-sys-queue daily\n')
  put(root, 'backup/alice.2026-12-01_00-00-00.tar', 'older')
  put(root, 'usr/local/hestia/data/users/alice/backup.conf', "BACKUP='alice.2026-12-01_00-00-00.tar'\n")
  // As HestiaCP at an account's limit: the older backups go, and the list holds the new one only.
  stub(root, 'usr/local/hestia/bin/v-backup-user', `echo "v-backup-user $1" >> "$R/backups.log"
    rm -f "$R/backup/$1".2026-*.tar
    echo "BACKUP='new'" > "$R/usr/local/hestia/data/users/$1/backup.conf"
    [[ -e "$R/refuse-$1" ]] && { echo "Error: backup of $1 failed"; exit 4; }
    [[ -e "$R/unread-$1" ]] && echo "tar: ./web/private.txt: Cannot open: Permission denied"
    cat "$R/content-$1" 2>/dev/null > "$R/backup/$1.2026-12-21_00-00-0$(wc -l < "$R/backups.log").tar" || true
    [[ -s "$R/backup/$1.2026-12-21_00-00-0$(wc -l < "$R/backups.log").tar" ]] || echo tar > "$R/backup/$1.2026-12-21_00-00-0$(wc -l < "$R/backups.log").tar"`)
  stub(root, 'usr/local/hestia/bin/v-delete-user-backup', 'exit 0')
  return s
}

const tree = root => {
  const out = []
  const walk = dir => {
    for (const entry of readdirSync(dir, { withFileTypes: true }).sort((a, b) => a.name.localeCompare(b.name))) {
      const path = join(dir, entry.name)
      if (entry.isDirectory()) walk(path)
      else out.push(path + ' ' + statSync(path).size + ' ' + readFileSync(path, 'utf8').length)
    }
  }
  walk(root)
  return out.join('\n')
}
const state = root => JSON.parse(readFileSync(join(root, 'var/xpanel-conversion/state.json'), 'utf8'))

test('the converter is valid bash and its panel table is complete for the five panels', linux, () => {
  assert.equal(spawnSync('bash', ['-n', script]).status, 0)
  const facts = 'P_LABEL P_MARKER P_VERSION_FILE P_MEASURED P_CONVERTS P_SERVICES P_PACKAGES P_SOURCES P_MOVE P_DATA P_USERS P_SETTINGS P_UNMOUNT P_CRON_MARK P_MAILDIRS P_MAILDIR_SUB P_FIREWALL_NOTE'
  const check = spawnSync('bash', ['-c', `source "$1"; echo "\${PANELS[*]}"
    for p in "\${PANELS[@]}"; do
      unset ${facts}
      "panel_$p"
      for v in ${facts}; do declare -p "$v" > /dev/null 2>&1 || echo "$p lacks $v"; done
      for f in accounts facts php backup mysql retire; do declare -F "\${p}_$f" > /dev/null || echo "$p lacks \${p}_$f"; done
      [[ "$p" == directadmin ]] || ((P_CONVERTS)) || echo "$p is not converted"
    done`, 'table', script], { encoding: 'utf8' })
  assert.equal(check.stdout.trim(), 'cpanel plesk hestia cyberpanel directadmin', check.stdout + check.stderr)
})

test('the survey names the panel and refuses what cannot be converted, in plain words', linux, t => {
  const markers = {
    'cPanel & WHM': 'usr/local/cpanel/cpanel', Plesk: 'usr/local/psa/version', HestiaCP: 'usr/local/hestia/conf/hestia.conf',
    CyberPanel: 'usr/local/CyberCP/version.txt', DirectAdmin: 'usr/local/directadmin/directadmin',
  }
  for (const [label, marker] of Object.entries(markers)) {
    const { root, run } = server(t)
    put(root, marker, label === 'CyberPanel' ? '{"version": "3.0", "build": 22}' : '18.0.83 Ubuntu')
    const got = run('survey')
    assert.match(got.stdout, new RegExp('^Panel +' + label.replace('&', '&'), 'm'), got.stdout + got.stderr)
    if (label === 'DirectAdmin') {
      assert.equal(got.status, 2)
      assert.match(got.stdout, /DirectAdmin is surveyed and not converted/)
    }
    if (label === 'Plesk') assert.match(got.stdout, /accounts of Plesk could not be listed/)
    assert.ok(!existsSync(join(root, 'var/xpanel-conversion')), 'a survey writes nothing')
  }
  const refused = (change, reason, options) => {
    const { root, run } = server(t, options)
    put(root, markers.HestiaCP, "VERSION='1.10.11'\n")
    change(root)
    const got = run('survey')
    assert.equal(got.status, 2, got.stdout + got.stderr)
    assert.match(got.stdout, reason)
    return run
  }
  // Neither a backup nor a conversion starts on a server the survey refuses.
  const two = refused(root => put(root, markers.Plesk, '18'), /more than one control panel is installed \(plesk hestia\)/)
  assert.match(two('capture').stderr, /more than one control panel/)
  assert.match(two('convert', '--dry-run').stderr, /more than one control panel/)
  refused(() => {}, /xPanel does not install on Debian GNU\/Linux 12/, { os: 'ID=debian\nVERSION_ID="12"\nPRETTY_NAME="Debian GNU/Linux 12"\n' })
  refused(() => {}, /xPanel installs on Ubuntu 22\.04 and 24\.04, not on Ubuntu 20\.04/, { os: 'ID=ubuntu\nVERSION_ID="20.04"\nPRETTY_NAME="Ubuntu 20.04"\n' })
  refused(() => {}, /this is a container \(lxc\)/, { virt: 'lxc' })
  refused(root => put(root, 'opt/xpanel/current/version'), /xPanel is already installed/)
  const none = server(t).run('survey')
  assert.equal(none.status, 2)
  assert.match(none.stdout, /no control panel was found here/)
})

test('the survey lists accounts, PHP and what convert removes, from the panel\'s own files', linux, t => {
  const { root, run } = hestia(t)
  const before = tree(root)
  const got = run('survey')
  assert.equal(got.status, 0, got.stdout + got.stderr)
  assert.match(got.stdout, /Panel +HestiaCP 1\.10\.11/)
  assert.match(got.stdout, /Accounts \(2\)/)
  assert.match(got.stdout, /^ {2}alice +1 +1 +1 +\d+$/m)
  assert.match(got.stdout, /PHP 8\.2 is in use and can be installed here/)
  assert.match(got.stdout, /PHP 5\.5 is in use and is not packaged for this system: its sites will run on PHP 5\.6, with a notice/)
  assert.match(got.stdout, /7 services: apache2 dovecot exim4 hestia mariadb nginx php8\.2-fpm/)
  assert.match(got.stdout, /5 packages of HestiaCP/)
  assert.match(got.stdout, /This server can be converted/)
  assert.equal(tree(root), before, 'a survey changes nothing')

  // cPanel on Enterprise Linux, read from its files with no licence and no API.
  const cp = server(t, { os: 'ID="almalinux"\nVERSION_ID="9.9"\nPRETTY_NAME="AlmaLinux 9.9"\n', packages: ['cpanel-perl-540', 'ea-php83', 'MariaDB-server', 'bash'] })
  put(cp.root, 'usr/local/cpanel/cpanel')
  put(cp.root, 'usr/local/cpanel/version', '11.138.0.46\n')
  put(cp.root, 'etc/passwd', 'root:x:0:0::/root:/bin/bash\nbob:x:1000:1000::/home/bob:/bin/bash\n')
  put(cp.root, 'var/cpanel/users/bob', 'DNS=bob.test\nDNS1=shop.bob.test\nPLAN=basic\n')
  put(cp.root, 'var/cpanel/users/system', 'x')
  put(cp.root, 'var/cpanel/databases/bob.json', '{"MYSQL":{"dbs":{"bob_wp":"localhost","bob_crm":"localhost"},"dbusers":{}}}')
  put(cp.root, 'var/cpanel/userdata/bob/bob.test', '---\nphpversion: ea-php56\n')
  put(cp.root, 'home/bob/etc/bob.test/passwd', 'info:x:1000:1000::/home/bob/mail/bob.test/info:/home/bob\n')
  const cpanel = cp.run('survey')
  assert.equal(cpanel.status, 0, cpanel.stdout + cpanel.stderr)
  assert.match(cpanel.stdout, /Panel +cPanel & WHM 11\.138\.0\.46/)
  assert.match(cpanel.stdout, /^ {2}bob +2 +2 +1 +\d+$/m)
  assert.match(cpanel.stdout, /PHP 5\.6 is in use and is not packaged for this system: its sites will run on PHP 7\.4/)
  assert.match(cpanel.stdout, /3 packages of cPanel & WHM/)
})

test('capture proves each backup readable, reports a failed account and goes on from where it stopped', linux, t => {
  const { root, run } = hestia(t)
  put(root, 'refuse-carol')
  const first = run('capture')
  assert.equal(first.status, 1, first.stdout + first.stderr)
  assert.match(first.stderr, /1 account\(s\) have no readable backup; nothing else was changed/)
  assert.equal(state(root).accounts.alice.capture, 'done')
  assert.deepEqual(state(root).accounts.alice.read.domains, ['alice.test'])
  assert.equal(state(root).accounts.carol.capture, 'failed')
  assert.match(state(root).accounts.carol.reason, /the panel's backup tool failed: Error: backup of carol failed/)
  assert.equal(state(root).steps.capture, 'failed')
  // Site answers, mailbox counts and the server's settings are kept beside the backups.
  const work = join(root, 'var/xpanel-conversion')
  assert.match(readFileSync(join(work, 'probe-before.tsv'), 'utf8'), /^site\talice\.test\t200\nmail\tinfo@alice\.test\t1\nmail\tinfo@carol\.test\t1\n/)
  assert.ok(readFileSync(join(work, 'server/root-crontab'), 'utf8').includes('own-job.sh'))
  assert.ok(existsSync(join(work, 'server/files', root, 'usr/local/hestia/conf/hestia.conf')))
  assert.match(readFileSync(join(work, 'server/firewall/iptables'), 'utf8'), /--dport 8083/)
  // The account's older backup and the panel's list of them survive the panel's own rotation.
  assert.equal(readFileSync(join(root, 'backup/alice.2026-12-01_00-00-00.tar'), 'utf8'), 'older')
  assert.equal(readFileSync(join(root, 'usr/local/hestia/data/users/alice/backup.conf'), 'utf8'), "BACKUP='alice.2026-12-01_00-00-00.tar'\n")
  assert.deepEqual(readdirSync(join(root, 'backup')), ['alice.2026-12-01_00-00-00.tar'])

  rmSync(join(root, 'refuse-carol'))
  const again = run('capture')
  assert.equal(again.status, 0, again.stdout + again.stderr)
  assert.match(again.stdout, /Kept the backup of alice made earlier/)
  assert.equal(state(root).accounts.carol.capture, 'done')
  assert.equal(state(root).steps.capture, 'done')
  assert.equal(readFileSync(join(root, 'backups.log'), 'utf8').match(/alice/g).length, 1, 'alice is backed up once')
  for (const account of ['alice', 'carol']) {
    const file = join(work, 'accounts', state(root).accounts[account].file)
    assert.equal(statSync(file).mode & 0o777, 0o600)
  }
  assert.equal(readFileSync(join(root, 'calls.log'), 'utf8'), '', 'capture changes nothing on the server')
})

test('an unreadable backup fails its account, and the report and forget steps follow the record', linux, t => {
  const { root, run } = hestia(t)
  const work = join(root, 'var/xpanel-conversion')
  put(root, 'content-carol', 'bad')
  const unreadable = run('capture')
  assert.equal(unreadable.status, 1)
  assert.match(state(root).accounts.carol.reason, /the backup is not readable: the archive is not a panel backup/)
  rmSync(join(root, 'content-carol'))
  put(root, 'unread-carol')
  assert.equal(run('capture', 'carol').status, 0)
  assert.equal(state(root).steps.capture, 'partial', 'named accounts leave the step open')

  const report = run('report')
  assert.equal(report.status, 0, report.stderr)
  assert.match(report.stdout, /alice +backup done +import not run +1 domains, 1 databases, 1 mailboxes/)
  assert.match(report.stdout, /reset: the password of alice was not kept/)
  assert.match(report.stdout, /not compared: the import has not finished/)
  // What the panel's own tool could not read is named, never passed over.
  assert.match(report.stdout, /NOT IN THE BACKUP: HestiaCP could not read some files \(1 messages\); they stay in the old home/)
  const carol = JSON.parse(readFileSync(join(work, 'report.json'), 'utf8')).accounts.carol
  assert.deepEqual([carol.capture, carol.unread], ['done', 1])

  assert.match(run('capture', 'nobody').stdout, /no account named nobody on this server/)
  assert.equal(run('forget', '--yes').status, 0)
  assert.ok(!existsSync(work))
})

test('a dry run of convert prints the ordered plan and changes nothing', linux, t => {
  const { root, run } = hestia(t)
  put(root, 'scripts-marker')
  const before = tree(root)
  const got = run('convert', '--dry-run', '--', '--artifact=/root/xpanel-release-1.2.3.tar.gz', '--artifact-sha256=abc')
  assert.equal(got.status, 0, got.stdout + got.stderr)
  const out = got.stdout
  const order = ['A. Check the xPanel release', 'B. Ask every site', 'C. Retire HestiaCP', '1. Keep the user list',
    '2. Stop and disable 7 services', 'would stop hestia.service', '3. Move the accounts\' data',
    'would move /etc/cron.d/hestia-proc to', 'would move /var/lib/mysql to', 'would move /home/alice to',
    '4. Remove 5 packages', 'would remove hestia-nginx', '5. Move what is left', 'would move /usr/local/hestia to',
    '6. Delete 4 users', 'would delete user alice_ftp',
    '7. Take the old panel\'s jobs', 'would remove: 15 02 * * * sudo /usr/local/hestia/bin/v-update-sys-queue daily',
    'D. Update the system\'s packages', 'E. Install xPanel', 'F. Remove the packages nothing needs',
    'G. Install the PHP versions', 'H. Import every account', 'I. Ask the sites and count again']
  let at = -1
  for (const line of order) {
    const next = out.indexOf(line, at + 1)
    assert.ok(next > at, `"${line}" is missing or out of order in:\n${out}`)
    at = next
  }
  assert.match(out, /install\.sh --new-install --with-mail --with-ftp --with-mariadb --with-dns --dns-address=10\.0\.0\.5 --artifact=\/root\/xpanel-release-1\.2\.3\.tar\.gz --artifact-sha256=abc/)
  assert.match(out, /would move \/etc\/apt\/sources\.list\.d\/hestia\.list to .*\/old-panel\/etc\/apt\/sources\.list\.d\/hestia\.list/)
  assert.match(out, /would move \/home\/carol to .*\/data\/home\/carol/)
  // Only the panel's users and the accounts': never root, the administrator or the system's own packages.
  assert.doesNotMatch(out, /would delete user (root|ubuntu)\b/)
  assert.doesNotMatch(out, /would move \/home\/ubuntu|would remove (openssh-server|libc6)|own-job/)
  assert.equal(tree(root), before, 'a dry run changes nothing')
  assert.equal(readFileSync(join(root, 'calls.log'), 'utf8'), '')

  // Signed in as a user the conversion deletes: refused before anything, even a plan.
  const locked = spawnSync('bash', [script, 'convert', '--dry-run'], {
    encoding: 'utf8',
    env: { PATH: process.env.PATH, XPANEL_CONVERT_ROOT: root, XPANEL_CONVERT_READER: join(root, 'reader'), SUDO_USER: 'alice' },
  })
  assert.match(locked.stderr, /you are signed in as alice, a user of the old panel that the conversion removes/)

  // A fixture tree is never converted, and an unfinished conversion is not forgotten.
  assert.match(run('convert', '--yes').stderr, /a fixture tree can only be planned/)
  put(root, 'var/xpanel-conversion/state.json', JSON.stringify({ panel: 'hestia', steps: { retire: 'running' }, accounts: { alice: { user: 'alice', home: '/home/alice' } } }))
  assert.match(run('forget', '--yes').stderr, /the conversion is not finished/)
  assert.match(run('capture').stderr, /no control panel|already being retired/)
  chmodSync(root, 0o755)
})
