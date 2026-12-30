// The WHMCS module against a panel that answers over TLS and a stand-in for WHMCS (tests/whmcs).
import test, { before, after } from 'node:test'
import assert from 'node:assert/strict'
import { cpSync, existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { spawn, spawnSync } from 'node:child_process'
import { createServer } from 'node:https'
import { createServer as createTcpServer } from 'node:net'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'

const root = fileURLToPath(new URL('..', import.meta.url))
const TOKEN = 'xpw_token-of-the-test'
const PASSWORD = 'pa"ss/wörd&1'
let folder, panel, port, calls, answers

const account = (username, more = {}) => ({
  username, domain: `${username}.example.com`, email: `owner@${username}.example.com`, package: 'Business',
  ip: '203.0.113.9', createdAt: '2026-12-01T10:20:30.000Z', status: 'active', suspendReason: null,
  diskBytes: 5 * 1048576, diskLimitMb: 2048, trafficBytes: 1536 * 1048576, trafficLimitMb: null, ...more,
})

before(async () => {
  folder = mkdtempSync(join(tmpdir(), 'xpanel-whmcs-'))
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
  const { stdout, stderr } = await php([join(root, 'tests/whmcs/call.php'), name, JSON.stringify(params)], options)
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
      sent: { action: name, username: 'shopco', domain: 'shopco.example.com', ...sent },
    })
  }
  assert.deepEqual((await call('TestConnection')).answer, { success: true, error: '' })
})

test('what the panel answers reaches the staff as its own words', async () => {
  reset({ replies: {
    CreateAccount: { status: 409, body: { code: 'CONFLICT', detail: 'the username is taken' } },
    SuspendAccount: { status: 401, body: { detail: 'invalid WHMCS integration token' } },
    UnsuspendAccount: { status: 502, raw: '<html>Bad gateway</html>' },
    TerminateAccount: { raw: 'fine' },
    ChangePassword: { raw: '"fine"' },
    ListAccounts: { ok: true },
    TestConnection: { status: 403, body: { detail: 'this address may not use the WHMCS connection' } },
  } })
  assert.equal((await call('CreateAccount')).answer, 'the username is taken')
  assert.match((await call('SuspendAccount')).answer, /refused the token/)
  assert.match((await call('UnsuspendAccount')).answer, /HTTP status 502/)
  for (const name of ['TerminateAccount', 'ChangePassword']) {
    assert.match((await call(name)).answer, /HTTP status 200/, 'an answer that is not the panel’s is no success')
  }
  assert.deepEqual((await call('TestConnection')).answer, { success: false, error: 'this address may not use the WHMCS connection' })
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
  const keys = name => readFileSync(join(root, `modules/servers/xpanel/lang/${name}.php`), 'utf8').match(/^ {4}'\w+' =>/gm)
  assert.deepEqual(keys('arabic'), keys('english'))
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
    assert.ok(existsSync(join(root, 'modules/servers/xpanel', template)))
    assert.equal(calls.length, 0, 'the server is not asked')
    const used = readFileSync(join(root, 'modules/servers/xpanel', template), 'utf8')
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

/** Runs the tool in a folder that has the module where WHMCS has it. */
function move(args, env) {
  const whmcs = join(folder, 'whmcs')
  cpSync(join(root, 'modules'), join(whmcs, 'modules'), { recursive: true })
  cpSync(join(root, 'tests/whmcs/init.php'), join(whmcs, 'init.php'))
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
  assert.deepEqual(calls.map(c => c.sent), [{ action: 'ListAccounts' }], 'the panel is only read')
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
