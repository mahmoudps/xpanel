import test from 'node:test'
import assert from 'node:assert/strict'
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { spawn, spawnSync } from 'node:child_process'
import { once } from 'node:events'
import { fileURLToPath } from 'node:url'
import {
  BOOTSTRAP_OFFERED, LEFT_OUT, OFFERED, SUPPLIED,
  buildCommand, choicesFromArgs, defaultChoices, readInstallerModel,
} from './install-command.mjs'

const installer = fileURLToPath(new URL('./install.sh', import.meta.url))
const bootstrap = fileURLToPath(new URL('./xpanel-install.sh', import.meta.url))
const linux = { skip: process.platform !== 'linux' }
const model = readInstallerModel()
const flag = (arg) => (arg.includes('=') ? arg.slice(0, arg.indexOf('=') + 1) : arg)

test('every option of install.sh is offered, supplied by xpanel-install.sh or left out with a reason', () => {
  const classified = [...OFFERED, ...SUPPLIED, ...Object.keys(LEFT_OUT)]
  assert.equal(new Set(classified).size, classified.length, 'an option is classified twice')
  assert.deepEqual([...classified].sort(), model.installerOptions)
})

test('xpanel-install.sh refuses exactly the options it supplies, and the page offers its own', () => {
  const passed = ['--migrate-in-place', '--resume-prepared']
  // The setup page asks for its choices itself; only its port is an option.
  assert.deepEqual([...SUPPLIED, ...BOOTSTRAP_OFFERED, '--help', '--setup-port=', ...passed].sort(), model.bootstrapOptions)
})

const full = [
  '--migrate-in-place', '--cleanup-after-verify', '--no-auto-rollback', '--dry-run', '--php=7.4', '--with-mail',
  '--with-dns', '--dns-address=192.0.2.10', '--with-ftp', '--with-mariadb', '--with-modsecurity',
  '--management-hostname=panel.example.com', '--management-address=192.0.2.10', '--management-address=2001:db8::10',
  '--accept-acme-terms', '--version=0.1.214', '--archive-key=/root/xpanel-trust/archive.key',
]

test('the generator builds every option it offers, and reads back what it prints', () => {
  const built = buildCommand(model, choicesFromArgs(model, full))
  assert.deepEqual(built.errors, [])
  assert.deepEqual(built.args, full)
  const flags = new Set(built.args.map(flag))
  for (const option of [...OFFERED, ...BOOTSTRAP_OFFERED]) {
    // The engine and PHP version are left out at their defaults; apache is the only engine today.
    if (option === '--engine=') continue
    assert.ok(flags.has(option), `${option} is offered but never built`)
  }
  assert.deepEqual(model.engines, [{ engine: model.defaultEngine, mpm: 'itk' }])
  assert.throws(() => choicesFromArgs(model, ['--kernel-snapshot=20260101T000000Z']), /not an option of the install command/)
})

test('the shortest command installs the latest release under the panel name', () => {
  // Without an option the command opens the setup page, which asks for the name; with one it installs at once.
  assert.deepEqual(buildCommand(model, defaultChoices(model)).errors, [])
  assert.deepEqual(buildCommand(model, { ...defaultChoices(model), mail: true }).errors, ['hostname'])
  const built = buildCommand(model, { ...defaultChoices(model), hostname: 'panel.example.org' })
  assert.deepEqual(built.errors, [])
  assert.equal(built.oneLine, 'curl --proto \'=https\' --tlsv1.2 -fsSL https://github.com/mahmoudps/xpanel/releases/latest/download/xpanel-install.sh | sudo bash -s -- --management-hostname=panel.example.org')
  assert.deepEqual(built.steps, [
    'curl --proto \'=https\' --tlsv1.2 -fsSLO https://github.com/mahmoudps/xpanel/releases/latest/download/xpanel-install.sh',
    'curl --proto \'=https\' --tlsv1.2 -fsSLO https://github.com/mahmoudps/xpanel/releases/latest/download/SHA256SUMS',
    'sha256sum --check --ignore-missing SHA256SUMS',
    'sudo bash xpanel-install.sh --management-hostname=panel.example.org',
  ])
  const pinned = buildCommand(model, { ...defaultChoices(model), version: '0.1.214', dryRun: true })
  assert.deepEqual(pinned.errors, [], 'a dry run changes nothing and goes without the name')
  assert.equal(pinned.oneLine, 'curl --proto \'=https\' --tlsv1.2 -fsSL https://github.com/mahmoudps/xpanel/releases/download/v0.1.214/xpanel-install.sh | sudo bash -s -- --dry-run --version=0.1.214')
})

