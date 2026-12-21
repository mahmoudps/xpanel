import test from 'node:test'
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { spawnSync } from 'node:child_process'
import { fileURLToPath } from 'node:url'

const source = readFileSync(fileURLToPath(new URL('./install.sh', import.meta.url)), 'utf8')
const step = source.match(/^os_systemd_step\(\) \{\n[\s\S]*?\n\}\n/m)?.[0]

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
