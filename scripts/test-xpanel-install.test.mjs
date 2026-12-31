import test from 'node:test'
import assert from 'node:assert/strict'
import { createHash, createPublicKey, generateKeyPairSync, randomBytes, sign, verify } from 'node:crypto'
import { chmodSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { spawnSync } from 'node:child_process'
import { fileURLToPath } from 'node:url'

const bootstrap = fileURLToPath(new URL('./xpanel-install.sh', import.meta.url))
const installer = fileURLToPath(new URL('./install.sh', import.meta.url))
const releaseSource = fileURLToPath(new URL('../rust/crates/xpanel-lifecycle/src/release.rs', import.meta.url))
const linux = { skip: process.platform !== 'linux' }
const VERSION = '0.1.300'
const ubuntu = 'ID=ubuntu\nVERSION_ID="24.04"\n'

function publisher(keyId) {
  const { privateKey, publicKey } = generateKeyPairSync('ed25519')
  return { keyId, privateKey, pinned: `${keyId} ${publicKey.export({ type: 'spki', format: 'der' }).toString('base64')}` }
}

/**
 * A published release as GitHub serves it, under file:// URLs: the archive (whose scripts/install.sh
 * records its arguments), the signed publisher manifest and, unless left out, the archive key.
 */
function release(t, { signer = publisher('test-publisher'), version = VERSION, archiveKey = true, tamper } = {}) {
  const dir = mkdtempSync(join(tmpdir(), 'xpanel-install-'))
  t.after(() => rmSync(dir, { recursive: true, force: true }))
  const record = join(dir, 'installer-arguments')
  const source = join(dir, 'source')
  mkdirSync(join(source, 'scripts'), { recursive: true })
  writeFileSync(join(source, 'scripts/install.sh'), `#!/bin/bash\nprintf '%s\\n' "$@" > '${record}'\n`)
  chmodSync(join(source, 'scripts/install.sh'), 0o755)
  mkdirSync(join(source, 'rust/bin'), { recursive: true })
  writeFileSync(join(source, 'rust/bin/xpanel-setup'), `#!/bin/bash\nprintf '%s\\n' setup "$@" > '${record}'\n`)
  chmodSync(join(source, 'rust/bin/xpanel-setup'), 0o755)
  const assets = join(dir, 'releases/download', `v${VERSION}`)
  mkdirSync(assets, { recursive: true })
  const archive = join(assets, `xpanel-release-${VERSION}.tar.gz`)
  assert.equal(spawnSync('tar', ['-czf', archive, '-C', source, 'scripts', 'rust']).status, 0)
  const sha256 = createHash('sha256').update(readFileSync(archive)).digest('hex')
  const bytes = 40960
  const payload = `xpanel-release-v1:${version}:2:${sha256}:${bytes}`
  const signature = sign(null, Buffer.from(payload), signer.privateKey).toString('hex')
  const manifest = { version, schemaVersion: 2, sha256, bytes, keyId: signer.keyId, signature }
  writeFileSync(join(assets, `xpanel-release-${VERSION}.manifest.json`), `${JSON.stringify(manifest, null, 2)}\n`)
  if (archiveKey) writeFileSync(join(assets, 'xpanel-release-archive.key'), randomBytes(32))
  if (tamper) tamper({ archive })
  writeFileSync(join(dir, 'os-release'), ubuntu)
  return { dir, record, releaseDir: join(dir, 'root/xpanel-release'), sha256 }
}

/** The bootstrap's own steps against `served`, trusting `pinned`, as root runs them after `parse_options`. */
function run(served, args, { pinned, prelude = '' } = {}) {
  const keys = (pinned ?? []).map((k) => `'${k}'`).join(' ')
  const body = [
    'source "$1"; shift',
    `REPOSITORY_URL='file://${served.dir}'`,
    "DOWNLOAD_PROTOCOLS='=file'",
    `RELEASE_DIR='${served.releaseDir}'`,
    `OS_RELEASE_FILE='${join(served.dir, 'os-release')}'`,
    `PUBLISHER_KEYS=(${keys})`,
    prelude,
    'parse_options "$@"',
    'install_release',
  ].join('\n')
  const result = spawnSync('bash', ['-c', body, 'bash', bootstrap, ...args], { encoding: 'utf8' })
  const handed = existsSync(served.record) ? readFileSync(served.record, 'utf8').trim().split('\n') : null
  return { status: result.status, stderr: result.stderr, handed }
}

test('a verified release runs its installer with the release inputs and the options given', linux, (t) => {
  const signer = publisher('test-publisher')
  const served = release(t, { signer })
  const result = run(served, ['--version=' + VERSION, '--with-mail', '--php=8.2'], { pinned: [signer.pinned] })
  assert.equal(result.status, 0, result.stderr)
  const target = join(served.releaseDir, VERSION)
  assert.deepEqual(result.handed, [
    '--new-install',
    `--artifact=${target}/xpanel-release-${VERSION}.tar.gz`,
    `--artifact-sha256=${served.sha256}`,
    `--release-keys-file=${target}/release-keys.json`,
    `--signing-key=${target}/archive.key`,
    '--key-id=test-publisher',
    '--with-mail',
    '--php=8.2',
  ])
  // The keyring the installer gets is the one it verifies with: check the signature again through it.
  const keyring = JSON.parse(readFileSync(join(target, 'release-keys.json'), 'utf8'))
  assert.equal(keyring.schemaVersion, 1)
  assert.deepEqual(keyring.keys.map((k) => [k.keyId, k.algorithm]), [['test-publisher', 'ed25519']])
  const manifest = JSON.parse(readFileSync(join(target, `xpanel-release-${VERSION}.manifest.json`), 'utf8'))
  const payload = `xpanel-release-v1:${manifest.version}:${manifest.schemaVersion}:${manifest.sha256}:${manifest.bytes}`
  assert.ok(verify(null, Buffer.from(payload), keyring.keys[0].publicKey, Buffer.from(manifest.signature, 'hex')))
  assert.equal(readFileSync(join(target, 'archive.key')).length, 32)
  assert.ok(!existsSync(join(served.releaseDir, `.${VERSION}.download`)))
})

test('without options the verified release opens its setup page', linux, (t) => {
  const signer = publisher('test-publisher')
  const served = release(t, { signer })
  const result = run(served, [`--version=${VERSION}`, '--setup-port=2100'], { pinned: [signer.pinned] })
  assert.equal(result.status, 0, result.stderr)
  const target = join(served.releaseDir, VERSION)
  assert.deepEqual(result.handed, [
    'setup', `--release=${VERSION}`, `--source=${target}/source`, '--port=2100', '--',
    `--artifact=${target}/xpanel-release-${VERSION}.tar.gz`,
    `--artifact-sha256=${served.sha256}`,
    `--release-keys-file=${target}/release-keys.json`,
    `--signing-key=${target}/archive.key`,
    '--key-id=test-publisher',
  ])
  const refused = run(served, [`--version=${VERSION}`, '--setup-port=80'], { pinned: [signer.pinned] })
  assert.match(refused.stderr, /--setup-port takes a port/)
})

test('a conversion in place or a resumed run gets no --new-install', linux, (t) => {
  const signer = publisher('test-publisher')
  for (const mode of ['--migrate-in-place', '--resume-prepared']) {
    const served = release(t, { signer })
    const result = run(served, [`--version=${VERSION}`, mode, '--dry-run'], { pinned: [signer.pinned] })
    assert.equal(result.status, 0, result.stderr)
    assert.equal(result.handed[0], `--artifact=${join(served.releaseDir, VERSION)}/xpanel-release-${VERSION}.tar.gz`)
    assert.deepEqual(result.handed.slice(-2), [mode, '--dry-run'])
  }
})

test('nothing from the download runs when the archive or its signature is wrong', linux, async (t) => {
  const signer = publisher('test-publisher')
  const cases = [
    ['a changed archive', { tamper: ({ archive }) => writeFileSync(archive, 'changed') }, /SHA-256 [0-9a-f]{64} is not the signed/],
    ['a key the script does not pin', { signer: publisher('other-publisher') }, /signed by other-publisher, a key this script does not trust/],
    ['a forged signature under the pinned key id', { signer: publisher('test-publisher') }, /publisher signature of release 0\.1\.300 does not verify/],
    ['a manifest of another release', { version: '0.1.299' }, /describes release 0\.1\.299, not 0\.1\.300/],
  ]
  for (const [name, options, error] of cases) {
    await t.test(name, (t) => {
      const served = release(t, { signer, ...options })
      const result = run(served, [`--version=${VERSION}`], { pinned: [signer.pinned] })
      assert.equal(result.status, 1)
      assert.match(result.stderr, error)
      assert.equal(result.handed, null)
      assert.ok(!existsSync(join(served.releaseDir, VERSION)))
    })
  }
})

test('a release without a published archive key needs --archive-key', linux, (t) => {
  const signer = publisher('test-publisher')
  const served = release(t, { signer, archiveKey: false })
  const refused = run(served, [`--version=${VERSION}`], { pinned: [signer.pinned] })
  assert.equal(refused.status, 1)
  assert.match(refused.stderr, /publishes no archive key; pass --archive-key=FILE/)
  const key = join(served.dir, 'archive.key')
  writeFileSync(key, randomBytes(48))
  const result = run(served, [`--version=${VERSION}`, `--archive-key=${key}`], { pinned: [signer.pinned] })
  assert.equal(result.status, 0, result.stderr)
  assert.deepEqual(readFileSync(join(served.releaseDir, VERSION, 'archive.key')), readFileSync(key))
})

test('the script pins at least one Ed25519 key of the publisher', linux, () => {
  const { stdout } = spawnSync('bash', ['-c', 'source "$1"; printf "%s\\n" "${PUBLISHER_KEYS[@]}"', 'bash', bootstrap], { encoding: 'utf8' })
  const pinned = stdout.trim().split('\n')
  assert.ok(pinned.length <= 8)
  for (const entry of pinned) {
    const [id, key, ...rest] = entry.split(' ')
    assert.match(id, /^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$/)
    assert.deepEqual(rest, [])
    assert.equal(createPublicKey({ key: Buffer.from(key, 'base64'), format: 'der', type: 'spki' }).asymmetricKeyType, 'ed25519')
  }
})

test('the script refuses without a pinned key, on another architecture and for options it supplies', linux, (t) => {
  const signer = publisher('test-publisher')
  const served = release(t, { signer })
  assert.match(run(served, [`--version=${VERSION}`]).stderr, /pins no publisher key/)
  const arm = run(served, [`--version=${VERSION}`], { pinned: [signer.pinned], prelude: 'machine() { echo aarch64; }' })
  assert.match(arm.stderr, /built for x86_64; this server is aarch64/)
  for (const option of ['--new-install', '--artifact=/root/x.tar.gz', '--key-id=k', '--signing-key=/root/k']) {
    const result = run(served, [option], { pinned: [signer.pinned] })
    assert.equal(result.status, 1)
    assert.match(result.stderr, /comes from the downloaded release; leave it out/)
  }
  assert.match(run(served, ['--version=1.2'], { pinned: [signer.pinned] }).stderr, /--version takes a release version/)
})

test('the script runs only as root, and shows its help to anyone', linux, () => {
  if (process.getuid?.() === 0) return
  const refused = spawnSync('bash', [bootstrap, '--dry-run'], { encoding: 'utf8' })
  assert.equal(refused.status, 1)
  assert.match(refused.stderr, /Run xpanel-install\.sh as root/)
  const help = spawnSync('bash', [bootstrap, '--help'], { encoding: 'utf8' })
  assert.equal(help.status, 0)
  assert.match(help.stdout, /--archive-key=FILE/)
})

test('the script accepts exactly the systems install.sh installs on, and both name the way out of the others', linux, (t) => {
  const dir = mkdtempSync(join(tmpdir(), 'xpanel-install-os-'))
  t.after(() => rmSync(dir, { recursive: true, force: true }))
  const systems = [
    ['ubuntu', '20.04'], ['ubuntu', '22.04'], ['ubuntu', '24.04'], ['ubuntu', '26.04'],
    ['rocky', '8.10'], ['almalinux', '8.10'], ['centos', '8'], ['rocky', '9.5'], ['rocky', '10.0'], ['almalinux', '9.4'], ['almalinux', '10'],
    ['centos', '9'], ['centos', '10'], ['debian', '11'], ['debian', '12'], ['debian', '13'], ['fedora', '41'],
  ]
  for (const [id, version] of systems) {
    const file = join(dir, `${id}-${version}`)
    writeFileSync(file, `ID=${id}\nVERSION_ID="${version}"\n`)
    const install = spawnSync('bash', [installer, '--dry-run', `--os-release=${file}`], { encoding: 'utf8' })
    const check = spawnSync('bash', ['-c', `source "$1"; OS_RELEASE_FILE='${file}'; check_platform`, 'bash', bootstrap], { encoding: 'utf8' })
    const installs = install.status === 0
    assert.equal(check.status === 0, installs, `${id} ${version}: install.sh ${installs ? 'installs' : 'refuses'}`)
    if (installs) continue
    // The accounts of a panel on such a server have a way that is open.
    for (const run of [install, check]) assert.match(run.stderr, /install xPanel on a new server and take them from there \(xWHM, Transfers, or xwhmapi import server /)
  }
})

test('the script signs over the payload the release packager signs', () => {
  assert.match(readFileSync(releaseSource, 'utf8'), /format!\("xpanel-release-v1:\{version\}:\{schema_version\}:\{sha256\}:\{bytes\}"\)/)
  assert.match(readFileSync(bootstrap, 'utf8'), /"xpanel-release-v1:\$version:\$schema:\$sha256:\$bytes"/)
})