test('a value the shell would read as more than one word is refused, never quoted into the command', () => {
  const hostile = ['panel.example.com; reboot', '$(id)', '`id`', "a'b", 'panel example.com', '192.0.2.1 && id', '../root']
  for (const value of hostile) {
    const choices = {
      ...defaultChoices(model), dns: true, dnsAddress: value, tls: true, hostname: value, addresses: value,
      acceptAcmeTerms: true, version: value, archiveKey: value,
    }
    const built = buildCommand(model, choices)
    assert.deepEqual(built.errors, ['dnsAddress', 'hostname', 'addresses', 'version', 'archiveKey'], value)
    assert.ok(built.args.every((arg) => /^--[a-z-]+(=[A-Za-z0-9@%+:,./_-]+)?$/.test(arg)), built.args.join(' '))
  }
  const missing = buildCommand(model, { ...defaultChoices(model), tls: true, dns: true })
  assert.deepEqual(missing.errors, ['dnsAddress', 'hostname', 'addresses', 'acceptAcmeTerms'])
  assert.deepEqual(buildCommand(model, { ...defaultChoices(model), hostname: 'panel.example.org', php: '9.0' }).errors, ['php'])
})

test('install.sh installs each PHP version the page offers on the systems the page names', linux, async (t) => {
  const dir = mkdtempSync(join(tmpdir(), 'install-command-'))
  t.after(() => rmSync(dir, { recursive: true, force: true }))
  writeFileSync(join(dir, 'ubuntu'), 'ID=ubuntu\nVERSION_ID="24.04"\n')
  writeFileSync(join(dir, 'debian'), 'ID=debian\nVERSION_ID="12"\n')
  writeFileSync(join(dir, 'resolute'), 'ID=ubuntu\nVERSION_ID="26.04"\n')
  writeFileSync(join(dir, 'rocky'), 'ID=rocky\nVERSION_ID="9.5"\n')
  writeFileSync(join(dir, 'el8'), 'ID=almalinux\nVERSION_ID="8.10"\n')
  const dryRun = async (system, php, expected) => {
    const run = spawn('bash', [installer, '--dry-run', `--os-release=${join(dir, system)}`, `--php=${php}`], { stdio: 'ignore' })
    const [status] = await once(run, 'close')
    assert.equal(status, expected, `${system} ${php}`)
  }
  await Promise.all(model.phpVersions.flatMap(({ version, aptOnly }) => [
    dryRun('ubuntu', version, 0),
    dryRun('debian', version, 0),
    dryRun('el8', version, 0),
    dryRun('rocky', version, aptOnly ? 1 : 0),
    dryRun('resolute', version, 0),
  ]))
})

test('install.sh takes mail on every system the page offers', linux, (t) => {
  const dir = mkdtempSync(join(tmpdir(), 'install-command-'))
  t.after(() => rmSync(dir, { recursive: true, force: true }))
  const mail = (id, version) => {
    const file = join(dir, `${id}-${version}`)
    writeFileSync(file, `ID=${id}\nVERSION_ID="${version}"\n`)
    return spawnSync('bash', [installer, '--dry-run', `--os-release=${file}`, '--with-mail']).status
  }
  for (const [id, version] of [['ubuntu', '22.04'], ['ubuntu', '24.04'], ['ubuntu', '26.04'], ['debian', '12'], ['debian', '13'], ['rocky', '8.10'], ['rocky', '9.5']]) {
    assert.equal(mail(id, version), 0, `${id} ${version}`)
  }
})

test('the options of a built command pass xpanel-install.sh and the dry run of install.sh', linux, (t) => {
  const dir = mkdtempSync(join(tmpdir(), 'install-command-'))
  t.after(() => rmSync(dir, { recursive: true, force: true }))
  writeFileSync(join(dir, 'os-release'), 'ID=ubuntu\nVERSION_ID="24.04"\n')
  const fresh = full.filter((arg) => !['--migrate-in-place', '--cleanup-after-verify', '--no-auto-rollback'].includes(arg))
  const { args } = buildCommand(model, choicesFromArgs(model, fresh))
  const parsed = spawnSync('bash', ['-c', 'source "$1"; shift; parse_options "$@"; printf "%s\\n" "${INSTALL_MODE[@]}" "${INSTALL_ARGS[@]}"', 'bash', bootstrap, ...args], { encoding: 'utf8' })
  assert.equal(parsed.status, 0, parsed.stderr)
  const handed = parsed.stdout.trim().split('\n')
  assert.deepEqual(handed, ['--new-install', ...args.filter((arg) => !BOOTSTRAP_OFFERED.includes(flag(arg)))])
  const run = spawnSync('bash', [installer, `--os-release=${join(dir, 'os-release')}`, ...handed], { encoding: 'utf8' })
  assert.equal(run.status, 0, run.stderr)
  assert.match(run.stdout, /Package List/)
})

