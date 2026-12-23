import test from 'node:test'
import assert from 'node:assert/strict'
import { mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, utimesSync } from 'node:fs'
import { spawnSync } from 'node:child_process'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'

const script = fileURLToPath(new URL('./el-source-builds.sh', import.meta.url))

test('a source is built in the folder of the builds, never in /tmp, and leaves nothing there', { skip: process.platform !== 'linux' }, (t) => {
  const root = mkdtempSync(join(tmpdir(), 'xpanel-source-builds-'))
  t.after(() => rmSync(root, { recursive: true, force: true }))
  const builds = join(root, 'builds')
  // One build was killed long ago, another one runs.
  mkdirSync(join(builds, '.build.killed'), { recursive: true })
  mkdirSync(join(builds, '.build.running'))
  utimesSync(join(builds, '.build.killed'), 0, 0)
  // A server that mounts /tmp noexec: the build must not even look there.
  const out = spawnSync('bash', ['-c', `set -euo pipefail
die() { echo "$*" >&2; exit 1; }
install() { [[ "$1" != -d ]] || mkdir -p -- "\${@: -1}"; }
source "$1"
EL_SOURCE_BUILD_DIR="$2"
fetch_el_source() { printf '#!/bin/sh\\npwd\\n' > "$3/configure"; chmod +x "$3/configure"; }
make() { pwd >&2; }
install_el_mpm_itk
`, 'builds', script, builds], { encoding: 'utf8', env: { ...process.env, TMPDIR: join(root, 'no-such-tmp') } })
  assert.equal(out.status, 0, out.stderr)
  assert.match(out.stderr.trim(), new RegExp(`^${builds}/\\.build\\.\\w{8}$`))
  assert.deepEqual(readdirSync(builds), ['.build.running'])
})

test('a program the server works without is left out when its build fails, and the agent finds it missing', { skip: process.platform !== 'linux' }, (t) => {
  const builds = mkdtempSync(join(tmpdir(), 'xpanel-source-builds-'))
  t.after(() => rmSync(builds, { recursive: true, force: true }))
  const run = (what, ...args) => spawnSync('bash', ['-c', `set -euo pipefail
die() { echo "ERROR: $*" >&2; exit 1; }
install() { :; }
rpm() { echo 2.4.2; }
source "$1"
EL_SOURCE_BUILD_DIR="$2"
install_el_fts_xapian() { ${what}; echo unreachable-after-failure >&2; }
shift 2
optional_el_source_build "$@"
echo goes-on
`, 'builds', script, builds, ...args], { encoding: 'utf8' })
  const failed = run('false', 'fts-xapian', 'the mail search index', 'dovecot')
  assert.equal(failed.status, 0, failed.stderr)
  assert.equal(failed.stdout, 'goes-on\n')
  assert.match(failed.stderr, /^WARNING: the mail search index could not be built and is left out; the server builds it again by itself\.$/m)
  assert.doesNotMatch(failed.stderr, /unreachable/)
  assert.equal(readFileSync(join(builds, 'fts-xapian'), 'utf8'), '\n')
  const built = run(':', 'fts-xapian', 'the mail search index', 'dovecot')
  assert.doesNotMatch(built.stderr, /WARNING/)
  assert.equal(readFileSync(join(builds, 'fts-xapian'), 'utf8'), '2.4.2\n')
})
