import test from 'node:test'
import assert from 'node:assert/strict'
import { existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, renameSync, rmSync, statSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { dirname, join } from 'node:path'
import { spawnSync } from 'node:child_process'
import { fileURLToPath } from 'node:url'

const script = fileURLToPath(new URL('./convert-server.sh', import.meta.url))
const linux = { skip: process.platform !== 'linux' }
const hex = text => Buffer.from(text).toString('hex').toUpperCase()

const put = (root, path, content = '', mode = 0o644) => {
  mkdirSync(dirname(join(root, path)), { recursive: true })
  writeFileSync(join(root, path), content, { mode })
}
const stub = (root, path, body) => put(root, path, '#!/bin/bash\nR="$XPANEL_CONVERT_ROOT"\n' + body + '\n', 0o755)
const read = (root, path) => readFileSync(join(root, path), 'utf8')

// xPanel's API as xwhmapi shows it: {"status", "data"} for an accepted call and exit 0,
// {"status", "error"} and exit 2 for a refused one, nothing and exit 3 when the API is down.
const xwhmapi = `A="$R/api"; mkdir -p "$A/imports"
echo "$*" >> "$A/calls.log"
ok() { printf '{"status":%s,"data":%s}\\n' "$1" "$2"; exit 0; }
refuse() { printf '{"status":%s,"error":{"type":"about:blank","title":"Refused","status":%s,"code":"conflict","message":"%s"}}\\n' "$1" "$1" "$2"; exit 2; }
[[ ! -e "$A/down" ]] || { echo "xwhmapi: the xPanel API service is unreachable: connection refused" >&2; exit 3; }
case "$1 $2" in
  'GET /api/server/php/manage')
    have="8.3 $(cat "$A/php" 2>/dev/null | tr '\\n' ' ')"
    can=''; [[ " $have " == *" 8.2 "* ]] || can='"8.2"'
    ok 200 "{\\"state\\":\\"read\\",\\"revision\\":\\"php-$(wc -w <<< "$have")\\",\\"versions\\":[$(for v in $have; do printf '{"version":"%s","fpmInstalled":true}\\n' "$v"; done | paste -sd, -)],\\"installable\\":[$can]}" ;;
  'POST /api/server/php/manage/apply')
    [[ ! -e "$A/php-refused" ]] || refuse 409 'the reviewed PHP change can no longer be applied'
    [[ " $* " == *" expectedRevision=php-1 "* ]] || refuse 409 'the PHP versions changed since they were loaded'
    for a in "$@"; do [[ "$a" != version=* ]] || echo "\${a#version=}" >> "$A/php"; done
    ok 202 '{"job":{"id":"job-1","status":"queued"},"preview":{}}' ;;
  'GET /api/jobs/job-1') ok 200 '{"job":{"id":"job-1","status":"succeeded"}}' ;;
  'POST /api/transfers/cpanel-imports')
    [[ ! -e "$A/upload-refused" ]] || refuse 409 'another import of this backup is in progress'
    file="\${3#filename=}"; name="\${file%.tar.gz}"; id="imp-\${name#*-}"
    [[ -f "$R/var/lib/xpanel/state/server/transfers/inbox/$file" ]] || refuse 404 'the inbox holds no such file'
    printf '{"id":"%s","state":"review","revision":"rev-a"}\\n' "$id" > "$A/imports/$id"
    ok 202 "{\\"job\\":{\\"id\\":\\"job-2\\"},\\"cpanelImport\\":{\\"id\\":\\"$id\\",\\"state\\":\\"inspecting\\",\\"revision\\":\\"rev-0\\"},\\"chunkBytes\\":1}" ;;
  'GET /api/transfers/cpanel-imports') ok 200 "{\\"cpanelImports\\":[$(cat "$A/imports"/* 2>/dev/null | paste -sd, -)]}" ;;
  PATCH\\ /api/transfers/cpanel-imports/*)
    id="\${2##*/}"; user="\${id#imp-}"
    [[ " $* " == *" expectedRevision=rev-a "* ]] || refuse 409 'the import changed since it was loaded; reload and try again'
    if [[ -e "$A/import-fails-$user" ]]; then
      printf '{"id":"%s","state":"failed","revision":"rev-b","error":"the database %s_shop could not be created"}\\n' "$id" "$user" > "$A/imports/$id"
    else
      printf '{"id":"%s","state":"imported","revision":"rev-b","result":{"username":"%s","_mainInbox":"kept out"},"unmapped":[{"tag":"partial","code":"php-version-not-built","message":"PHP 5.5 is not built for this system, so old.%s.test would run on PHP 7.4, the nearest version installed here"}]}\\n' "$id" "$user" "$user" > "$A/imports/$id"
      [[ -e "$A/lose-mail-$user" ]] || { mkdir -p "$R/home/$user/mail/$user.test/info/cur"; echo mail > "$R/home/$user/mail/$user.test/info/cur/1"; }
    fi
    ok 200 "{\\"cpanelImport\\":$(cat "$A/imports/$id")}" ;;
  *) refuse 404 'no such route' ;;
esac`

/** A server as the converter sees it: an operating system, its tools and nothing else. */
function server(t, { os = 'ID=ubuntu\nVERSION_ID="22.04"\nPRETTY_NAME="Ubuntu 22.04.5 LTS"\n', units = [], packages = [], virt = 'none' } = {}) {
  const root = mkdtempSync(join(tmpdir(), 'convert-server-'))
  t.after(() => rmSync(root, { recursive: true, force: true }))
  put(root, 'etc/os-release', os)
  put(root, 'etc/passwd', 'root:x:0:0:root:/root:/bin/bash\n')
  for (const name of ['shadow', 'group', 'gshadow']) put(root, 'etc/' + name, 'root:x:0:\n')
  put(root, 'root/.ssh/authorized_keys', 'ssh-ed25519 AAAAfixture root@fixture\n')
  put(root, 'proc/mounts', `/dev/sda1 ${root} ext4 rw 0 0\n`)
  put(root, 'units', units.map(u => u + '.service').join('\n') + '\n')
  put(root, 'packages', packages.join('\n') + '\n')
  put(root, 'calls.log')
  // What the converter asks the system; anything that would change it is written to calls.log.
  stub(root, 'usr/bin/systemctl', `case "$1" in
    list-unit-files|list-units) while read -r u; do for p in "$@"; do [[ -n "$u" && "$u" == $p ]] && echo "$u enabled" && break; done; done < "$R/units" ;;
    is-active) exit 0 ;;
    stop) [[ ! -e "$R/cannot-stop" ]] || exit 1; echo "systemctl $*" >> "$R/calls.log" ;;
    *) echo "systemctl $*" >> "$R/calls.log" ;;
  esac`)
  const listed = `for p in "$@"; do [[ "$p" == -* ]] && continue; while read -r n; do [[ -n "$n" && "$n" == $p ]] && echo "$n"; done < "$R/packages"; done | sort -u`
  stub(root, 'usr/bin/dpkg-query', `if [[ "$*" == "-W" ]]; then cat "$R/packages"; else ${listed} | sed 's/^/ii \\t/'; fi`)
  stub(root, 'usr/bin/dpkg', 'exit 1')
  stub(root, 'usr/bin/rpm', listed)
  stub(root, 'usr/bin/apt-get', `if [[ "$1" == -s ]]; then
      while [[ "$1" != -- ]]; do shift; done; shift; for n in "$@"; do echo "Purg $n [1.0]"; done
      [[ ! -e "$R/purge-refused" ]] || echo "E: Unable to correct problems, you have held broken packages."
    else
      echo "apt-get $*" >> "$R/calls.log"
      [[ " $* " != *" purge "* || ! -e "$R/var/log/apache2" ]] || echo "the logs were still in place" >> "$R/calls.log"
      [[ "$*" != *" update" || ! -e "$R/sources-broken" ]] || exit 100
    fi`)
  stub(root, 'usr/bin/dnf', `if [[ "$*" == *--assumeno* ]]; then exit 1; else echo "dnf $*" >> "$R/calls.log"; fi`)
  stub(root, 'usr/bin/systemd-detect-virt', `echo ${virt}`)
  stub(root, 'usr/bin/crontab', `case "$1" in -l) cat "$R/root-crontab" 2>/dev/null ;; -) cat > "$R/root-crontab"; echo "crontab -" >> "$R/calls.log" ;; esac`)
  stub(root, 'usr/bin/curl', `d="\${@: -1}"; d="\${d#http://}"; grep -qx "\${d%/}" "$R/dead-sites" 2>/dev/null && { printf 000; exit 7; }; printf 200`)
  stub(root, 'usr/bin/hostname', 'echo 10.0.0.5')
  stub(root, 'usr/bin/docker', 'exit 1')
  stub(root, 'usr/bin/logname', 'exit 1')
  stub(root, 'usr/bin/sleep', 'exit 0')
  stub(root, 'usr/bin/sshd', 'echo "permitrootlogin $(cat "$R/root-login" 2>/dev/null || echo without-password)"')
  stub(root, 'usr/bin/ip', 'echo "1.1.1.1 via 10.0.0.1 dev eth0 src 10.0.0.5 uid 0"')
  // The database server: the tables it lists, as hex(schema) <TAB> hex(table), and three rows a table.
  stub(root, 'usr/bin/mariadb', `if [[ "$*" == *information_schema.schemata* ]]; then cat "$R/db-tables" 2>/dev/null; exit 0; fi
    [[ "$*" == *--force* ]] || exit 0
    while IFS= read -r line; do
      echo "$line" >> "$R/sql.log"
      [[ "$line" == *uncounted* ]] || sed -n "s/^select '\\([0-9A-F]*\\)', count(\\*) from .*$/\\1\\t3/p" <<< "$line"
    done`)
  for (const name of ['iptables-save', 'ip6tables-save', 'ufw', 'firewall-cmd']) stub(root, 'usr/bin/' + name, 'echo "-A INPUT -p tcp --dport 8083 -j ACCEPT"')
  stub(root, 'usr/bin/nft', '[[ "$1" == list ]] && exit 1; echo "nft $*" >> "$R/calls.log"')
  for (const name of ['userdel', 'pkill', 'umount']) stub(root, 'usr/bin/' + name, `echo "${name} $*" >> "$R/calls.log"`)
  stub(root, 'usr/local/bin/xwhmapi', xwhmapi)
  stub(root, 'release/install.sh', `echo "install $*" >> "$R/calls.log"
    if [[ " $* " == *" --dry-run "* ]]; then
      [[ ! -e "$R/installer-refuses" ]] || { echo "ERROR: the release archive is not signed" >&2; exit 1; }
      echo "=== Dry-Run Complete (no host files mutated) ==="
    fi`)
  // The transfer's export, as the reader prints it: one archive on its output, its log in the
  // private folder, and a database sign-in there while it runs, as HestiaCP's has.
  put(root, 'stream.sh', `R="$XPANEL_CONVERT_ROOT" panel=$1 account=$2 dir=$3
    exec 3>&1 >"$dir/log" 2>&1
    echo "stream $panel $account $4 $(stat -c %a "$dir")" >> "$R/backups.log"
    printf '[client]\\npassword=fixture-database-password\\n' > "$dir/login"
    [[ ! -e "$R/refuse-$account" ]] || { echo "the archive of $account was not written"; exit 1; }
    [[ ! -e "$R/unread-$account" ]] || echo "tar: home/$account/web/private.txt: Cannot open: Permission denied"
    { cat "$R/content-$account" 2>/dev/null || echo "tar $(wc -l < "$R/backups.log")"; } >&3`)
  // The backup reader: accepts every file but one that holds the word bad.
  stub(root, 'reader', `[[ "$1" != panel-stream-script ]] || exec cat "$R/stream.sh"
    [[ "$1" == read-backup ]] || exit 9
    grep -q bad "$2" && { echo "the archive is not a panel backup" >&2; exit 1; }
    echo '{"bytes":3,"plan":{"account":{"username":"u"},"domains":[{"name":"alice.test","phpVersion":"8.2"},{"name":"old.alice.test","phpVersion":"5.5"}],"databases":[{}],"mailboxes":[{}],"cleanup":[{},{}],"mail":[]},"unmapped":[{"tag":"reset","code":"password-not-kept","message":"the password of alice was not kept"}]}'`)
  const env = { PATH: process.env.PATH, XPANEL_CONVERT_ROOT: root, XPANEL_CONVERT_READER: join(root, 'reader'),
    XPANEL_CONVERT_INSTALLER: join(root, 'release/install.sh'), TMUX: 'fixture', XPANEL_CONVERSION_TRIAL: '1' }
  const runWith = (more, ...args) => spawnSync('bash', [script, ...args], { encoding: 'utf8', env: { ...env, ...more } })
  const run = (...args) => runWith({}, ...args)
  // Functions of the converter, called in a shell that has read it.
  const shell = code => spawnSync('bash', ['-c', 'source "$1"; ' + code, 'converter', script], { encoding: 'utf8', env })
  return { root, run, runWith, shell, env, work: join(root, 'var/xpanel-conversion') }
}

/** HestiaCP with accounts that each hold a site, a database, a mailbox; alice also an FTP user. */
function hestia(t, accounts = ['alice', 'carol']) {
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
  for (const user of accounts) {
    const base = `usr/local/hestia/data/users/${user}/`
    put(root, base + 'user.conf', "PACKAGE='default'\n")
    put(root, base + 'web.conf', `DOMAIN='${user}.test' IP='10.0.0.5' ALIAS='www.${user}.test' BACKEND='default'\n`)
    put(root, base + 'db.conf', `DB='${user}_shop' DBUSER='${user}_shop' TYPE='mysql'\n`)
    put(root, base + `mail/${user}.test.conf`, "ACCOUNT='info' ALIAS='' QUOTA='unlimited'\n")
    put(root, `home/${user}/web/${user}.test/public_html/index.php`, '<?php echo 1;')
    put(root, `home/${user}/mail/${user}.test/info/cur/1`, 'Subject: hi\n')
  }
  // A table whose name holds a backtick: a name is data, never a piece of SQL.
  put(root, 'db-tables', [['alice_shop', 'orders'], ['alice_shop', 'we`ird'], ['carol_shop', 'orders']]
    .filter(([schema]) => accounts.includes(schema.split('_')[0])).map(row => row.map(hex).join('\t')).join('\n') + '\n')
  put(root, 'home/ubuntu/notes.txt', 'the administrator')
  put(root, 'etc/php/8.2/fpm/pool.d/alice.test.conf')
  put(root, 'etc/php/5.5/fpm/pool.d/carol.test.conf')
  put(root, 'etc/php/8.2/fpm/pool.d/www.conf')
  put(root, 'etc/apt/sources.list.d/hestia.list', 'deb https://apt.hestiacp.com/ jammy main\n')
  put(root, 'etc/cron.d/hestia-proc')
  put(root, 'var/lib/mysql/ibdata1', 'data')
  put(root, 'var/log/apache2/access.log', 'GET /\n')
  put(root, 'var/spool/exim4/input/1tAbCd-000001-AB-H', 'a message that waits\n')
  put(root, 'root-crontab', '0 3 * * * /root/own-job.sh\n15 02 * * * sudo /usr/local/hestia/bin/v-update-sys-queue daily\n')
  put(root, 'backup/alice.2026-12-01_00-00-00.tar', 'older')
  put(root, 'usr/local/hestia/data/users/alice/backup.conf', "BACKUP='alice.2026-12-01_00-00-00.tar'\n")
  // HestiaCP's own backup tool, which the conversion never runs.
  stub(root, 'usr/local/hestia/bin/v-backup-user', 'echo "v-backup-user $*" >> "$R/calls.log"')
  return s
}

// The steps of the record once xPanel is installed and has not been asked for anything yet.
const afterInstall = { survey: 'done', capture: 'done', retire: 'done', update: 'done', install: 'done', tidy: 'skipped', php: 'done' }
const counts = { alice_shop: '2 tables\t6 rows', carol_shop: '1 tables\t3 rows' }

/**
 * The HestiaCP server once the old panel is retired and xPanel is installed: the homes are in the
 * conversion folder, each account's backup waits there, and `steps` says how far the record got.
 */
function installed(t, steps = {}, users = ['alice', 'carol']) {
  const s = hestia(t, users)
  const { root, work } = s
  const accounts = {}
  for (const user of users) {
    const file = `hestia-${user}.tar.gz`
    put(work, 'accounts/' + file, 'tar 1\n')
    put(work, `accounts/${user}.log`)
    mkdirSync(join(work, 'data/home'), { recursive: true })
    renameSync(join(root, 'home', user), join(work, 'data/home', user))
    accounts[user] = { user, home: '/home/' + user, capture: 'done', file, bytes: 6, unread: 0, reason: '',
      read: { username: 'u', domains: [user + '.test'], php: ['8.2'], databases: 1, mailboxes: 1, cleanup: 2, mailRouting: false, notices: [] } }
  }
  put(work, 'moved.tsv', users.map(user => `/home/${user}\t${join(work, 'data/home', user)}\n`).join(''))
  put(work, 'probe-before.tsv', [...users.map(user => `site\t${user}.test\t200`), ...users.map(user => `mail\tinfo@${user}.test\t1`),
    ...users.map(user => `db\t${user}_shop\t${counts[user + '_shop']}`), ''].join('\n'))
  const record = { panel: 'hestia', panelLabel: 'HestiaCP', panelVersion: '1.10.11', os: 'Ubuntu 22.04.5 LTS', accounts, steps: { ...afterInstall, ...steps } }
  const save = () => put(work, 'state.json', JSON.stringify(record))
  save()
  return { ...s, record, save }
}

const tree = root => {
  const out = []
  const walk = dir => {
    for (const entry of readdirSync(dir, { withFileTypes: true }).sort((a, b) => a.name.localeCompare(b.name))) {
      const path = join(dir, entry.name)
      if (entry.isDirectory()) walk(path)
      else if (entry.name !== 'calls.log') out.push(path + ' ' + statSync(path).size + ' ' + readFileSync(path, 'utf8').length)
    }
  }
  walk(root)
  return out.join('\n')
}
const state = root => JSON.parse(read(root, 'var/xpanel-conversion/state.json'))
const inOrder = (text, lines) => {
  let at = -1
  for (const line of lines) {
    const next = text.indexOf(line, at + 1)
    assert.ok(next > at, `"${line}" is missing or out of order in:\n${text}`)
    at = next
  }
}

test('the converter is valid bash and its panel table is complete for the four panels it converts', linux, () => {
  assert.equal(spawnSync('bash', ['-n', script]).status, 0)
  const facts = 'P_LABEL P_MARKER P_VERSION_FILE P_MEASURED P_EXPORT P_SERVICES P_PACKAGES P_SOURCES P_MOVE P_DATA P_USERS P_SETTINGS P_UNMOUNT P_MONITOR P_CRON_MARK P_MAILDIRS P_MAILDIR_SUB P_FIREWALL_NOTE'
  const check = spawnSync('bash', ['-c', `source "$1"; echo "\${PANELS[*]}"
    for p in "\${PANELS[@]}"; do
      unset ${facts}
      "panel_$p"
      for v in ${facts}; do declare -p "$v" > /dev/null 2>&1 || echo "$p lacks $v"; done
      for f in accounts facts php mysql; do declare -F "\${p}_$f" > /dev/null || echo "$p lacks \${p}_$f"; done
      # Taken by its own backup tool, or by the transfer's stream and then by nothing of its own.
      case "$P_EXPORT" in
        backup) declare -F "\${p}_backup" > /dev/null || echo "$p lacks \${p}_backup" ;;
        stream) ! declare -F "\${p}_backup" > /dev/null || echo "$p keeps \${p}_backup" ;;
        *) echo "$p is taken by $P_EXPORT" ;;
      esac
      echo "$p $P_EXPORT"
    done
    # A panel that is refused has no table, and the product, not this script, knows the PHP versions.
    for f in panel_directadmin php_installable php_nearest hestia_backups_back; do ! declare -F "$f" > /dev/null || echo "$f is still here"; done`, 'table', script], { encoding: 'utf8' })
  assert.equal(check.stdout.trim(), 'cpanel plesk hestia cyberpanel\ncpanel backup\nplesk stream\nhestia stream\ncyberpanel stream', check.stdout + check.stderr)
})

const markers = {
  'cPanel & WHM': 'usr/local/cpanel/cpanel', Plesk: 'usr/local/psa/version', HestiaCP: 'usr/local/hestia/conf/hestia.conf',
  CyberPanel: 'usr/local/CyberCP/version.txt',
}

test('the survey names the panel it finds and writes nothing', linux, t => {
  for (const [label, marker] of Object.entries(markers)) {
    const { root, run } = server(t)
    put(root, marker, label === 'CyberPanel' ? '{"version": "3.0", "build": 22}' : '18.0.83 Ubuntu')
    const got = run('survey')
    assert.match(got.stdout, new RegExp('^Panel +' + label, 'm'), got.stdout + got.stderr)
    if (label === 'Plesk') assert.match(got.stdout, /accounts of Plesk could not be listed/)
    assert.ok(!existsSync(join(root, 'var/xpanel-conversion')), 'a survey writes nothing')
  }
})

test('DirectAdmin is recognised and refused by every step', linux, t => {
  const { root, run } = server(t)
  put(root, 'usr/local/directadmin/directadmin')
  const got = run('survey')
  assert.equal(got.status, 2)
  assert.match(got.stdout, /^Panel +DirectAdmin$/m)
  assert.match(got.stdout, /DirectAdmin is recognised and not converted: its layout was not read on a licensed server/)
  for (const step of [['capture'], ['convert', '--dry-run']]) assert.match(run(...step).stderr, /DirectAdmin is recognised and not converted/)
  assert.ok(!existsSync(join(root, 'var/xpanel-conversion')))
})

const refused = (t, change, reasons, options) => {
  const { root, run } = server(t, options)
  put(root, markers.HestiaCP, "VERSION='1.10.11'\n")
  change(root)
  const got = run('survey')
  assert.equal(got.status, 2, got.stdout + got.stderr)
  for (const reason of reasons) assert.match(got.stdout, reason)
  return run
}

test('the survey refuses a system xPanel does not install on, in plain words', linux, t => {
  refused(t, () => {}, [/xPanel installs on Debian 12 and 13, not on Debian GNU\/Linux 11/], { os: 'ID=debian\nVERSION_ID="11"\nPRETTY_NAME="Debian GNU/Linux 11"\n' })
  refused(t, () => {}, [/xPanel does not install on Fedora Linux 41/], { os: 'ID=fedora\nVERSION_ID="41"\nPRETTY_NAME="Fedora Linux 41"\n' })
  refused(t, root => put(root, 'opt/xpanel/current/version'),
    [/xPanel installs on Ubuntu 22\.04, 24\.04 and 26\.04, not on Ubuntu 20\.04/, /this is a container \(lxc\)/, /xPanel is already installed/],
    { os: 'ID=ubuntu\nVERSION_ID="20.04"\nPRETTY_NAME="Ubuntu 20.04"\n', virt: 'lxc' })
  const none = server(t).run('survey')
  assert.equal(none.status, 2)
  assert.match(none.stdout, /no control panel was found here/)
})

test('neither a backup nor a conversion starts on a server the survey refuses', linux, t => {
  const two = refused(t, root => put(root, markers.Plesk, '18'), [/more than one control panel is installed \(plesk hestia\)/])
  for (const step of [['capture'], ['convert', '--dry-run'], ['convert', '--yes']]) assert.match(two(...step).stderr, /more than one control panel/)
})

test('the survey lists accounts, the PHP versions in use and what convert removes, from the panel\'s own files', linux, t => {
  const { root, run } = hestia(t)
  put(root, 'var/lib/mysql/alice_shop/orders.ibd', 'x'.repeat(3 << 20))
  const before = tree(root)
  const got = run('survey')
  assert.equal(got.status, 0, got.stdout + got.stderr)
  assert.match(got.stdout, /Panel +HestiaCP 1\.10\.11/)
  // One compressed backup and one new copy of each account, and the dumps of the largest account's
  // databases while its backup is taken: 3 MiB held, 3 + 3 + 3 needed.
  assert.match(got.stdout, /^Space +the accounts hold 3 MiB; their backups and new copies, with the database dumps of the largest, need about 9 MiB;/m)
  assert.match(got.stdout, /Accounts \(2\)/)
  assert.match(got.stdout, /^ {2}alice +1 +1 +1 +\d+$/m)
  // Which versions can be installed is xPanel's to say, once it is there: the survey keeps no list.
  assert.match(got.stdout, /PHP 5\.5 is in use\n {2}- PHP 8\.2 is in use\n {2}- xPanel installs each version it builds for this system/)
  assert.doesNotMatch(got.stdout, /can be installed here|will run on PHP/)
  assert.match(got.stdout, /7 services: apache2 dovecot exim4 hestia mariadb nginx php8\.2-fpm/)
  assert.match(got.stdout, /5 packages of HestiaCP/)
  assert.match(got.stdout, /This server can be converted/)
  assert.equal(tree(root), before, 'a survey changes nothing')
  assert.equal(read(root, 'calls.log'), '')
})

test('the survey reads cPanel on Enterprise Linux from its files, with no licence and no API', linux, t => {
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
  assert.match(cpanel.stdout, /PHP 5\.6 is in use/)
  assert.match(cpanel.stdout, /3 packages of cPanel & WHM/)
})

test('the survey refuses what the conversion could not move, and a sign-in it would remove', linux, t => {
  const { root, run, shell, env } = hestia(t, ['alice'])
  put(root, 'proc/mounts', `/dev/sdb1 ${root}/home/alice ext4 rw 0 0\n`)
  const got = run('survey')
  assert.equal(got.status, 2, got.stdout + got.stderr)
  assert.match(got.stdout, /This server cannot be converted:\n {2}- \/home\/alice is a mount point, and a mounted filesystem cannot be moved aside/)

  // The same list, asked for directly: what is mounted below a folder, and who can still sign in.
  const obstacles = more => spawnSync('bash', ['-c', 'source "$1"; read_os; detect_panel; list_accounts; obstacles', 'converter', script],
    { encoding: 'utf8', env: { ...env, ...more } }).stdout
  put(root, 'proc/mounts', `nfs:/x ${root}/home/alice/web/alice.test/public_html/media nfs rw 0 0\n`)
  assert.match(obstacles(), /^\/home\/alice\/web\/alice\.test\/public_html\/media is mounted below \/home\/alice, which the conversion moves and 'forget' deletes: unmount it first\n$/)
  put(root, 'proc/mounts', '')
  assert.equal(obstacles(), '')
  assert.match(obstacles({ SUDO_USER: 'alice' }), /you are signed in as alice, a user of the old panel that the conversion removes/)
  put(root, 'root-login', 'no')
  assert.match(obstacles(), /root may not sign in over SSH here \(PermitRootLogin no\)/)
  rmSync(join(root, 'root/.ssh/authorized_keys'))
  assert.match(obstacles(), /root has no key to sign in with/)
  // An administrator whom the conversion leaves alone needs no key for root.
  assert.equal(obstacles({ SUDO_USER: 'ubuntu' }), '')
  assert.equal(shell('system_path /var/lib && ! system_path /var/lib/mysql && echo kept').stdout, 'kept\n')
})

test('capture proves each backup readable, names a failed account and keeps what it compares with later', linux, t => {
  const { root, run, work } = hestia(t)
  put(root, 'refuse-carol')
  const got = run('capture')
  assert.equal(got.status, 1, got.stdout + got.stderr)
  assert.match(got.stderr, /1 account\(s\) have no readable backup; nothing else was changed/)
  assert.equal(state(root).accounts.alice.capture, 'done')
  assert.deepEqual(state(root).accounts.alice.read.domains, ['alice.test', 'old.alice.test'])
  assert.equal(state(root).accounts.carol.capture, 'failed')
  assert.match(state(root).accounts.carol.reason, /^the backup could not be made: the archive of carol was not written$/)
  assert.deepEqual(state(root).steps, { survey: 'done', capture: 'failed' })
  // Site answers, mailbox and row counts and the server's settings are kept beside the backups.
  assert.equal(read(work, 'probe-before.tsv'), ['site\talice.test\t200', 'site\tcarol.test\t200', 'mail\tinfo@alice.test\t1',
    'mail\tinfo@carol.test\t1', 'db\talice_shop\t2 tables\t6 rows', 'db\tcarol_shop\t1 tables\t3 rows', ''].join('\n'))
  assert.ok(read(work, 'server/root-crontab').includes('own-job.sh'))
  assert.ok(existsSync(join(work, 'server/files', root, 'usr/local/hestia/conf/hestia.conf')))
  assert.match(read(work, 'server/firewall/iptables'), /--dport 8083/)
  // Taken by the transfer's stream: HestiaCP's own backups and its list of them stay as they were.
  assert.equal(read(root, 'backup/alice.2026-12-01_00-00-00.tar'), 'older')
  assert.equal(read(root, 'usr/local/hestia/data/users/alice/backup.conf'), "BACKUP='alice.2026-12-01_00-00-00.tar'\n")
  assert.deepEqual(readdirSync(join(root, 'backup')), ['alice.2026-12-01_00-00-00.tar'])
  assert.equal(state(root).accounts.alice.file, 'hestia-alice.tar.gz')
  assert.equal(statSync(join(work, 'accounts/hestia-alice.tar.gz')).mode & 0o777, 0o600)
  assert.match(read(root, 'backups.log'), /^stream hestia alice 0 700\nstream hestia carol 0 700\n$/)
  // The export's private folder, and the database sign-in in it, go with the run; its log stays.
  assert.deepEqual(readdirSync(work).filter(name => name.startsWith('.')), [])
  assert.equal(read(work, 'accounts/carol.log'), 'the archive of carol was not written\n')
  assert.equal(read(root, 'calls.log'), '', 'capture changes nothing on the server')
})

test('a backup is as old as the run that made it: every capture takes it again', linux, t => {
  const { root, run, work } = hestia(t, ['alice'])
  assert.equal(run('capture').status, 0)
  assert.equal(read(work, 'accounts/hestia-alice.tar.gz'), 'tar 1\n')
  const named = run('capture', 'alice', 'nobody')
  assert.equal(named.status, 1)
  assert.match(named.stdout, /no account named nobody on this server/)
  assert.equal(read(root, 'backups.log').match(/alice/g).length, 2)
  assert.equal(read(work, 'accounts/hestia-alice.tar.gz'), 'tar 2\n')
  assert.deepEqual(readdirSync(join(work, 'accounts')).filter(name => name.includes('.tar')), ['hestia-alice.tar.gz'])
  assert.equal(state(root).steps.capture, 'done', 'named accounts leave the step as it was')
})

test('an unreadable backup fails its account, and the report names what is in no backup', linux, t => {
  const { root, run, work } = hestia(t)
  put(root, 'content-carol', 'bad')
  put(root, 'unread-alice')
  assert.equal(run('capture').status, 1)
  assert.match(state(root).accounts.carol.reason, /the backup is not readable: the archive is not a panel backup/)
  const report = run('report')
  assert.equal(report.status, 0, report.stderr)
  assert.match(report.stdout, /alice +backup done +import not run +2 domains, 1 databases, 1 mailboxes/)
  assert.match(report.stdout, /carol +backup failed +import not run/)
  assert.match(report.stdout, /reset: the password of alice was not kept/)
  assert.match(report.stdout, /not compared: the import has not finished/)
  // What the backup could not read is named, never passed over.
  assert.match(report.stdout, /NOT IN THE BACKUP: some files could not be read \(1 messages\); they stay in the old home/)
  const alice = JSON.parse(read(work, 'report.json')).accounts.alice
  assert.deepEqual([alice.capture, alice.unread], ['done', 1])
})

test('an account the panel no longer lists is dropped from the conversion, with its earlier backup', linux, t => {
  const { root, run, work } = hestia(t, ['alice'])
  // The record of an earlier capture, made when carol was still an account of the panel.
  put(work, 'accounts/carol.2026-12-20_00-00-01.tar', 'tar')
  put(work, 'state.json', JSON.stringify({ panel: 'hestia', steps: { survey: 'done', capture: 'done' },
    accounts: { carol: { user: 'carol', home: '/home/carol', capture: 'done', file: 'carol.2026-12-20_00-00-01.tar' } } }))
  const got = run('capture')
  assert.equal(got.status, 0, got.stdout + got.stderr)
  assert.deepEqual(Object.keys(state(root).accounts), ['alice'])
  assert.ok(!existsSync(join(work, 'accounts/carol.2026-12-20_00-00-01.tar')))
  assert.match(got.stdout, /carol is no longer an account of HestiaCP: it was taken out of the conversion/)
  // Said when it happened and kept: a later report still has it.
  assert.match(run('report').stdout, /Notices\n {2}- carol is no longer an account of HestiaCP/)
})

test('one step runs at a time, and a record that cannot be read stops every step', linux, t => {
  const { root, run, env, work } = hestia(t, ['alice'])
  mkdirSync(join(root, 'run'))
  const busy = spawnSync('flock', ['-n', join(root, 'run/xpanel-conversion.lock'), 'bash', script, 'capture'], { encoding: 'utf8', env })
  assert.equal(busy.status, 1)
  assert.match(busy.stderr, /another step of the conversion is running on this server/)
  assert.ok(!existsSync(work))

  put(work, 'state.json', '{"panel": "hestia", "steps": {"retire"')
  put(work, 'accounts/alice.tar', 'the only copy')
  for (const step of [['capture'], ['convert', '--yes'], ['report'], ['forget', '--yes', '--accept-loss']]) {
    const got = run(...step)
    assert.equal(got.status, 1, step.join(' '))
    assert.match(got.stderr, /the conversion record .*state\.json cannot be read, and no step guesses what it held/)
  }
  assert.equal(read(work, 'accounts/alice.tar'), 'the only copy')
  assert.equal(read(root, 'calls.log'), '')
})

test('the probes take their lists from the panel, and what gave no answer is "not probed"', linux, t => {
  const { root, shell } = hestia(t)
  put(root, 'dead-sites', 'carol.test\n')
  put(root, 'db-tables', [['alice_shop', 'orders'], ['alice_shop', 'we`ird'], ['carol_shop', 'uncounted'], ['empty', '']]
    .map(row => row.map(hex).join('\t')).join('\n') + '\n')
  put(root, 'usr/local/hestia/data/users/alice/mail/alice.test.conf', "ACCOUNT='info' QUOTA='1'\nACCOUNT='sales' QUOTA='1'\n")
  put(root, 'usr/local/hestia/data/users/alice/db.conf', "DB='alice_shop' TYPE='mysql'\nDB='alice_old' TYPE='mysql'\n")
  const got = shell('read_os; detect_panel; list_accounts; mkdir -p "$WORK"; read_facts; probe_before_sites; probe_before_data; cat "$WORK/probe-before.tsv"')
  assert.equal(got.status, 0, got.stderr)
  assert.deepEqual(got.stdout.trim().split('\n').sort(), [
    'db\talice_old\tnot probed', 'db\talice_shop\t2 tables\t6 rows', 'db\tcarol_shop\tnot probed', 'db\tempty\t0 tables\t0 rows',
    'mail\tinfo@alice.test\t1', 'mail\tinfo@carol.test\t1', 'mail\tsales@alice.test\tnot probed',
    'site\talice.test\t200', 'site\tcarol.test\tnot probed'])
  // The backtick in a table's name is doubled: the name stays a name.
  assert.ok(read(root, 'sql.log').includes(`select '${hex('alice_shop')}', count(*) from \`alice_shop\`.\`we\`\`ird\`;`), read(root, 'sql.log'))
})

test('a dry run of convert runs the checks, prints the ordered plan and changes nothing', linux, t => {
  const { root, run, work } = hestia(t)
  const before = tree(root)
  const got = run('convert', '--dry-run', '--', '--artifact=/root/xpanel-release-1.2.3.tar.gz', '--artifact-sha256=abc')
  assert.equal(got.status, 0, got.stdout + got.stderr)
  const out = got.stdout
  inOrder(out, ['A. Checks before anything changes: passed', 'B. Ask every one of 2 sites', 'C. Retire HestiaCP', '1. Keep the user list',
    '2. Stop and disable 7 services', 'would stop hestia.service', '3. Move the accounts\' data',
    'would move /etc/cron.d/hestia-proc to', 'would move /var/spool/exim4 to', 'would move /var/log/apache2 to',
    'would move /var/lib/mysql to', 'would move /home/alice to',
    '4. Remove 5 packages', 'would remove hestia-nginx', '5. Move what is left', 'would move /usr/local/hestia to',
    '6. Delete 4 users', 'would delete user alice_ftp',
    '7. Take the old panel\'s jobs', 'would remove: 15 02 * * * sudo /usr/local/hestia/bin/v-update-sys-queue daily',
    'D. Update every package of the system (apt-get dist-upgrade)', 'E. Install xPanel', 'F. Leave the packages nothing needs',
    'G. Install the PHP versions', 'H. Import every account', 'I. Ask the sites and count again'])
  assert.match(out, /install\.sh --new-install --with-mail --with-ftp --with-mariadb --with-dns --dns-address=10\.0\.0\.5 --artifact=\/root\/xpanel-release-1\.2\.3\.tar\.gz --artifact-sha256=abc/)
  assert.match(out, /would move \/etc\/apt\/sources\.list\.d\/hestia\.list to .*\/old-panel\/etc\/apt\/sources\.list\.d\/hestia\.list/)
  assert.match(out, /would move \/home\/carol to .*\/data\/home\/carol/)
  // Only the panel's users and the accounts': never root, the administrator or the system's own packages.
  assert.doesNotMatch(out, /would delete user (root|ubuntu)\b/)
  assert.doesNotMatch(out, /would move \/home\/ubuntu|would remove (openssh-server|libc6)|own-job/)
  assert.equal(tree(root), before, 'a dry run changes nothing')
  assert.ok(!existsSync(work))
  // It asked the package manager and the installer, as the real run does, and nothing else.
  assert.match(read(root, 'calls.log'), /^apt-get -y -q -o DPkg::Lock::Timeout=600 update\ninstall --new-install .* --artifact-sha256=abc --dry-run\n$/)
})

test('what stands in the way is found before anything changes, and a dry run reports the same', linux, t => {
  const { root, run, work } = hestia(t)
  put(root, 'sources-broken')
  put(root, 'installer-refuses')
  put(root, 'purge-refused')
  put(root, 'packages', read(root, 'packages') + 'mysql-community-server\n')
  put(root, 'proc/mounts', `/dev/sdb1 ${root}/var/lib/mysql ext4 rw 0 0\n`)
  const reasons = [/the package manager cannot read its sources \(apt-get update fails\)/,
    /the package manager refuses to remove the old panel: Unable to correct problems/,
    /the database server package mysql-community-server is installed and the conversion would not remove it/,
    /the installer refuses the release in its own dry run: ERROR: the release archive is not signed/,
    /\/var\/lib\/mysql is a mount point/]
  const planned = run('convert', '--dry-run', '--autoremove')
  assert.equal(planned.status, 2, planned.stdout + planned.stderr)
  assert.match(planned.stdout, /A\. Checks before anything changes: REFUSED/)
  assert.match(planned.stdout, /F\. Remove the packages nothing needs any more/)
  for (const reason of reasons) assert.match(planned.stdout, reason)
  const real = run('convert', '--yes')
  assert.equal(real.status, 1)
  for (const reason of reasons) assert.match(real.stderr, reason)
  assert.match(real.stderr, /nothing was changed/)
  assert.doesNotMatch(read(root, 'calls.log'), /systemctl|userdel|purge|crontab/)
  assert.ok(existsSync(join(root, 'home/alice')) && !existsSync(join(work, 'moved.tsv')))
})

test('convert asks on a terminal, inside a session that survives a dropped connection', linux, t => {
  const { root, run, runWith, env, work } = hestia(t, ['alice'])
  // A real conversion runs on a machine that may be lost only; the plan is open to every server.
  for (const closed of ['', '0', 'yes']) {
    const refused = runWith({ XPANEL_CONVERSION_TRIAL: closed }, 'convert', '--yes')
    assert.equal(refused.status, 1)
    assert.match(refused.stderr, /has not passed on a real server yet, so this release only plans it: add --dry-run/)
    assert.doesNotMatch(runWith({ XPANEL_CONVERSION_TRIAL: closed }, 'convert', '--dry-run').stderr, /only plans it/)
  }
  assert.match(runWith({ TMUX: '' }, 'convert', '--yes').stderr, /run this inside tmux, screen or a systemd unit/)
  assert.match(run('convert').stderr, /there is no terminal to ask on: run this in one, or add --yes/)
  assert.ok(!existsSync(work))
  // A unit of systemd counts as such a session; so does the operator's own word.
  for (const session of [{ TMUX: '', INVOCATION_ID: 'unit' }, { TMUX: '', STY: 'screen' }]) assert.match(runWith(session, 'convert').stderr, /there is no terminal to ask on/)
  assert.match(runWith({ TMUX: '' }, 'convert', '--this-terminal').stderr, /there is no terminal to ask on/)

  if (spawnSync('script', ['--version']).status !== 0) return t.diagnostic('no script(1) here: the question itself was not asked')
  const asked = spawnSync('script', ['-qec', `bash ${script} convert`, '/dev/null'], { encoding: 'utf8', env, input: 'n\n' })
  const said = asked.stdout.replace(/\r/g, '')
  assert.match(said, /Server: +HestiaCP 1\.10\.11 with 1 account\(s\) and 1 site\(s\)\./)
  assert.match(said, /Every\n +site, mailbox and database is offline from now until its account is imported again/)
  assert.match(said, /every package of the system is upgraded to its newest version \(apt-get dist-upgrade\)/)
  assert.match(said, /Undo: +there is none from here\. Only a snapshot of the machine/)
  // A streamed account's backup is xPanel's import archive: the old panel's restore cannot take it.
  assert.match(said, /put back by hand what \S+moved\.tsv\n +lists\. The accounts' backups are xPanel's own archives, which HestiaCP cannot restore\./)
  assert.match(said, /Convert this server now\? \[y\/N\]/)
  assert.match(said, /not converted; nothing was changed/)
  assert.doesNotMatch(read(root, 'calls.log'), /systemctl|userdel|purge/)
  assert.ok(existsSync(join(root, 'home/alice')))
})

test('a last backup that fails starts the stopped services again and removes nothing', linux, t => {
  const { root, run, work } = hestia(t)
  put(root, 'refuse-carol')
  const got = run('convert', '--yes')
  assert.equal(got.status, 1, got.stdout + got.stderr)
  assert.match(got.stderr, /1 account\(s\) have no readable last backup \(named above\): nothing was removed/)
  inOrder(read(root, 'calls.log'), ['systemctl stop apache2.service', 'systemctl stop dovecot.service', 'systemctl stop exim4.service',
    'systemctl stop nginx.service', 'systemctl start apache2.service dovecot.service exim4.service nginx.service'])
  assert.doesNotMatch(read(root, 'calls.log'), /disable|userdel|purge/)
  assert.equal(state(root).steps.retire, undefined)
  assert.ok(existsSync(join(root, 'home/carol')) && !existsSync(join(work, 'moved.tsv')))
})

test('a server that cannot be stopped ends the run: what was stopped starts again', linux, t => {
  const { root, run } = hestia(t, ['alice'])
  put(root, 'units', 'apache2.service\nnginx.service\n')
  stub(root, 'usr/bin/systemctl', read(root, 'usr/bin/systemctl').replace('stop) ', 'stop) [[ "$2" != nginx.service ]] || exit 1; '))
  const stuck = run('convert', '--yes')
  assert.equal(stuck.status, 1)
  assert.match(stuck.stderr, /nginx\.service could not be stopped: the last backups would not be complete/)
  assert.match(read(root, 'calls.log'), /systemctl stop apache2\.service\nsystemctl start apache2\.service\n$/)
  assert.ok(!existsSync(join(root, 'backups.log')), 'no backup was started')
})

test('convert retires the old panel and installs xPanel; an API that does not answer stops it with its own words', linux, t => {
  const { root, run, work } = hestia(t, ['alice'])
  put(root, 'api/down')
  const got = run('convert', '--yes')
  assert.equal(got.status, 1, got.stdout + got.stderr)
  assert.match(got.stderr, /xPanel did not list its PHP versions: xwhmapi: the xPanel API service is unreachable: connection refused\. Run .* convert' again: it goes on from here/)
  // The record a later run goes on from: the one the tests below start with.
  assert.deepEqual(state(root).steps, { ...afterInstall, php: 'running' })
  const made = installed(t, {}, ['alice']).record.accounts.alice
  assert.deepEqual({ ...state(root).accounts.alice, file: made.file, read: { ...state(root).accounts.alice.read, domains: [], php: [], notices: [] } },
    { ...made, read: { ...made.read, domains: [], php: [], notices: [] } })
  inOrder(read(root, 'calls.log'), ['apt-get -y -q -o DPkg::Lock::Timeout=600 update', 'install --new-install', '--dry-run',
    'systemctl stop apache2.service', 'systemctl disable --now hestia.service',
    'apt-get -y -q -o DPkg::Lock::Timeout=600 --allow-change-held-packages purge -- apache2 hestia hestia-nginx mariadb-server php8.2-fpm',
    'pkill -KILL -u alice', 'userdel alice', 'crontab -', 'systemctl daemon-reload', 'systemctl start cron',
    'apt-get -y -q -o DPkg::Lock::Timeout=600 update', 'dist-upgrade',
    'install --new-install --with-mail --with-ftp --with-mariadb --with-dns --dns-address=10.0.0.5\n'])
  // The queue and the logs left before the package manager could delete them; nothing is removed but packages.
  assert.doesNotMatch(read(root, 'calls.log'), /the logs were still in place|autoremove|systemctl start apache2/)
  const moved = read(work, 'moved.tsv')
  for (const path of ['/home/alice', '/var/lib/mysql', '/usr/local/hestia', '/etc/cron.d/hestia-proc', '/var/spool/exim4', '/var/log/apache2']) {
    assert.match(moved, new RegExp(`^${path}\t`, 'm'))
  }
  assert.equal(read(work, 'data/home/alice/web/alice.test/public_html/index.php'), '<?php echo 1;')
  assert.equal(read(work, 'old-panel/var/spool/exim4/input/1tAbCd-000001-AB-H'), 'a message that waits\n')
  assert.ok(existsSync(join(root, 'home/ubuntu/notes.txt')))
  assert.equal(read(root, 'root-crontab'), '0 3 * * * /root/own-job.sh\n')
  assert.equal(statSync(work).mode & 0o777, 0o700)
  // What was said on the way is in the record: the report of any later day has it.
  const report = run('report').stdout
  assert.match(report, /Taken out of the schedule of root[^\n]*\n {2}15 02 \* \* \* sudo \/usr\/local\/hestia\/bin\/v-update-sys-queue daily/)
  assert.match(report, /- 1 message\(s\) waited in the old mail server's queue and were not sent/)
  assert.match(report, /'apt-get -s autoremove --purge' lists them/)
})

test('the next run goes on from the record: PHP from what xPanel builds, an imported account left alone', linux, t => {
  const { root, run, work, record, save } = installed(t, { php: 'running' }, ['alice'])
  record.accounts.alice.read.php = ['8.2', '9.0']
  Object.assign(record.accounts.alice, { import: 'done', importId: 'imp-alice' })
  save()
  put(root, 'home/alice/mail/alice.test/info/cur/1', 'mail')
  const got = run('convert', '--yes', '--autoremove')
  assert.equal(got.status, 0, got.stdout + got.stderr)
  assert.deepEqual(state(root).steps, { ...afterInstall, tidy: 'done', import: 'done', probe: 'done' })
  assert.equal(read(root, 'calls.log'), 'apt-get -y -q -o DPkg::Lock::Timeout=600 autoremove --purge\n')
  // xPanel says what it builds; the list is read again after an install, which changes its revision.
  assert.equal(read(root, 'api/calls.log'), ['GET /api/server/php/manage', 'POST /api/server/php/manage/apply expectedRevision=php-1 version=8.2 operation=install-version --no-wait',
    'GET /api/jobs/job-1', 'GET /api/server/php/manage', ''].join('\n'))
  assert.match(got.stdout, /PHP 8\.2 is installed/)
  assert.match(got.stdout, /PHP 9\.0 is not built for this system: its sites run on the nearest installed version, named in each account's notices/)
  assert.match(got.stdout, /site answers +1 the same, 0 different, 0 not probed\n {2}mailbox counts +1 the same, 0 different, 0 not probed\n {2}database counts +1 the same, 0 different, 0 not probed/)
  assert.equal(run('forget', '--yes').status, 0)
  assert.ok(!existsSync(work))
})

test('every account is imported through the API, with what its backup holds', linux, t => {
  const { root, run, work } = installed(t)
  const got = run('convert', '--yes')
  assert.equal(got.status, 0, got.stdout + got.stderr)
  assert.deepEqual([state(root).steps.import, state(root).steps.probe], ['done', 'done'])
  inOrder(read(root, 'api/calls.log'), ['POST /api/transfers/cpanel-imports filename=hestia-alice.tar.gz inbox:=true --no-wait', 'GET /api/transfers/cpanel-imports',
    'PATCH /api/transfers/cpanel-imports/imp-alice action=import expectedRevision=rev-a planFromSource:=true cleanup:=[0,1] importMailRouting:=false',
    'GET /api/transfers/cpanel-imports', 'POST /api/transfers/cpanel-imports filename=hestia-carol.tar.gz inbox:=true',
    'PATCH /api/transfers/cpanel-imports/imp-carol action=import'])
  assert.deepEqual(Object.values(state(root).accounts).map(a => [a.import, a.result]), [['done', { username: 'alice' }], ['done', { username: 'carol' }]])
  // What the import says of a PHP version xPanel does not build is the account's notice, in the import's words.
  assert.match(got.stdout, /carol +backup done +import done[^\n]*\n +partial: PHP 5\.5 is not built for this system, so old\.carol\.test would run on PHP 7\.4/)
  assert.deepEqual(JSON.parse(read(work, 'report.json')).differences, [])
  assert.equal(read(root, 'calls.log'), '')
})

test('a refused import is reported with the API\'s reason, and a PHP version that cannot be installed is a notice', linux, t => {
  const { root, run } = installed(t, { php: 'running' }, ['carol'])
  put(root, 'api/php-refused')
  put(root, 'api/import-fails-carol')
  const got = run('convert', '--yes')
  assert.equal(got.status, 1, got.stdout + got.stderr)
  assert.match(got.stderr, /1 account\(s\) were not imported and 1 answer\(s\) differ from the server before/)
  assert.ok(state(root).notices.some(n => /^PHP 8\.2 could not be installed \(the reviewed PHP change can no longer be applied\): its sites run on the nearest/.test(n)))
  assert.equal(state(root).accounts.carol.import, 'failed')
  assert.match(state(root).accounts.carol.importReason, /^the database carol_shop could not be created\. Its backup is kept with its import record/)
  assert.deepEqual([state(root).steps.php, state(root).steps.import, state(root).steps.probe], ['done', 'failed', 'differs'])
  assert.match(got.stdout, /DIFFERENT mail info@carol\.test: before 1, now absent/)
})

test('a backup xPanel does not take stays in its inbox, with the API\'s reason', linux, t => {
  const { root, run, record, save } = installed(t, {}, ['alice'])
  put(root, 'api/upload-refused')
  const got = run('convert', '--yes')
  assert.equal(got.status, 1)
  assert.match(state(root).accounts.alice.importReason, /^another import of this backup is in progress\. Its backup waits in xPanel's inbox/)
  assert.ok(existsSync(join(root, 'var/lib/xpanel/state/server/transfers/inbox', state(root).accounts.alice.file)))

  // An import record that xPanel no longer lists is said so, with where the account's data still is.
  record.accounts.alice.importId = 'imp-removed'
  save()
  assert.equal(run('convert', '--yes').status, 1)
  assert.match(state(root).accounts.alice.importReason,
    /^xPanel no longer lists the import record imp-removed of this account\. Its backup went with that record; the account's files, databases and mail are in .*\/data/)
  assert.doesNotMatch(read(root, 'api/calls.log'), /PATCH/)
})

test('a difference from the server before fails the comparison', linux, t => {
  const { root, run } = installed(t, {}, ['alice'])
  put(root, 'api/lose-mail-alice')
  const got = run('convert', '--yes')
  assert.equal(got.status, 1, got.stdout + got.stderr)
  assert.match(got.stderr, /0 account\(s\) were not imported and 1 answer\(s\) differ from the server before/)
  assert.deepEqual([state(root).steps.import, state(root).steps.probe], ['done', 'differs'])
  assert.match(got.stdout, /mailbox counts +0 the same, 1 different, 0 not probed\n/)
  assert.match(got.stdout, /DIFFERENT mail info@alice\.test: before 1, now absent/)
})

test('forget names what exists only in the conversion folder and deletes it only when told to accept the loss', linux, t => {
  const { run, work, record, save } = installed(t, { import: 'failed', probe: 'differs' })
  Object.assign(record.accounts.alice, { import: 'done', unread: 1 })
  record.accounts.carol.import = 'failed'
  save()
  put(work, 'accounts/alice.log', 'tar: ./web/private.txt: Cannot open: Permission denied\n')
  const kept = run('forget', '--yes')
  assert.equal(kept.status, 1)
  assert.match(kept.stdout, /NOT IMPORTED: carol\. Its files, databases and mail exist only in the conversion folder/)
  assert.doesNotMatch(kept.stdout, /NOT IMPORTED: alice/)
  assert.match(kept.stdout, /IN NO BACKUP, of alice: tar: \.\/web\/private\.txt: Cannot open: Permission denied/)
  assert.match(kept.stdout, /NOT PROVED: the comparison with the server before is differs/)
  assert.match(kept.stderr, /nothing was deleted\..*forget --accept-loss/)
  assert.ok(existsSync(join(work, 'data/home/carol/web/carol.test/public_html/index.php')))
  assert.match(run('forget', '--accept-loss').stderr, /there is no terminal to ask on/)
  assert.equal(run('forget', '--yes', '--accept-loss').status, 0)
  assert.ok(!existsSync(work))
})

test('forget keeps the only copy of an unfinished conversion, and refuses with a mount inside what it deletes', linux, t => {
  const { root, run, work, record, save } = installed(t, { install: 'running' })
  assert.match(run('forget', '--yes', '--accept-loss').stderr, /the conversion is not finished: the old panel's data in .* is the only copy/)
  assert.match(run('capture').stderr, /the old panel is already being retired: run .* convert' to go on/)

  Object.assign(record.steps, { install: 'done', import: 'done', probe: 'done' })
  for (const user of ['alice', 'carol']) record.accounts[user].import = 'done'
  save()
  // A folder on another filesystem that holds moved data is deleted with the conversion folder.
  const other = join(root, 'mnt/disk/.xpanel-conversion')
  put(other, 'data/srv/site/index.html', 'moved')
  put(work, 'moved.tsv', read(work, 'moved.tsv') + `/srv/site\t${other}/data/srv/site\n`)
  put(root, 'proc/mounts', `backup:/x ${other}/data/srv/site/media nfs rw 0 0\n`)
  assert.match(run('forget', '--yes').stderr, /\/data\/srv\/site\/media is mounted below .*\.xpanel-conversion, which this step deletes with everything in it: unmount it first/)
  assert.ok(existsSync(join(work, 'data/home/alice')) && existsSync(other))
  // Many mounts below it, as cPanel's jails make: the first is named, whatever follows it.
  const many = Array.from({ length: 4000 }, (_, i) => `backup:/x ${other}/data/srv/site/media/${i} nfs rw 0 0\n`).join('')
  put(root, 'proc/mounts', `backup:/x ${other}/data/srv/site/media nfs rw 0 0\n${many}`)
  assert.match(run('forget', '--yes').stderr, /\/data\/srv\/site\/media is mounted below .*\.xpanel-conversion, which this step deletes/)
  put(root, 'proc/mounts', '')
  assert.equal(run('forget', '--yes').status, 0)
  assert.ok(!existsSync(work) && !existsSync(other) && existsSync(join(root, 'mnt/disk')))
})

test('a suspended HestiaCP account and a CyberPanel site are taken by the stream, which the panels\' own backups are not', linux, t => {
  // HestiaCP's v-backup-user refuses a suspended account; the stream takes it as any other.
  const hestiaServer = hestia(t, ['alice'])
  put(hestiaServer.root, 'usr/local/hestia/data/users/alice/user.conf', "PACKAGE='default'\nSUSPENDED='yes'\n")
  const suspended = hestiaServer.run('capture')
  assert.equal(suspended.status, 0, suspended.stdout + suspended.stderr)
  assert.equal(state(hestiaServer.root).accounts.alice.capture, 'done')
  assert.match(read(hestiaServer.root, 'backups.log'), /^stream hestia alice 0 700\n$/)

  // A CyberPanel site is named by its domain, in the stream and in the archive's name.
  const { root, run, work } = server(t)
  put(root, markers.CyberPanel, '{"version": "3.0", "build": 22}')
  put(root, 'etc/passwd', 'root:x:0:0:root:/root:/bin/bash\nshop1234:x:1001:1001::/home/shop.test:/bin/bash\n')
  put(root, 'home/shop.test/public_html/index.html', 'shop')
  stub(root, 'usr/bin/mariadb', `[[ "$*" != *websiteFunctions_websites* ]] || printf 'shop.test\\tshop1234\\n'`)
  const site = run('capture')
  assert.equal(site.status, 0, site.stdout + site.stderr)
  assert.match(read(root, 'backups.log'), /^stream cyberpanel shop\.test 0 700\n$/)
  assert.deepEqual([state(root).accounts['shop.test'].capture, state(root).accounts['shop.test'].file], ['done', 'cyberpanel-shop.test.tar.gz'])
  assert.deepEqual(readdirSync(join(work, 'accounts')), ['cyberpanel-shop.test.tar.gz', 'shop.test.log'])
  for (const { root: r } of [hestiaServer, { root }]) {
    assert.doesNotMatch(spawnSync('grep', ['-r', 'fixture-database-password', join(r, 'var/xpanel-conversion')], { encoding: 'utf8' }).stdout, /password/)
  }
})

test('cPanel: its own jobs and exclusions go, an administrator\'s stay, and its service monitor is stopped first', linux, t => {
  const { root, shell } = server(t)
  put(root, 'etc/dnf/dnf.conf', '[main]\ngpgcheck=1\nexclude=bind-chroot dovecot* exim* filesystem p0f php* proftpd* pure-ftpd* kernel*\n')
  put(root, 'jobs', ['0 6 * * * /usr/local/cpanel/scripts/upcp --cron', '*/5 * * * * /scripts/restartsrv_httpd --check', '0 1 * * * find /var/cpanel/logs -mtime +30 -delete',
    '0 2 * * * /root/scripts/backup.sh', '0 3 * * * /home/bob/scripts/report.sh', ''].join('\n'))
  const got = shell(`panel_cpanel; echo "monitor \${P_MONITOR[*]}"; grep -E "$P_CRON_MARK" "$ROOT/jobs"
    cpanel_dnf_conf_write "$ROOT/etc/dnf/dnf.conf"; cat "$ROOT/etc/dnf/dnf.conf"`)
  assert.equal(got.status, 0, got.stderr)
  assert.equal(got.stdout, ['monitor tailwatchd', '0 6 * * * /usr/local/cpanel/scripts/upcp --cron', '*/5 * * * * /scripts/restartsrv_httpd --check',
    '0 1 * * * find /var/cpanel/logs -mtime +30 -delete', '[main]', 'gpgcheck=1', 'exclude=kernel*', ''].join('\n'))
  const kept = readdirSync(join(root, 'etc/dnf')).find(name => /^dnf\.conf\.bak\.\d{8}T\d{6}Z$/.test(name))
  assert.match(read(root, 'etc/dnf/' + kept), /exclude=bind-chroot dovecot\* /)
  // With nothing of an administrator's in it, the line goes.
  put(root, 'etc/dnf/dnf.conf', '[main]\nexclude=php* exim*\n')
  assert.equal(shell('cpanel_dnf_conf "$ROOT/etc/dnf/dnf.conf"').stdout, '[main]\n')
})
