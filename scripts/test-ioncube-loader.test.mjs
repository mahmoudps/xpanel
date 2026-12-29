import test from 'node:test'
import assert from 'node:assert/strict'
import { mkdtempSync, readFileSync, rmSync } from 'node:fs'
import { spawnSync } from 'node:child_process'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'

const script = fileURLToPath(new URL('./ioncube-loader.sh', import.meta.url))
const debian = { skip: spawnSync('dpkg-deb', ['--version']).status !== 0 }

// The packing with stand-ins for the server and the download, which leaves the files named in `made`.
function pack(t, php, { arch = 'amd64', made = `ioncube_loader_lin_${php}.so LICENSE.txt`, fetched = 0 } = {}) {
  const root = mkdtempSync(join(tmpdir(), 'xpanel-ioncube-'))
  t.after(() => rmSync(root, { recursive: true, force: true }))
  const ran = spawnSync('bash', ['-c', `set -euo pipefail
umask 022
die() { echo "$*" >&2; exit 1; }
source "$1"
AT="$2"
el_build_folder() { mkdir "$AT/build" && echo "$AT/build"; }
dpkg() { echo ${arch}; }
dpkg-query() { printf '%s\\n' /usr/lib/php /usr/lib/php/20230831 /usr/lib/php/20230831/calendar.so; }
fetch_el_source() { echo "$1 $2"; for f in ${made}; do echo "$f" > "$3/$f"; done; return ${fetched}; }
pack_ioncube_loader ${php} "$AT/out.deb"`, 'pack', script, root], { encoding: 'utf8' })
  return { ...ran, root, deb: join(root, 'out.deb') }
}

test('the package holds the Loader of its PHP version, its switch and its licence', debian, (t) => {
  const { status, stdout, stderr, root, deb } = pack(t, '8.3')
  assert.equal(status, 0, stderr)
  assert.match(stdout, /^https:\/\/downloads\.ioncube\.com\/\S+_x86-64_[\d.]+\.tar\.gz [0-9a-f]{64}$/m)
  assert.equal(spawnSync('ls', [root], { encoding: 'utf8' }).stdout, 'out.deb\n')
  const files = spawnSync('dpkg-deb', ['-c', deb], { encoding: 'utf8' }).stdout
  for (const file of [
    'usr/lib/php/20230831/ioncube_loader.so',
    'etc/php/8.3/mods-available/ioncube_loader.ini',
    'usr/share/doc/php8.3-ioncube-loader/copyright',
  ]) assert.match(files, new RegExp(`^-rw-r--r-- root/root .* \\./${file.replaceAll('.', '\\.')}$`, 'm'))
  const ini = spawnSync('dpkg-deb', ['--fsys-tarfile', deb], { maxBuffer: 1 << 24 }).stdout.toString('latin1')
  assert.match(ini, /; priority=00\nzend_extension=ioncube_loader\.so\n/)
  const about = spawnSync('dpkg-deb', ['-f', deb, 'Package', 'Version', 'Depends'], { encoding: 'utf8' }).stdout
  const release = readFileSync(new URL('../rust/crates/xpanel-os/src/validate.rs', import.meta.url), 'utf8')
    .match(/IONCUBE_LOADER_VERSION: &str = "([\d.]+)"/)[1]
  assert.equal(about, `Package: php8.3-ioncube-loader\nVersion: ${release}-1\nDepends: php8.3-common\n`)
})

test('each processor gets its own archive, and one without is refused', debian, (t) => {
  assert.match(pack(t, '8.4', { arch: 'arm64' }).stdout, /_aarch64_/)
  const refused = pack(t, '8.4', { arch: 'riscv64' })
  assert.equal(refused.status, 1)
  assert.match(refused.stderr, /no Loader for the processor of this server \(riscv64\)/)
})

test('no package comes of a failed download or a version ionCube left out', debian, (t) => {
  const failed = pack(t, '8.3', { fetched: 1 })
  assert.equal(failed.status, 1)
  assert.match(failed.stderr, /could not be fetched from ionCube/)
  const left = pack(t, '8.0', { made: 'LICENSE.txt' })
  assert.equal(left.status, 1)
  assert.match(left.stderr, /ionCube makes no Loader for PHP 8\.0\./)
  for (const { root } of [failed, left]) assert.equal(spawnSync('ls', [root], { encoding: 'utf8' }).stdout, '')
})