test('the panel name stands alone, and a certificate asks for all three options', () => {
  const alone = buildCommand(model, { ...defaultChoices(model), hostname: 'panel.example.test' })
  assert.deepEqual([alone.errors, alone.args], [[], ['--management-hostname=panel.example.test']])
  assert.deepEqual(choicesFromArgs(model, alone.args), { ...defaultChoices(model), hostname: 'panel.example.test' })
  assert.deepEqual(buildCommand(model, { ...defaultChoices(model), dryRun: true, hostname: 'Panel.example.org' }).errors, ['hostname'])
  assert.deepEqual(buildCommand(model, { ...defaultChoices(model), tls: true, hostname: 'panel.example.test' }).errors,
    ['hostname', 'addresses', 'acceptAcmeTerms'])
})

test('a conversion needs the panel name for its plan too', () => {
  const convert = (choices) => buildCommand(model, { ...defaultChoices(model), mode: 'convert', ...choices })
  assert.deepEqual(convert({}).errors, ['hostname'])
  const named = convert({ hostname: 'panel.example.test' })
  assert.deepEqual([named.errors, named.args], [[], ['--migrate-in-place', '--dry-run', '--management-hostname=panel.example.test']])
})

test('install.sh refuses a live install without a usable panel name before it looks at the host', { skip: process.platform !== 'linux' || process.getuid() === 0 }, (t) => {
  const dir = mkdtempSync(join(tmpdir(), 'install-command-'))
  t.after(() => rmSync(dir, { recursive: true, force: true }))
  const file = join(dir, 'os-release')
  writeFileSync(file, 'ID=ubuntu\nVERSION_ID="24.04"\n')
  const run = (...args) => spawnSync('bash', [installer, `--os-release=${file}`, '--new-install', ...args], { encoding: 'utf8' })
  for (const args of [[], ['--management-hostname='], ['--management-hostname=panel'], ['--management-hostname=Panel.example.com'], ['--management-hostname=panel.example.com;id'], ['--management-hostname=192.0.2'], ['--management-hostname=192.0.2.256'], ['--in-place-run', '--management-hostname=192.0.2.10']]) {
    const refused = run(...args)
    assert.equal(refused.status, 1)
    assert.match(refused.stderr, /The panel needs the name it answers on: add --management-hostname=NAME/, args.join(' '))
  }
  // With a name, or the address of a server without one, it goes on to the next check: the root user.
  for (const name of ['panel.example.test', '192.0.2.10']) assert.match(run(`--management-hostname=${name}`).stderr, /must be run as root/)
  const plan = spawnSync('bash', [installer, `--os-release=${file}`, '--dry-run'], { encoding: 'utf8' })
  assert.equal(plan.status, 0, plan.stderr)
  assert.match(plan.stdout, /To install, add --management-hostname=NAME/)
  const bad = spawnSync('bash', [installer, `--os-release=${file}`, '--dry-run', '--management-hostname=Panel.example.com'], { encoding: 'utf8' })
  assert.equal(bad.status, 1, 'a dry run passes no name a real install refuses')
  assert.match(bad.stderr, /The panel needs the name it answers on/)
})

test('install.sh takes the certificate step with every management option but the name alone', linux, () => {
  const planned = readFileSync(installer, 'utf8').match(/^management_tls_planned\(\) \{\n[\s\S]*?^\}/m)?.[0]
  assert.ok(planned, 'management_tls_planned is missing from install.sh')
  const status = (...args) => spawnSync('bash', ['-c', `${planned}\nMANAGEMENT_TLS_ARGS=("$@"); management_tls_planned`, 'bash', ...args]).status
  assert.equal(status(), 1)
  assert.equal(status('--management-hostname=panel.example.com'), 1)
  assert.equal(status('--accept-acme-terms'), 0)
  assert.equal(status('--management-hostname=panel.example.com', '--accept-acme-terms'), 0)
})

