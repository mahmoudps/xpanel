import test from 'node:test'
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { spawnSync } from 'node:child_process'
import { fileURLToPath } from 'node:url'

const source = readFileSync(fileURLToPath(new URL('./install.sh', import.meta.url)), 'utf8')
const step = source.match(/^os_systemd_step\(\) \{\n[\s\S]*?\n\}\n/m)?.[0]
const held = source.match(/^package_held_daemons\(\) \{\n[\s\S]*?\n\}\n/m)?.[0]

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

test('the package install holds back the port-80 daemons that do not run yet', { skip: process.platform !== 'linux' }, () => {
  assert.ok(held, 'package_held_daemons is missing from install.sh')
  // A fresh install: apache2 would start on port 80, which nginx already holds, and stay failed.
  assert.deepEqual(heldDaemons([]), ['apache2.service', 'lighttpd.service'])
  // A resumed install: the running apache2 stays free, so a package upgrade restarts it.
  assert.deepEqual(heldDaemons(['apache2.service']), ['lighttpd.service'])
  // The mask is lifted before a failed install stops the script.
  assert.match(source, /mapfile -t held_daemons < <\(package_held_daemons\)\n.*mask --runtime -- "\$\{held_daemons\[@\]\}".*\n(?:\s*#.*\n)*\s*package_status=0\n\s*apt-get install -y --no-install-recommends "\$\{PACKAGES\[@\]\}" \|\| package_status=\$\?\n.*unmask --runtime -- "\$\{held_daemons\[@\]\}".*\n\s*\(\(package_status == 0\)\) \|\| die /)
})
