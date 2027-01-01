// The module of each billing system against a panel that answers over TLS and a stand-in for that
// system (tests/billing).
import test, { before, after } from 'node:test'
import assert from 'node:assert/strict'
import { cpSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { spawn, spawnSync } from 'node:child_process'
import { createServer } from 'node:https'
import { createServer as createTcpServer } from 'node:net'
import { tmpdir } from 'node:os'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'

const root = fileURLToPath(new URL('..', import.meta.url))
const TOKEN = 'xpw_token-of-the-test'
const PASSWORD = 'pa"ss/wörd&1'
const SHARED = { CLIENT: 'Client.php', ENGLISH: 'lang/en.php', ARABIC: 'lang/ar.php' }
const systems = ['whmcs', 'fossbilling', 'blesta', 'wisecp']
let folder, panel, port, calls, answers

/** Lays the module of each system out in a folder of its own, as the archive of the panel does. */
function unpack() {
  const source = readFileSync(join(root, 'rust/crates/xpanel-api/src/billing.rs'), 'utf8')
  for (const system of systems) {
    const listed = source.split(`id: "${system}",`)[1].split('System {')[0]
    const own = [...listed.matchAll(/own!\(\s*"(\w+)",\s*"([^"]+)"/g)].map(([, from, path]) => [`${from}/${path}`, path])
    const shared = [...listed.matchAll(/\(\s*"([^"]+)",\s*(CLIENT|ENGLISH|ARABIC)\s*,?\s*\)/g)].map(([, path, file]) => [`shared/${SHARED[file]}`, path])
    assert.equal(shared.length, 3, system)
    for (const [from, path] of [...own, ...shared]) {
      const to = join(folder, system, path)
      mkdirSync(dirname(to), { recursive: true })
      cpSync(join(root, 'modules', from), to)
    }
  }
}

const account = (username, more = {}) => ({
  username, domain: `${username}.example.com`, email: `owner@${username}.example.com`, package: 'Business',
  ip: '203.0.113.9', createdAt: '2026-12-01T10:20:30.000Z', status: 'active', suspendReason: null,
  diskBytes: 5 * 1048576, diskLimitMb: 2048, trafficBytes: 1536 * 1048576, trafficLimitMb: null, ...more,
})

before(async () => {
  folder = mkdtempSync(join(tmpdir(), 'xpanel-billing-'))
  unpack()
  const made = spawnSync('openssl', ['req', '-x509', '-newkey', 'ec', '-pkeyopt', 'ec_paramgen_curve:prime256v1', '-nodes',
    '-days', '2', '-subj', '/CN=localhost', '-addext', 'subjectAltName=DNS:localhost',
    '-keyout', join(folder, 'key.pem'), '-out', join(folder, 'ca.pem')], { encoding: 'utf8' })
  assert.equal(made.status, 0, made.stderr)
  const tls = { key: readFileSync(join(folder, 'key.pem')), cert: readFileSync(join(folder, 'ca.pem')) }
  panel = createServer(tls, (req, res) => {
    let body = ''
    req.on('data', part => { body += part })
    req.on('end', () => {
      const sent = JSON.parse(body)
      calls.push({ path: req.url, token: req.headers['x-xpanel-whmcs-token'], language: req.headers['accept-language'], sent })
      const answer = answers[sent.action] ?? { ok: true }
      if (answer === 'cut') return req.socket.destroy()
      res.writeHead(answer.status ?? 200, { 'content-type': 'application/json' })
      res.end(typeof answer.raw === 'string' ? answer.raw : JSON.stringify(answer.body ?? { ok: true, ...answer }))
    })
  })
  await new Promise(done => { panel.listen(0, '127.0.0.1', done) })
  port = panel.address().port
})
after(() => {
  panel.close()
  rmSync(folder, { recursive: true, force: true })
})

const server = more => ({
  serverid: 7, serverhostname: 'localhost', serverport: port, serveraccesshash: ` ${TOKEN}\n`, serverpassword: '',
  serviceid: 31, username: 'shopco', domain: 'shopco.example.com', password: PASSWORD, producttype: 'hostingaccount',
  configoption1: 'Business', clientsdetails: { email: 'owner@shopco.example.com' }, ...more,
})

const files = { tables: () => join(folder, 'tables.json'), log: () => join(folder, 'log.jsonl') }
const tables = () => JSON.parse(readFileSync(files.tables(), 'utf8'))

function reset({ replies = {}, data = {} } = {}) {
  calls = []
  answers = replies
  writeFileSync(files.log(), '')
  writeFileSync(files.tables(), JSON.stringify({ tblhosting: [], ...data }))
}

// The panel lives in this process, so PHP must not block it.
function php(args, { env = {}, trusted = true } = {}) {
  const ran = spawn('php', [...(trusted ? ['-d', `curl.cainfo=${join(folder, 'ca.pem')}`] : []), ...args], {
    env: { ...process.env, WHMCS_TABLES: files.tables(), WHMCS_LOG: files.log(), ...env },
  })
  let stdout = ''
  let stderr = ''
  ran.stdout.on('data', part => { stdout += part })
  ran.stderr.on('data', part => { stderr += part })
  return new Promise(done => { ran.on('close', status => { done({ status, stdout, stderr }) }) })
}

async function call(name, params = server(), options) {
  const { stdout, stderr } = await php([join(root, 'tests/billing/whmcs/call.php'), join(folder, 'whmcs'), name, JSON.stringify(params)], options)
  assert.equal(stderr, '')
  return JSON.parse(stdout)
}

test('each action names the account and sends what it needs', async () => {
  reset()
  for (const [name, more, sent] of [
    ['CreateAccount', {}, { password: PASSWORD, package: 'Business', email: 'owner@shopco.example.com' }],
    ['SuspendAccount', { suspendreason: 'Overdue' }, { reason: 'Overdue' }],
    ['UnsuspendAccount', {}, {}],
    ['ChangePackage', { configoption1: 'Larger' }, { package: 'Larger' }],
    ['ChangePassword', {}, { password: PASSWORD }],
    ['TerminateAccount', {}, {}],
  ]) {
    assert.deepEqual(await call(name, server(more)), { answer: 'success' }, name)
    assert.deepEqual(calls.pop(), {
      path: '/api/integrations/whmcs/provision', token: TOKEN, language: 'en',
      sent: { system: 'whmcs', action: name, username: 'shopco', domain: 'shopco.example.com', ...sent },
    })
  }
  assert.deepEqual((await call('TestConnection')).answer, { success: true, error: '' })
})

test('what the panel answers reaches the staff as its own words', async () => {
  reset({ replies: {
    CreateAccount: { status: 409, body: { code: 'CONFLICT', detail: 'the username is taken' } },
    SuspendAccount: { status: 401, body: { detail: 'invalid billing integration token' } },
    UnsuspendAccount: { status: 502, raw: '<html>Bad gateway</html>' },
    TerminateAccount: { raw: 'fine' },
    ChangePassword: { raw: '"fine"' },
    ListAccounts: { ok: true },
    TestConnection: { status: 403, body: { detail: 'this address may not use the billing connection' } },
  } })
  assert.equal((await call('CreateAccount')).answer, 'the username is taken')
  assert.match((await call('SuspendAccount')).answer, /refused the token/)
  assert.match((await call('UnsuspendAccount')).answer, /HTTP status 502/)
  for (const name of ['TerminateAccount', 'ChangePassword']) {
    assert.match((await call(name)).answer, /HTTP status 200/, 'an answer that is not the panel’s is no success')
  }
  assert.deepEqual((await call('TestConnection')).answer, { success: false, error: 'this address may not use the billing connection' })
  // Sync Accounts ends the services a list misses, so a list that is not there is a failure.
  assert.deepEqual(await call('ListAccounts'), { answer: { success: false, error: 'The xPanel server answered without a list of accounts.' } })
})

test('nothing is sent to a server whose certificate is not trusted, and a lost answer may be asked again', async () => {
  reset({ replies: { CreateAccount: 'cut' } })
  assert.match((await call('CreateAccount', server(), { trusted: false })).answer, /certificate of localhost:\d+ is not trusted/)
  assert.equal(calls.length, 0)
  assert.match((await call('CreateAccount', server({ serverhostname: '127.0.0.1' }))).answer, /not trusted/, 'another name')
  assert.equal(calls.length, 0)
  assert.match((await call('CreateAccount', server({ serverport: 1 }))).answer, /cannot be reached/)
  const closing = createTcpServer(socket => { socket.destroy() })
  await new Promise(done => { closing.listen(0, '127.0.0.1', done) })
  assert.match((await call('CreateAccount', server({ serverport: closing.address().port }))).answer, /cannot be reached.*Nothing was sent/)
  closing.close()
  assert.match((await call('CreateAccount')).answer, /answer of localhost:\d+ was lost.*Run it again/)
  assert.equal(calls.length, 1)
})

test('what cannot be right is refused before a call', async () => {
  reset()
  assert.match((await call('CreateAccount', server({ producttype: 'reselleraccount' }))).answer, /not reseller accounts/)
  assert.match((await call('CreateAccount', server({ configoption1: ' ' }))).answer, /Choose the package/)
  assert.match((await call('CreateAccount', server({ serverhostname: '' }))).answer, /Enter the hostname/)
  assert.match((await call('CreateAccount', server({ serveraccesshash: '' }))).answer, /Enter the token/)
  assert.equal(calls.length, 0)
  assert.equal((await call('SuspendAccount', server({ serveraccesshash: '', serverpassword: TOKEN }))).answer, 'success')
})

test('the module log holds no token, password or sign-in link', async () => {
  const url = 'https://panel.example.com:2083/login/open#one-time-secret'
  const service = domainstatus => ({ tblhosting: [{ id: 31, domainstatus }] })
  reset({
    replies: { SignIn: { url }, ChangePassword: { status: 400, body: { detail: `${PASSWORD} is weak` } } },
    data: service('Active'),
  })
  assert.deepEqual((await call('ServiceSingleSignOn')).answer, { success: true, redirectTo: url })
  writeFileSync(files.tables(), JSON.stringify(service('Terminated')))
  assert.equal((await call('ServiceSingleSignOn')).answer.success, false, 'only an active service opens')
  await call('CreateAccount')
  await call('ChangePassword')
  const log = readFileSync(files.log(), 'utf8').trim().split('\n').map(line => JSON.parse(line))
  assert.deepEqual(log.map(([action]) => action), ['SignIn', 'CreateAccount', 'ChangePassword'])
  for (const [action, request, response] of log) {
    const text = JSON.stringify([request, response])
    for (const secret of [TOKEN, PASSWORD, 'one-time-secret', 'w\\u00f6rd', 'wörd']) assert.ok(!text.includes(secret), `${action}: ${secret}`)
  }
  assert.equal(log[1][1].domain, 'shopco.example.com', 'the rest stays readable')
})

test('the texts follow the language of the page', async () => {
  reset({ replies: { SuspendAccount: { status: 401 } } })
  const arabic = { env: { WHMCS_LANGUAGE: 'arabic' } }
  assert.match((await call('SuspendAccount', server(), arabic)).answer, /رفض سيرفر xPanel المفتاح/)
  assert.equal(calls.pop().language, 'ar')
  const keys = name => readFileSync(join(root, `modules/shared/lang/${name}.php`), 'utf8').match(/^ {4}'\w+' =>/gm)
  assert.deepEqual(keys('ar'), keys('en'))
  assert.match((await call('SuspendAccount', server(), { env: { WHMCS_LANGUAGE: 'french' } })).answer, /refused the token/)
})

test('the list of accounts and the usage of each', async () => {
  const service = (id, username, more) => ({ id, server: 7, username, diskusage: 1, disklimit: 2, bwusage: 3, bwlimit: 4, lastupdate: 'old', ...more })
  reset({
    replies: { ListAccounts: { accounts: [
      account('shopco'), account('held', { status: 'suspended', diskBytes: null, trafficBytes: null, email: null, package: null }),
    ] }, ListPackages: { packages: ['Business', 'Larger'] } },
    data: { tblhosting: [service(31, 'shopco'), service(32, 'held'), service(33, 'shopco', { server: 8 })] },
  })
  assert.deepEqual((await call('ListAccounts')).answer.accounts, [
    { email: 'owner@shopco.example.com', username: 'shopco', domain: 'shopco.example.com', uniqueIdentifier: 'shopco', product: 'Business', primaryip: '203.0.113.9', created: '2026-12-01 10:20:30', status: 'Active' },
    { email: '', username: 'held', domain: 'held.example.com', uniqueIdentifier: 'held', product: '', primaryip: '203.0.113.9', created: '2026-12-01 10:20:30', status: 'Suspended' },
  ])
  assert.deepEqual((await call('LoadPackages')).answer, { Business: 'Business', Larger: 'Larger' })
  assert.equal((await call('UsageUpdate')).answer, 'success')
  assert.deepEqual(tables().tblhosting, [
    service(31, 'shopco', { diskusage: 5, disklimit: 2048, bwusage: 1536, bwlimit: 0, lastupdate: '2026-12-29 20:15:00' }),
    service(32, 'held', { disklimit: 2048, bwlimit: 0 }),
    service(33, 'shopco', { server: 8 }),
  ], 'a value nobody measured and a service of another server stay as they were')
})

test('the customer’s page shows saved numbers and offers the sign-in to an active service', async () => {
  const service = { id: 31, domainstatus: 'Active', diskusage: 1536, disklimit: 2048, bwusage: 20, bwlimit: 0, lastupdate: '2026-12-29 20:15:00' }
  const page = async more => {
    reset({ data: { tblhosting: [{ ...service, ...more }] } })
    const { templateVariables: shown, tabOverviewModuleOutputTemplate: template } = (await call('ClientArea')).answer
    assert.ok(existsSync(join(folder, 'whmcs/modules/servers/xpanel', template)))
    assert.equal(calls.length, 0, 'the server is not asked')
    const used = readFileSync(join(folder, 'whmcs/modules/servers/xpanel', template), 'utf8')
    for (const [, name] of used.matchAll(/\$(xpanel\w+)/g)) assert.ok(name in shown, name)
    for (const [, key] of used.matchAll(/\$xpanelText\.(\w+)/g)) assert.ok(key in shown.xpanelText, key)
    return shown
  }
  const active = await page({})
  assert.equal(active.xpanelActive, true)
  assert.match(active.xpanelSignIn, /id=31&dosinglesignon=1$/)
  assert.deepEqual(active.xpanelMeters, {
    disk: { used: '1.5 GB', limit: '2 GB', percent: 75 }, traffic: { used: '20 MB', limit: null, percent: null },
  })
  assert.equal(active.xpanelMeasured, '2026-12-29 20:15')
  const held = await page({ domainstatus: 'Suspended', lastupdate: '0000-00-00 00:00:00' })
  assert.deepEqual([held.xpanelActive, held.xpanelMeasured], [false, null])
})

// ---- Handing the services of a moved server over --------------------------------------------------

const hosting = (id, username, more = {}) => ({
  id, userid: 1, packageid: 3, server: 2, domain: `${username}.example.com`, username, password: `sealed-${id}`,
  domainstatus: 'Active', amount: '10.00', billingcycle: 'Monthly', nextduedate: '2027-01-10', ...more,
})
const shop = () => ({
  tblservers: [
    { id: 2, type: 'cpanel', hostname: 'old.example.com', port: 2087, accesshash: '', password: '' },
    { id: 7, type: 'xpanel', hostname: 'localhost', port, accesshash: '', password: Buffer.from(TOKEN).toString('base64') },
  ],
  tblproducts: [{ id: 3, servertype: 'cpanel', configoption1: 'biz' }, { id: 8, servertype: 'xpanel', configoption1: 'Business' }],
  tblhosting: [
    hosting(31, 'shopco'), hosting(32, 'held', { domainstatus: 'Suspended' }), hosting(33, 'stays'),
    hosting(34, 'renamed'), hosting(35, 'closed'), hosting(36, 'gone', { domainstatus: 'Terminated' }),
    hosting(37, 'other', { packageid: 4 }), hosting(38, 'elsewhere', { server: 5 }),
  ],
  tblcustomfields: [
    { id: 11, type: 'product', relid: 3, fieldname: 'Note' }, { id: 12, type: 'product', relid: 8, fieldname: 'Note' },
  ],
  tblcustomfieldsvalues: [{ fieldid: 11, relid: 31, value: 'ask first' }],
  tblproductconfigoptions: [{ id: 21, gid: 5 }],
  tblproductconfiglinks: [{ gid: 5, pid: 3 }, { gid: 5, pid: 8 }],
  tblhostingconfigoptions: [{ relid: 31, configid: 21 }],
})
const there = { ListAccounts: { accounts: [
  account('shopco'), account('held', { status: 'suspended', package: 'Small' }),
  account('renamed', { domain: 'other.example.com' }), account('closed', { status: 'suspended' }), account('other'),
] } }

/** Runs the tool in a folder that has the module and `init.php` where WHMCS has them. */
function move(args, env) {
  const whmcs = join(folder, 'whmcs')
  cpSync(join(root, 'tests/billing/whmcs/init.php'), join(whmcs, 'init.php'))
  return php([join(whmcs, 'modules/servers/xpanel/move-services.php'), ...args], { env })
}

test('a look at the services changes nothing and says why each is held', async () => {
  reset({ replies: there, data: shop() })
  const { status, stdout, stderr } = await move(['--from=2', '--to=7', '--map=3:8'])
  assert.equal(stderr, '')
  assert.equal(status, 1, 'some are held')
  assert.deepEqual(stdout.trim().split('\n'), [
    'READY service 31 (shopco, shopco.example.com): product 3 to 8',
    'READY service 32 (held, held.example.com): product 3 to 8',
    '      its plan there is Small, the product names Business: Change Package sets it',
    'HELD  service 33 (stays, stays.example.com): its account is not on the xPanel server',
    'HELD  service 34 (renamed, renamed.example.com): its domain there is other.example.com',
    'HELD  service 35 (closed, closed.example.com): its account is suspended there and Active here',
    'HELD  service 37 (other, other.example.com): --map names no new product for product 4',
    '2 ready, nothing changed, 4 held',
  ])
  assert.deepEqual(tables(), shop())
  assert.deepEqual(calls.map(c => c.sent), [{ system: 'whmcs', action: 'ListAccounts' }], 'the panel is only read')
})

test('a service is handed over with its fields, and comes back', async () => {
  reset({ replies: there, data: shop() })
  const record = join(folder, 'record.jsonl')
  const args = ['--from=2', '--to=7', '--map=3:8', '--service=31', '--apply']
  const without = await move(args)
  assert.equal(without.status, 2)
  assert.match(without.stderr, /--apply needs --record/)
  assert.deepEqual(tables(), shop())

  const done = await move([...args, `--record=${record}`])
  assert.equal(done.status, 0, done.stdout + done.stderr)
  const wanted = shop()
  Object.assign(wanted.tblhosting[0], { packageid: 8, server: 7 })
  wanted.tblcustomfieldsvalues.push({ fieldid: 12, relid: 31, value: 'ask first' })
  assert.deepEqual(tables(), wanted, 'one service, its product, server and field')
  assert.deepEqual(calls.map(c => c.sent.action), ['ListAccounts'], 'no account is touched')

  assert.match((await move([`--undo=${record}`])).stdout, /^WOULD service 31 to product 3 on server 2$/m)
  assert.deepEqual(tables(), wanted)
  const back = await move([`--undo=${record}`, '--apply'])
  assert.equal(back.status, 0, back.stdout)
  assert.deepEqual(tables().tblhosting, shop().tblhosting)
  assert.match((await move([`--undo=${record}`, '--apply'])).stdout, /^SKIP /m, 'a second time does nothing')
  rmSync(record)
})

test('a service that would lose something is held, and a surprise stops the run', async () => {
  const data = shop()
  data.tblcustomfields.pop()
  data.tblproductconfiglinks.pop()
  data.tblhosting[1] = hosting(32, 'shopco')
  reset({ replies: there, data })
  const { stdout } = await move(['--from=2', '--to=7', '--map=3:8', '--service=31'])
  assert.match(stdout, /no custom field "Note"; the new product lacks a configurable option of this service; another service has the same username/)

  const record = join(folder, 'record.jsonl')
  const args = ['--from=2', '--to=7', '--map=3:8', '--apply', `--record=${record}`]
  for (const [fault, why] of [['refused', /WHMCS refused: Service ID Not Found/], ['price', /WHMCS also changed amount.*--undo=/]]) {
    reset({ replies: there, data: shop() })
    const ran = await move(args, { WHMCS_FAULT: fault })
    assert.equal(ran.status, 2)
    assert.match(ran.stderr, why)
    assert.equal(tables().tblhosting[1].server, 2, 'the next service stays')
    rmSync(record)
  }
  reset({ replies: { ListAccounts: { status: 503, body: { detail: 'busy' } } }, data: shop() })
  assert.match((await move(args)).stderr, /^STOP {2}busy$/m)
  reset({ replies: there, data: shop() })
  assert.match((await move(['--from=2', '--to=2', '--map=3:8'])).stderr, /does not use the xPanel module/)
  assert.match((await move(['--from=2', '--to=7', '--map=3:3'])).stderr, /product 3 does not use the xPanel module/)
})

// ---- The other billing systems ---------------------------------------------------------------------

const token = { fossbilling: 'accesshash', blesta: 'token', wisecp: 'access_hash' }
const hostname = { fossbilling: 'host', blesta: 'host_name', wisecp: 'hostname' }

/** Runs calls on the module of a system and gives what its stand-in printed. */
async function ask(system, list, more = {}, options) {
  const given = { server: { [hostname[system]]: 'localhost', port, [token[system]]: TOKEN }, calls: list, ...more }
  const { stdout, stderr } = await php([join(root, `tests/billing/${system}.php`), join(folder, system), JSON.stringify(given)], options)
  assert.equal(stderr, '')
  assert.match(stdout, /^\{/, stdout)
  return JSON.parse(stdout)
}
const sent = () => calls.splice(0).map(call => {
  assert.equal(call.path, '/api/integrations/whmcs/provision')
  assert.equal(call.token, TOKEN)
  return call.sent
})
const NAMED = { username: 'shopco', domain: 'shopco.example.com' }
const LINK = 'https://panel.example.com:2083/login/open#one-time-secret'
const holdsNoSecret = log => {
  for (const secret of [TOKEN, PASSWORD, 'pa\\"ss', 'one-time-secret']) assert.ok(!JSON.stringify(log).includes(secret), secret)
}

test('FOSSBilling: the life of an account', async () => {
  reset({ replies: { SignIn: { url: LINK }, ListAccounts: { accounts: [account('other'), account('shopco', { status: 'suspended' })] } } })
  const order = { ...NAMED, password: PASSWORD, ip: '198.51.100.1' }
  const { answers: said, log, form } = await ask('fossbilling', [
    ['testConnection'], ['createAccount', order], ['suspendAccount', order], ['unsuspendAccount', order],
    ['changeAccountPassword', order, PASSWORD], ['changeAccountPackage', order, { name: 'Larger' }],
    ['getLoginUrl', order], ['synchronizeAccount', order], ['cancelAccount', order],
  ].map(([method, of = null, argument = null]) => [method, of, argument]))
  assert.deepEqual(said, [true, true, true, true, true, true, LINK, { ...order, ip: '203.0.113.9', suspended: true }, true])
  assert.deepEqual(sent(), [
    { action: 'TestConnection' },
    { action: 'CreateAccount', ...NAMED, password: PASSWORD, package: 'Business', email: 'owner@shopco.example.com' },
    { action: 'SuspendAccount', ...NAMED }, { action: 'UnsuspendAccount', ...NAMED },
    { action: 'ChangePassword', ...NAMED, password: PASSWORD }, { action: 'ChangePackage', ...NAMED, package: 'Larger' },
    { action: 'SignIn', ...NAMED }, { action: 'ListAccounts' }, { action: 'TerminateAccount', ...NAMED },
  ].map(call => ({ system: 'fossbilling', ...call })))
  assert.equal(log.length, 9)
  holdsNoSecret(log)
  assert.equal(form.label, 'xPanel')
  assert.equal(form.form.credentials.fields[0].secret, true)
})

test('FOSSBilling: an order without an account ends without a call, and the rest is refused in words', async () => {
  reset({ replies: { CreateAccount: { status: 409, body: { detail: 'the username is taken' } } } })
  const refused = { ...NAMED, username: '' }
  const { answers: said, log } = await ask('fossbilling', [
    ['cancelAccount', refused, null], ['suspendAccount', refused, null], ['createAccount', { ...NAMED, reseller: true }, null],
    ['changeAccountDomain', NAMED, 'other.example.com'], ['changeAccountUsername', NAMED, 'other'], ['changeAccountIp', NAMED, '203.0.113.1'],
    ['getLoginUrl', null, null], ['getResellerLoginUrl', null, null],
  ])
  assert.equal(said[0], true)
  assert.match(said[1].error, /no username/)
  assert.match(said[2].error, /not reseller accounts/)
  for (const answer of said.slice(3, 6)) assert.match(answer.error, /in xPanel itself/)
  assert.deepEqual(said.slice(6), ['https://localhost:2083/', `https://localhost:${port}/`])
  assert.deepEqual([calls, log], [[], []])
  assert.deepEqual((await ask('fossbilling', [['createAccount', NAMED, null]])).answers, [{ error: 'the username is taken' }])
  const arabic = await ask('fossbilling', [['suspendAccount', refused, null]], { locale: 'ar_SA' })
  assert.match(arabic.answers[0].error, /[\u0600-\u06ff]/)
  assert.match((await ask('fossbilling', [['testConnection', null, null]], {}, { trusted: false })).answers[0].error, /is not trusted/)
})

test('FOSSBilling: a version whose orders can name an account is refused', async () => {
  reset({ replies: { SignIn: { url: LINK } } })
  const [old, first] = [await ask('fossbilling', [['getLoginUrl', NAMED, null]], { version: '0.8.5' }), await ask('fossbilling', [['getLoginUrl', NAMED, null]], { version: '0.8.6' })]
  assert.match(old.answers[0].error, /0\.8\.6 or later/)
  assert.equal(first.answers[0], LINK)
  assert.equal(sent().length, 1)
})

const field = (key, value, encrypted = 0) => ({ key, value, encrypted })
const held = (more = {}) => ({
  id: 31, status: 'active',
  fields: [field('xpanel_domain', NAMED.domain), field('xpanel_username', NAMED.username), field('xpanel_password', 'the old one'),
    field('xpanel_made', '1')], ...more,
})
const sold = name => ({ id: 5, meta: { package: name } })

test('Blesta: the life of an account', async () => {
  reset({ replies: { ListPackages: { packages: ['Business', 'Larger'] } } })
  const order = { xpanel_domain: ' Shopco.example.com ', xpanel_username: 'shopco', xpanel_password: PASSWORD, client_id: 9, use_module: 'true' }
  const { answers: said, log } = await ask('blesta', [
    ['addService', sold('Business'), order],
    ['editService', sold('Business'), held(), { xpanel_password: PASSWORD, use_module: 'true' }],
    ['suspendService', sold('Business'), held({ suspension_reason: 'Overdue' })], ['unsuspendService', sold('Business'), held()],
    ['changeServicePackage', sold('Business'), sold('Larger'), held()], ['changeServicePackage', sold('Business'), sold('Business'), held()],
    ['getPackageFields', { id: 1, meta: { package: 'Larger' } }], ['addPackage', { meta: { package: 'Larger' } }],
    ['cancelService', sold('Business'), held()],
  ])
  const kept = [field('xpanel_domain', NAMED.domain), field('xpanel_username', NAMED.username), field('xpanel_password', PASSWORD, 1),
    field('xpanel_made', 1)]
  assert.deepEqual(said.slice(0, 6), [kept, kept, null, null, null, null])
  assert.deepEqual(said[6].fields[0].inside[0].slice(0, 4), ['fieldSelect', 'meta[package]', { Business: 'Business', Larger: 'Larger' }, 'Larger'])
  assert.deepEqual(said[7], [field('package', 'Larger')])
  assert.deepEqual(sent(), [
    { action: 'CreateAccount', ...NAMED, password: PASSWORD, package: 'Business', email: 'owner@shopco.example.com' },
    { action: 'ChangePassword', ...NAMED, password: PASSWORD }, { action: 'SuspendAccount', ...NAMED, reason: 'Overdue' },
    { action: 'UnsuspendAccount', ...NAMED }, { action: 'ChangePackage', ...NAMED, package: 'Larger' }, { action: 'ListPackages' },
    { action: 'TerminateAccount', ...NAMED },
  ].map(call => ({ system: 'blesta', ...call })))
  holdsNoSecret(log)
})

test('Blesta: a server is saved once it answered, and what fails sets an error', async () => {
  reset()
  const row = { server_name: '', host_name: ' localhost ', port, token: ` ${TOKEN} ` }
  const saved = [field('server_name', 'localhost'), field('host_name', 'localhost'), field('port', port), field('token', TOKEN, 1)]
  const { answers: said } = await ask('blesta', [
    ['addModuleRow', row], ['editModuleRow', { id: 4, meta: { token: TOKEN } }, { ...row, token: '' }], ['addModuleRow', { ...row, token: '' }],
    ['editService', sold('Business'), held(), { xpanel_username: 'other', use_module: 'true' }],
    ['addService', sold('Business'), { xpanel_domain: '', use_module: 'true' }], ['addPackage', { meta: {} }],
  ])
  assert.deepEqual(said.slice(0, 2), [saved, saved])
  assert.match(said[2].errors.api.invalid, /Enter the token/)
  assert.match(said[3].errors.xpanel_username.invalid, /in xPanel itself/)
  assert.ok(said[4].errors.xpanel_domain && said[5].errors['meta[package]'])
  assert.deepEqual(sent().map(call => call.action), ['TestConnection', 'TestConnection'])

  reset({ replies: Object.fromEntries(['CreateAccount', 'SuspendAccount', 'TerminateAccount'].map(name => [name, { status: 409, body: { detail: 'not now' } }])) })
  const waiting = { xpanel_domain: NAMED.domain, use_module: 'false' }
  const failed = await ask('blesta', [
    ['addService', sold('Business'), { ...waiting, use_module: 'true' }], ['suspendService', sold('Business'), held()], ['cancelService', sold('Business'), held()],
    ['addService', sold('Business'), waiting],
  ])
  for (const answer of failed.answers.slice(0, 3)) assert.deepEqual(answer, { errors: { api: { invalid: 'not now' } } })
  assert.equal(sent().length, 3, 'an order that waits makes no account')
  assert.equal(failed.answers[3].length, 3)
  assert.match((await ask('blesta', [['suspendService', sold('Business'), held()]], { server: null })).answers[0].errors.module_row.invalid, /Add an xPanel server/)
})

test('Blesta: a customer names no account, and a service that never had one reaches none', async () => {
  reset()
  const order = { xpanel_domain: NAMED.domain, xpanel_username: NAMED.username, xpanel_made: 1, client_id: 9 }
  const [waits, carriedOut] = [{ ...order, use_module: 'false' }, { ...order, use_module: 'true' }]
  const value = (fields, key) => fields.find(one => one.key === key)?.value
  const add = vars => ['addService', sold('Business'), vars]
  const made = /^shopcoex[0-9a-f]{6}$/

  const customer = await ask('blesta', [add(waits), add(carriedOut),
    ['editService', sold('Business'), held(), { xpanel_username: 'other', use_module: 'false' }],
  ], { session: { blesta_client_id: 9 } })
  for (const fields of customer.answers.slice(0, 2)) assert.match(value(fields, 'xpanel_username'), made)
  assert.equal(value(customer.answers[0], 'xpanel_made'), undefined, 'an order cannot carry the mark')
  assert.equal(value(customer.answers[1], 'xpanel_made'), 1)
  assert.match(customer.answers[2].errors.xpanel_username.invalid, /in xPanel itself/)
  assert.match(sent()[0].username, made)
  assert.match(value((await ask('blesta', [add(waits)])).answers[0], 'xpanel_username'), made, 'a visitor who is not signed in')

  const never = held({ status: 'pending', fields: held().fields.slice(0, 3) })
  const refused = await ask('blesta', [
    ['editService', sold('Business'), never, { xpanel_password: PASSWORD, use_module: 'true' }],
    ['suspendService', sold('Business'), never], ['unsuspendService', sold('Business'), never], ['cancelService', sold('Business'), never],
    ['changeServicePackage', sold('Business'), sold('Larger'), never],
  ])
  for (const { errors } of refused.answers) assert.match(errors.api.invalid, /not on the xPanel server/)
  await ask('blesta', [['tabAccount', sold('Business'), { ...never, status: 'active' }, null, { sign_in: '1' }]])
  assert.deepEqual(sent(), [])

  const staff = await ask('blesta', [add(waits), [...add(waits), null, null, 'active'],
    ['editService', sold('Business'), never, { xpanel_username: 'other', use_module: 'false' }],
    ['editService', sold('Business'), { ...never, status: 'active' }, { xpanel_username: 'other', use_module: 'false' }],
  ], { session: { blesta_staff_id: 1 } })
  assert.deepEqual(staff.answers.map(fields => [value(fields, 'xpanel_username'), value(fields, 'xpanel_made')]),
    [['shopco', undefined], ['shopco', 1], ['other', undefined], ['other', 1]])
})

test('Blesta: the pages show the saved values and open the account of an active service', async () => {
  reset({ replies: { SignIn: { url: LINK } } })
  const server = { id: 4, meta: { server_name: 'Main <one>', host_name: 'localhost', port, token: TOKEN } }
  for (const language of ['en_us', 'ar_xa']) {
    const { answers: said, edited, messages } = await ask('blesta', [
      ['manageModule', { id: 2, rows: [server] }, {}], ['manageAddRow', {}], ['manageEditRow', server, {}],
      ['tabAccount', sold('Business'), held()], ['tabAccount', sold('Business'), held(), null, { sign_in: '1' }],
      ['tabAccount', sold('Business'), held({ status: 'suspended' }), null, { sign_in: '1' }],
      ['tabAccount', sold('Business'), held(), null, { change_password: '1', new_password: PASSWORD }],
      ['tabAccount', sold('Business'), held(), null, { change_password: '1', new_password: 'short' }],
    ], { language })
    assert.match(said[0], /Main &lt;one&gt;/)
    assert.match(said[1], /"port",2087/)
    assert.match(said[2], new RegExp(`"port",${port}`))
    assert.ok(said.slice(0, 3).every(page => !page.includes(TOKEN)), 'the token is not shown')
    assert.ok(!said[3].includes(LINK) && said[4].includes(LINK) && !said[5].includes(LINK))
    assert.ok(said[7].errors.new_password)
    assert.deepEqual(edited, [[31, { key: 'xpanel_password', value: PASSWORD, encrypted: 'true' }]])
    assert.equal(messages.length, 1)
    assert.equal(/[\u0600-\u06ff]/.test(said[3]), language === 'ar_xa')
    assert.deepEqual(sent().map(call => call.action), ['SignIn', 'ChangePassword'])
  }
})

test('WiseCP: the life of an account', async () => {
  reset({ replies: { SignIn: { url: LINK }, ListPackages: { packages: ['Business', 'Larger'] } } })
  const service = { domain: 'Shopco.example.com', creation_info: { plan: 'Business' } }
  const first = await ask('wisecp', [['test_connect'], ['create']], { options: service })
  const [test, create] = sent()
  assert.deepEqual(test, { system: 'wisecp', action: 'TestConnection' })
  const { username, password } = create
  assert.match(username, /^shopcoex[0-9a-f]{6}$/)
  assert.deepEqual(create, {
    system: 'wisecp', action: 'CreateAccount', username, domain: NAMED.domain, password, package: 'Business', email: 'owner@shopco.example.com',
  })
  const { config } = first.saved[0]
  assert.equal(config.user, username)
  assert.ok(!JSON.stringify(first).includes(password), 'the password is sealed in the options and hidden in the log')
  assert.deepEqual(first.answers, [true, { config: { ...config, account_claim: `claim:${username}` }, ip: '' }])

  await ask('wisecp', [['create']], { options: { ...service, config } })
  assert.deepEqual(sent(), [create], 'the queue asks a second time for the same account')

  const options = { ...service, config: { user: 'shopco' } }
  const { answers: said, log, saved, config: about } = await ask('wisecp', [
    ['suspend'], ['unsuspend'], ['change_password', PASSWORD], ['upgrade', { module_data: { plan: 'Larger' } }], ['sso_panel_login'],
    ['upgrade', { module_data: '{"plan":"Small"}' }],
    ['product_configuration', { plan: 'Larger' }], ['cancel'], ['sso_root_panel_login'],
  ], { options })
  assert.deepEqual(said.slice(0, 5), [true, true, true, true, LINK])
  assert.deepEqual([said[6].plan.type, said[6].plan.value, said[6].plan.options], ['dropdown', 'Larger', { Business: 'Business', Larger: 'Larger' }])
  assert.deepEqual([said[5], ...said.slice(7)], [true, true, `https://localhost:${port}/`])
  const named = { username: 'shopco', domain: service.domain }
  assert.deepEqual(sent(), [
    { action: 'SuspendAccount', ...named }, { action: 'UnsuspendAccount', ...named }, { action: 'ChangePassword', password: PASSWORD, ...named },
    { action: 'ChangePackage', package: 'Larger', ...named }, { action: 'SignIn', ...named }, { action: 'ChangePackage', package: 'Small', ...named },
    { action: 'ListPackages' }, { action: 'TerminateAccount', ...named },
  ].map(call => ({ system: 'wisecp', ...call })))
  assert.equal(saved.length, 1, 'the new password is kept')
  holdsNoSecret([log, saved])
  assert.equal(about['require-access-hash'], true)
})

test('WiseCP: what fails is an exception with the words of the panel', async () => {
  reset({ replies: { SuspendAccount: { status: 409, body: { detail: 'not now' } }, ListPackages: { status: 401 } } })
  const { answers: said } = await ask('wisecp', [
    ['suspend'], ['product_configuration', { plan: 'Business' }], ['upgrade', {}], ['change_password', PASSWORD],
  ], { options: { domain: NAMED.domain, config: { user: 'shopco' } } })
  assert.deepEqual(said[0], { error: 'not now' })
  assert.deepEqual([said[1].plan.type, said[1].plan.value], ['text', 'Business'], 'the plan can be typed while the server does not answer')
  assert.match(said[2].error, /Choose the package/)
  const { answers: without } = await ask('wisecp', [['suspend'], ['cancel'], ['create']], { language: 'ar' })
  for (const { error } of without) assert.match(error, /[\u0600-\u06ff]/)
})

test('a username made for an account is one the panel accepts, and is never made twice', async () => {
  const reserved = readFileSync(join(root, 'rust/crates/xpanel-core/src/validation.rs'), 'utf8')
    .match(/RESERVED_USERNAME_PREFIXES[^=]*= &?\[([^\]]*)\]/)[1].match(/\w+/g)
  const domains = [...reserved.map(name => `${name}-shop.example.com`), '365.example.com', 'مثال.example.com', '123', 'a.io', 'a.io']
  const { stdout } = await php(['-r', `require '${join(root, 'modules/shared/Client.php')}';
    echo json_encode(array_map(Xpanel\\Billing\\Client::username(...), json_decode($argv[1])));`, JSON.stringify(domains)])
  const made = JSON.parse(stdout)
  assert.equal(new Set(made).size, domains.length)
  for (const name of made) {
    assert.match(name, /^[a-z][a-z0-9]{3,15}$/)
    assert.ok(!reserved.some(start => name.startsWith(start)), name)
  }
})