test('the last words of an install say how to get the certificate that is missing', linux, () => {
  const source = readFileSync(installer, 'utf8')
  const note = ['is_ipv4', 'closing_note'].map((name) => source.match(new RegExp(`^${name}\\(\\) \\{\\n[\\s\\S]*?^\\}`, 'm'))?.[0]).join('\n')
  assert.doesNotMatch(note, /undefined/, 'closing_note is missing from install.sh')
  const say = (state, name = 'panel.example.com') => spawnSync('bash', ['-c', `${note}\nMANAGEMENT_NAME=${name} ROOT_PASSWORD_FILE=/root/xpanel-root-password
MANAGEMENT_TLS_ARGS=(--management-hostname=${name} --management-address=192.0.2.10); closing_note "$1"`, 'bash', state], { encoding: 'utf8' }).stdout
  // An address needs no record, only its port.
  assert.match(say('later', '192.0.2.10'), /certificate\. Open port 80, then run:\n.*--management-hostname=192\.0\.2\.10 --management-address=192\.0\.2\.10 /)
  assert.doesNotMatch(say('issued'), /tls apply|no certificate/)
  assert.match(say('later'), /tls apply --management-hostname=panel\.example\.com --management-address=<public address>/)
  assert.match(say('refused'), /no certificate yet: the reason is above/)
  assert.match(say('refused'), /tls apply --management-hostname=panel\.example\.com --management-address=192\.0\.2\.10\n/)
  // A conversion asks for the words alone, long after its install step.
  const args = ['--new-install', '--in-place-run', '--with-dns', '--dns-address=192.0.2.5', '--management-hostname=panel.example.com']
  const asked = spawnSync('bash', [installer, ...args, '--closing-note=later'], { encoding: 'utf8' })
  assert.equal(asked.stdout, say('later').replace('<public address>', '192.0.2.5'), asked.stderr)
  assert.match(asked.stdout, /with the password in \/root\//)
  for (const state of ['issued', 'later', 'refused']) assert.match(say(state), /Sign in at https:\/\/panel\.example\.com:2087\/login as root/)
})

test('a missing or wrong value stands in the command as the word the page marks', () => {
  const build = (choices) => buildCommand(model, { ...defaultChoices(model), ...choices })
  const waiting = build({ tls: true, dns: true, version: 'newest', archiveKey: 'archive.key' })
  assert.deepEqual(waiting.args, ['--with-dns', '--dns-address=ADDRESS', '--management-hostname=NAME', '--management-address=ADDRESS', '--version=VERSION', '--archive-key=FILE'])
  assert.match(waiting.oneLine, /releases\/latest\/download/)
  assert.deepEqual(build({ mode: 'convert' }).args, ['--migrate-in-place', '--dry-run', '--management-hostname=NAME'])
  assert.ok(build({}).oneLine.endsWith('| sudo bash'), 'the shortest command is complete as it stands')
})

test('the management name and addresses follow the rules xpanel-ctl tls plan enforces', () => {
  const tls = (hostname, addresses) => buildCommand(model, {
    ...defaultChoices(model), tls: true, hostname, addresses, acceptAcmeTerms: true,
  }).errors
  assert.deepEqual(tls('panel.example.org', '203.0.113.7 2001:db8::7'), [])
  for (const hostname of ['Panel.Example.org', 'panel', 'panel.local', 'panel.test', 'panel.example', '203.0.113.8', '203.0.113',
    '-panel.example.org', `${'a'.repeat(63)}.${'b'.repeat(63)}.${'c'.repeat(63)}.${'d'.repeat(57)}.org`]) {
    assert.deepEqual(tls(hostname, '203.0.113.7'), ['hostname'], hostname)
  }
  // A server without a domain has the panel on one of its own addresses; a conversion keeps its name.
  assert.deepEqual(tls('203.0.113.7', '203.0.113.7 2001:db8::7'), [])
  const converted = { ...defaultChoices(model), mode: 'convert', hostname: '203.0.113.7' }
  assert.deepEqual(buildCommand(model, converted).errors, ['hostname'])
  for (const addresses of ['10.0.0.5', '192.168.1.2', '172.16.0.1', '100.64.0.1', '169.254.1.1', '127.0.0.1', '0.0.0.0',
    '192.0.0.8', '192.88.99.1', '198.19.1.1', '::7f00:1', '64:ff9b::1', '64:ff9b:1::1',
    '100::1', '2001:1::1', '2002::1', '5f00::1', 'fec0::1', '2001:db8::1]/extra',
    '224.0.0.1', '::1', '::', 'fe80::1', 'fd00::1', 'ff02::1', '::ffff:203.0.113.7', '203.0.113.7 203.0.113.7',
    '203.0.113.1 203.0.113.2 203.0.113.3 203.0.113.4 203.0.113.5', '']) {
    assert.deepEqual(tls('panel.example.org', addresses), ['addresses'], addresses)
  }
})
