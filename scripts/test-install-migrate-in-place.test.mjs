import test from 'node:test'
import assert from 'node:assert/strict'
import { chmodSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { spawnSync } from 'node:child_process'
import { fileURLToPath } from 'node:url'

const script = fileURLToPath(new URL('./install.sh', import.meta.url))
const linux = { skip: process.platform !== 'linux' }

/** The installer with `--migrate-in-place` and a stand-in xpanel-ctl that records each call. */
function migrate(t, args) {
  const dir = mkdtempSync(join(tmpdir(), 'install-inplace-'))
  t.after(() => rmSync(dir, { recursive: true, force: true }))
  const calls = join(dir, 'calls')
  const ctl = join(dir, 'xpanel-ctl')
  writeFileSync(ctl, `#!/bin/bash\nprintf '%s\\n' "$*" >> '${calls}'\n`)
  chmodSync(ctl, 0o755)
  const run = spawnSync('bash', [script, ...args], { encoding: 'utf8', env: { ...process.env, XPANEL_CTL_BIN: ctl } })
  let recorded = []
  try { recorded = readFileSync(calls, 'utf8').trim().split('\n') } catch { /* no call */ }
  return { status: run.status, stdout: run.stdout, stderr: run.stderr, calls: recorded }
}

test('--migrate-in-place runs the engine, which plans once, with the installer options after --', linux, (t) => {
  const run = migrate(t, ['--migrate-in-place', '--cleanup-after-verify', '--keep-php-functions', '--with-mail', '--php=8.3'])
  assert.equal(run.status, 0, run.stderr)
  assert.deepEqual(run.calls, [
    'inplace apply --cleanup-after-verify -- --keep-php-functions --with-mail --php=8.3',
  ])
})

test('a dry run of the migration is the engine\'s dry run, not the installer\'s', linux, (t) => {
  const run = migrate(t, ['--dry-run', '--migrate-in-place', '--no-auto-rollback', '--with-dns', '--dns-address=192.0.2.10'])
  assert.equal(run.status, 0, run.stderr)
  assert.deepEqual(run.calls, [
    'inplace apply --no-auto-rollback --dry-run -- --with-dns --dns-address=192.0.2.10',
  ])
})

test('the migration options refuse a second installation mode and stand only with --migrate-in-place', linux, (t) => {
  const both = migrate(t, ['--migrate-in-place', '--new-install'])
  assert.equal(both.status, 1)
  assert.match(both.stderr, /leave out --new-install/)
  assert.deepEqual(both.calls, [])
  for (const option of ['--cleanup-after-verify', '--keep-php-functions']) {
    const alone = migrate(t, [option, '--dry-run'])
    assert.equal(alone.status, 1)
    assert.match(alone.stderr, new RegExp(`${option} belongs to --migrate-in-place`))
    assert.deepEqual(alone.calls, [])
  }
})

test('an install takes the panel name alone, in place too; a certificate option asks tls plan for all three', linux, (t) => {
  const dir = mkdtempSync(join(tmpdir(), 'install-inplace-os-'))
  t.after(() => rmSync(dir, { recursive: true, force: true }))
  const osRelease = join(dir, 'os-release')
  writeFileSync(osRelease, 'ID=ubuntu\nVERSION_ID="24.04"\n')
  const dry = (...args) => migrate(t, ['--dry-run', `--os-release=${osRelease}`, '--new-install', ...args])
  const planned = (run) => run.calls.some((call) => call.startsWith('tls plan'))
  const alone = dry('--in-place-run', '--management-hostname=panel.example.test')
  assert.equal(alone.status, 0, alone.stderr)
  assert.match(alone.stdout, /XPANEL_PANEL_PUBLIC_ORIGIN=https:\/\/panel\.example\.test:2083/)
  assert.match(alone.stdout, /XPANEL_MAIL_PUBLIC_ORIGIN=https:\/\/panel\.example\.test:2096/)
  assert.equal(planned(alone), false)
  const partial = dry('--in-place-run', '--management-hostname=panel.example.test', '--accept-acme-terms')
  assert.equal(planned(partial), true)
  const fresh = dry('--management-hostname=panel.example.test')
  assert.equal(planned(fresh), false)
})
