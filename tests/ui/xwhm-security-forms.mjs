// The forms of the xWHM service, security and server pages in the built interface, on synthetic data offline: the
// header saves only the form on the screen, every form has its own save, an edit outlives a change of the tab, a
// firewall prefix list is never replaced unseen, the firewall and the WAF are set by dragging, levels and one press, outgoing connections are watched before they are refused, known attackers are refused list by list, a domain is proven, websites are cleaned file by file, the server is repaired
// line by line and taken back, the block lists are asked on request and name each address they hold, the SSH form saves as one and asks before it closes a way in, the panel's certificate and a wildcard are ordered, every
// changed page template is saved, the quotas start where the page says, an S3 key for backups is saved and cleared from
// the screen, and a DNS report reads every zone.
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { headerAlertReplies } from './fixtures/header-alerts.mjs'
import { completeReply } from './fixtures/reply-data.mjs'
import { databaseUse, slowQueries } from './fixtures/database-use.mjs'
import { repairView } from './fixtures/repair-center.mjs'
import { mailQuality, reputation } from './fixtures/reputation.mjs'
import { knownView, outgoingView } from './fixtures/outgoing.mjs'
import { cleanerFile, cleanerRules, cleanerSite, cleanerTrace, cleanerView } from './fixtures/site-cleaner.mjs'

const root = resolve(import.meta.dirname, '../..')
const dist = resolve(root, 'apps/ui/dist')
const origin = 'https://whm.invalid:2087'
process.env.PLAYWRIGHT_BROWSERS_PATH ??= resolve(root, '.tools/playwright-browsers')
const { chromium, expect: baseExpect } = await import('@playwright/test')
const expect = baseExpect.configure({ timeout: 60_000 })

const revision = letter => letter.repeat(64)
const now = Date.UTC(2026, 0, 1)
const catalog = path => JSON.parse(readFileSync(resolve(root, 'apps/ui/src/lib/locales', path), 'utf8'))
const TEXT = Object.fromEntries(['en', 'ar'].map((language) => {
  const { common: shell, table } = catalog(`${language}.json`)
  const { templates } = catalog(`xwhmAccounts/${language}.json`)
  const { setupServer, backupDestinations } = catalog(`xwhmServer/${language}.json`)
  const { dnsZones, reputation: standing } = catalog(`xwhmMail/${language}.json`)
  const { repairCenter } = catalog(`xwhmMonitoring/${language}.json`)
  const { dbUse } = catalog(`xwhmSoftware/${language}.json`)
  return [language, { ...catalog(`xwhmSecurity/${language}.json`), shell, table, templates, setupServer, backupDestinations, dnsZones, standing, repairCenter, dbUse }]
}))

/** `replies` answers a call by method and path; any other read gets a complete generated reply. */
async function open(browser, language, width, replies = {}) {
  const context = await browser.newContext({ offline: true, serviceWorkers: 'block', viewport: { width, height: width < 600 ? 844 : 900 } })
  const auth = { surface: 'xwhm', entryPoint: 'xwhm', mfaMode: 'disabled' }
  const fixed = {
    'GET /api/auth/context': {
      ...auth, defaultLocale: language, externalProviders: [], offlineMode: false,
      branding: { productName: 'xWHM', defaultTheme: 'light', defaultDensity: 'comfortable' },
    },
    'GET /api/auth/me': {
      ...auth, home: '/whm', principal: { kind: 'root', id: 'demo', username: 'demo', login: 'demo' },
      adminPreferences: { language, theme: 'light', density: 'comfortable' },
    },
    'GET /api/auth/ui-preferences': { state: 'default', uiTheme: 'tools-grid', stylesheet: null, revision: 'offline' },
    // The declared replies leave out a card that every policy shares.
    'GET /api/server/sec/cloud-metadata': { revision: revision('m'), policy: { enabled: true }, active: true, application: 'applied' },
    'GET /api/server/sec/traceroute': { revision: revision('t'), policy: { allowed: true }, application: 'applied', tools: [] },
    ...Object.fromEntries(Object.entries(headerAlertReplies).map(([path, value]) => [`GET ${path}`, value])),
    ...replies,
  }
  const sent = []
  await context.routeWebSocket('**/*', () => {})
  await context.route('**/*', async route => {
    const request = route.request()
    const url = new URL(request.url())
    if (url.origin !== origin) return route.abort()
    if (/^\/((assets|fonts\/plex)\/[\w.-]+|start\.js)$/.test(url.pathname)) return route.fulfill({ path: resolve(dist, url.pathname.slice(1)) })
    if (!url.pathname.startsWith('/api/')) return route.fulfill({ path: resolve(dist, 'index.html') })
    const key = `${request.method()} ${url.pathname}`
    if (request.method() !== 'GET') sent.push({ key, body: request.postDataJSON() })
    const reply = fixed[key]
    if (typeof reply === 'function') return route.fulfill(await reply(request))
    if (reply) return route.fulfill({ json: reply })
    if (request.method() !== 'GET') return route.fulfill({ json: {} })
    const generated = completeReply('xwhm', url.pathname + url.search, undefined, { mode: 'short', now })
    return generated === undefined
      ? route.fulfill({ status: 404, contentType: 'application/problem+json', body: JSON.stringify({ code: 'NOT_FOUND', message: 'not served here' }) })
      : route.fulfill({ json: generated })
  })
  const page = await context.newPage()
  page.setDefaultTimeout(60_000)
  return { context, page, sent }
}

// Each tab: whether the header saves its form, and the button of the form itself, by its key in the catalog.
const APPLY = 'common.saveChanges'
const PAGES = {
  '/whm/services/web': [[true, null], [true, APPLY], [false, 'webServer.applyStack']],
  '/whm/services/dns': [[false, null], [true, APPLY], [false, null]],
  '/whm/services/ftp': [[true, APPLY], [false, null]],
  '/whm/security/ssh': [[true, APPLY], [false, null], [false, null], [false, null]],
  '/whm/security/waf': [[false, null], [false, null], [false, null], [false, null], [false, 'shell.save'], [false, 'shell.save']],
  '/whm/security/isolation': [[false, null], [true, APPLY], [true, 'accountIsolation.saveDisabledFunctions'], [false, 'shell.save'], [false, 'shell.save'], [false, null]],
  '/whm/security/panel-access': [[true, 'panelAccess.saveIpAllowlists'], [true, 'panelAccess.saveGateSettings'], [false, 'panelAddress.movePanel'], [false, null]],
  '/whm/security/sign-in': [[true, APPLY], [false, null], [false, null], [false, null]],
}

async function headerSavesTheFormOnTheScreen(browser, language, width) {
  const text = TEXT[language]
  const label = key => key.split('.').reduce((tree, part) => tree[part], text)
  const { context, page } = await open(browser, language, width)
  for (const [route, tabs] of Object.entries(PAGES)) {
    await page.goto(origin + route)
    const list = page.getByRole('main').getByRole('tab')
    await expect(list, route).toHaveCount(tabs.length)
    for (const [index, [header, own]] of tabs.entries()) {
      await list.nth(index).click()
      const where = `${route}, tab ${index + 1}, ${language}, ${width}`
      await expect(page.locator('.ds-page-head').getByRole('button', { name: label(APPLY), exact: true }), where).toHaveCount(header ? 1 : 0)
      const panel = page.getByRole('tabpanel')
      if (own) {
        const save = panel.getByRole('button', { name: label(own), exact: true })
        await expect(save, where).toHaveCount(1)
        await expect(save, where).toBeVisible()
      }
      if (own !== APPLY) await expect(panel.getByRole('button', { name: label(APPLY), exact: true }), where).toHaveCount(0)
    }
  }
  await context.close()
}

async function stackIsSavedByItsOwnButton(browser, language, width) {
  const text = TEXT[language]
  const plan = { summary: 'nginx 1.29, Apache 2.4.66, PHP 8.4', warnings: ['mod_security is installed with Apache.'] }
  const { context, page, sent } = await open(browser, language, width, { 'POST /api/server/web-stack/preview': plan })
  await page.goto(`${origin}/whm/services/web`)
  const tabs = page.getByRole('main').getByRole('tab')
  const timeout = page.getByLabel(text.webServer.requestTimeoutSeconds)
  await tabs.nth(1).click()
  await timeout.fill('77')
  await tabs.nth(2).click()
  const panel = page.getByRole('tabpanel')
  const apply = panel.getByRole('button', { name: text.webServer.applyStack, exact: true })
  // The plan stands beside the form, or under it on a phone, and never moves the buttons away.
  const { y } = await apply.boundingBox()
  await panel.getByRole('button', { name: text.webServer.previewPlan, exact: true }).click()
  const summary = panel.getByText(plan.summary)
  await expect(summary).toBeVisible()
  await expect(panel.getByText(plan.warnings[0])).toBeVisible()
  const [shown, button] = [await summary.boundingBox(), await apply.boundingBox()]
  if (width < 600) assert.ok(shown.y > button.y, 'the plan is under the form')
  else assert.ok(language === 'ar' ? shown.x + shown.width < button.x : shown.x > button.x + button.width, 'the plan is beside the form')
  assert.ok(Math.abs(button.y - y) < 60, `the buttons moved from ${y} to ${button.y}`)
  await apply.click()
  await expect.poll(() => sent.map(({ key }) => key)).toEqual(['POST /api/server/web-stack/preview', 'POST /api/server/web-stack/apply'])
  // The unsaved edit of the other form is still there.
  await tabs.nth(1).click()
  await expect(timeout).toHaveValue('77')
  await context.close()
}

/** A firewall that keeps what it is sent, and refuses a change based on an older revision. */
function firewall() {
  const state = {
    revision: revision('a'),
    lists: [{ name: 'office', entries: ['203.0.113.0/24', '198.51.100.7'] }, { name: 'partners', entries: ['192.0.2.4'] }],
    rules: [{ id: 'list-office', kind: 'prefix-list', action: 'allow', protocol: null, port: null, source: null, forwardTo: null, list: 'office', comment: '', enabled: true }],
  }
  const view = () => ({
    rules: state.rules, prefixLists: state.lists, revision: state.revision, enabled: true, blockPing: false, session: { ip: '192.0.2.1' },
    doors: {}, countries: null, trusted: [], everyPort: true,
    pending: null, confirmWindowSeconds: 90, staged: null,
    observation: { state: 'read', filtering: true, trafficLimits: false, bans: false, observedAt: '2026-01-01T00:00:00.000Z' },
  })
  const put = name => request => {
    const { entries, expectedRevision } = request.postDataJSON()
    if (expectedRevision !== state.revision) {
      const message = 'the firewall changed; read it again'
      return { status: 409, contentType: 'application/problem+json', body: JSON.stringify({ code: 'CONFLICT', message, detail: message }) }
    }
    state.lists = [...state.lists.filter(list => list.name !== name), { name, entries }].sort((a, b) => a.name.localeCompare(b.name))
    state.revision = revision(String.fromCharCode(state.revision.charCodeAt(0) + 1))
    return { json: view() }
  }
  return {
    state,
    replies: {
      'GET /api/firewall': () => ({ json: view() }),
      'GET /api/firewall/bans': { state: 'read', bans: [] },
      ...Object.fromEntries(['office', 'partners', 'home'].map(name => [`PUT /api/firewall/prefix-lists/${name}`, put(name)])),
    },
  }
}

async function savedListIsNeverReplacedUnseen(browser, language, width) {
  const { shell, firewall: text, prefixLists } = TEXT[language]
  const { state, replies } = firewall()
  const { context, page, sent } = await open(browser, language, width, replies)
  await page.goto(`${origin}/whm/security/firewall`)
  await page.getByRole('main').getByRole('tab').nth(4).click()
  const name = page.getByLabel(text.listName)
  const entries = page.getByLabel(text.ipv4Ipv6AddressesCidrsOne)
  const save = page.getByRole('tabpanel').getByRole('button', { name: text.savePrefixList, exact: true })
  const dialog = page.getByRole('dialog')
  const saves = () => sent.filter(({ key }) => key.startsWith('PUT /api/firewall/prefix-lists/'))

  // A new list has no name of its own accord, and one of a saved name is not saved.
  await expect(name).toHaveValue('')
  await name.fill('office')
  await entries.fill('192.0.2.9')
  await expect(page.getByText(prefixLists.nameTaken)).toBeVisible()
  await expect(save).toBeDisabled()

  // Opening it brings its addresses and keeps the typed one; the rule is a fact.
  await page.getByRole('button', { name: prefixLists.openName.replace('{name}', 'office'), exact: true }).click()
  await expect(entries).toHaveValue('203.0.113.0/24\n198.51.100.7\n192.0.2.9')
  await expect(page.getByText(prefixLists.ruleDecides)).toBeVisible()
  await expect(page.getByRole('combobox', { name: text.ruleAction })).toHaveCount(0)
  await save.click()
  await expect.poll(() => state.lists[0].entries).toEqual(['203.0.113.0/24', '198.51.100.7', '192.0.2.9'])
  await expect(dialog).toHaveCount(0)
  assert.equal('action' in saves()[0].body, false)

  // Removing addresses says how many before the save, and asks.
  await entries.fill('192.0.2.9')
  await expect(page.getByText(prefixLists.removesCount.replace('{count}', '2'))).toBeVisible()
  await entries.fill('')
  await expect(page.getByText(prefixLists.emptyList)).toBeVisible()
  await entries.fill('192.0.2.9')
  await save.click()
  await expect(dialog.getByRole('heading')).toHaveText(new RegExp('office.*2'))
  await expect(dialog).toContainText('203.0.113.0/24')
  await expect(dialog).toContainText(prefixLists.removedLoseAccess)
  await dialog.getByRole('button', { name: shell.cancel, exact: true }).click()
  assert.equal(saves().length, 1)

  // A list opened over unsaved text asks first; the text outlives a change of the tab.
  const tabs = page.getByRole('main').getByRole('tab')
  await tabs.nth(0).click()
  await expect(tabs.nth(0)).toHaveAttribute('aria-selected', 'true')
  await tabs.nth(4).click()
  await expect(entries).toHaveValue('192.0.2.9')
  await page.getByRole('button', { name: prefixLists.editName.replace('{name}', 'partners'), exact: true }).click()
  await dialog.getByRole('button', { name: shell.discard, exact: true }).click()
  await expect(dialog).toHaveCount(0)
  await expect(entries).toHaveValue('192.0.2.4')
  await expect(page.getByRole('combobox', { name: text.ruleAction })).toBeVisible()

  // Another administrator was faster: the save is refused and the text stays.
  await entries.fill('192.0.2.4\n192.0.2.5')
  state.revision = revision('m')
  await save.click()
  await expect(page.locator('[data-toast]').filter({ hasText: 'the firewall changed' })).toBeVisible()
  await expect(entries).toHaveValue('192.0.2.4\n192.0.2.5')
  assert.deepEqual(state.lists.find(list => list.name === 'partners').entries, ['192.0.2.4'])

  // A list that appeared after the first letter is refused, then named.
  await page.getByRole('button', { name: prefixLists.newList, exact: true }).click()
  await dialog.getByRole('button', { name: shell.discard, exact: true }).click()
  await name.fill('home')
  await entries.fill('192.0.2.77')
  state.lists = [...state.lists, { name: 'home', entries: ['203.0.113.200'] }]
  state.revision = revision('q')
  await save.click()
  await expect(page.getByText(prefixLists.nameTaken)).toBeVisible()
  await expect(entries).toHaveValue('192.0.2.77')
  assert.deepEqual(state.lists.find(list => list.name === 'home').entries, ['203.0.113.200'])

  // A confirmed removal is saved and leaves the page free.
  await page.getByRole('button', { name: prefixLists.editName.replace('{name}', 'office'), exact: true }).click()
  await dialog.getByRole('button', { name: shell.discard, exact: true }).click()
  await expect(dialog).toHaveCount(0)
  await entries.fill('203.0.113.0/24')
  await save.click()
  await dialog.getByRole('button', { name: text.savePrefixList, exact: true }).click()
  await expect.poll(() => state.lists.find(list => list.name === 'office').entries).toEqual(['203.0.113.0/24'])
  await expect(dialog).toHaveCount(0)
  await context.close()
}

const HOUR = 3_600_000
/** Three rules, limits with levels, and a day in which one rule caught three visitors of a page and one address attacked three websites. */
function protection() {
  const port = (id, number) => ({
    id, kind: 'port', action: 'allow', protocol: 'tcp', port: number, source: null, forwardTo: null, list: null, comment: '', enabled: true,
  })
  const state = { rules: [port('a', '8080'), port('b', '8443'), port('c', '9090')], sites: {}, revision: revision('a') }
  const web = { pingPerSecond: 25, udpPacketsPerSecond: 120, connectionsPerAddress: 240, newConnectionsPerSecond: 60, newConnectionsBurst: 120,
    networkConnectionsPerSecond: 600, webConnectionsPerAddress: 100, webRequestsPerSecond: 45, webRequestBurst: 90, signInPerMinute: 30,
    quietSeconds: 20, blockMinutes: 10 }
  const levels = { light: { ...web, webRequestsPerSecond: 90 }, balanced: web, strict: { ...web, webRequestsPerSecond: 20 } }
  const none = Object.fromEntries(Object.keys(web).map(name => [name, null]))
  const limits = level => ({
    state: 'saved', revision: revision('f'), policy: { ...none, enabled: true, adaptive: true, networkReviewed: true, level },
    effective: { ...levels[level], enabled: true, adaptive: true, level }, levels, attack: null, observation: null, pending: null, confirmWindowSeconds: 120,
  })
  const caught = (site, path, address, kind) => ({
    site, path, address, kind, method: 'POST', rule: 942100, message: 'Found in a form', stopped: true, hits: 4, last: new Date(Date.now() - HOUR).toISOString(),
  })
  const history = {
    hours: 24, totals: { requests: 900, rules: 24, seen: 400 }, top: {}, refusals: [], sites: [],
    columns: Array.from({ length: 24 }, (_, i) => ({ at: new Date(Date.now() - (24 - i) * HOUR).toISOString(), hours: 1, values: { rules: i } })),
    waf: [
      ...['198.51.100.1', '198.51.100.2', '198.51.100.3'].map(address => caught('shop.example', '/admin/save', address, 'sql')),
      ...['shop.example', 'news.example', 'blog.example'].map(site => caught(site, '/', '203.0.113.44', 'scanner')),
    ],
  }
  const sensor = {
    phase: 'guarding', started: Date.now() - 200 * HOUR, requests: 4000, attacks: 40, now: 0, nowVisitors: 0, usual: 1, held: 1, waiting: 1,
    learning: { requests: 1000, days: 3, daysMax: 7 }, log: [{ at: Date.now() - HOUR, what: 'held', address: '203.0.113.44', minutes: 60 }],
    heldVisitors: [{ address: '203.0.113.44', until: Date.now() + HOUR, times: 1, hits: 12, kinds: ['scanner'] }],
    found: [{ id: '942100 ARGS:note', rule: 942100, field: 'ARGS:note', message: '', kind: 'database', hits: 9, last: Date.now(), paths: ['/cart', '/checkout'],
      pathCount: 2, morePaths: false, visitors: 4, ordinary: 4, trusted: false, verdict: 'harmless', decided: false, open: true,
      exceptions: ['/cart', '/checkout'].map(path => ({ rule: 942100, path, field: 'ARGS:note' })) }],
  }
  return {
    'GET /api/firewall': () => ({ json: {
      rules: state.rules, prefixLists: [], revision: state.revision, enabled: true, blockPing: false, doors: {}, countries: null, trusted: [],
      everyPort: true, session: { ip: '192.0.2.1' }, pending: null, confirmWindowSeconds: 120, staged: null, observation: null,
    } }),
    'GET /api/firewall/bans': { state: 'read', bans: [] },
    'GET /api/firewall/history': history,
    'GET /api/server/sec/flood': limits('balanced'),
    'PUT /api/server/sec/flood': request => ({ json: request.postDataJSON().dryRun
      ? { ...limits('strict'), dryRun: true }
      : { ...limits('strict'), pending: { id: 'p', kind: 'flood', deadline: new Date(Date.now() + 120_000).toISOString(), canConfirm: true } } }),
    'PUT /api/firewall/order': (request) => {
      state.rules = request.postDataJSON().ids.map(id => state.rules.find(rule => rule.id === id))
      return { json: {} }
    },
    'GET /api/server/sec/waf': {
      state: 'saved', revision: revision('w'), clientMaxBodyMb: 128, observation: null,
      policy: { requestsPerSecond: null, burst: null, deniedResponse: 403, denyIps: [], denyPaths: [], denyUserAgents: [], modsecurity: true },
    },
    'GET /api/server/sec/waf-rules': { revision: revision('e'), policy: { engine: 'On', deployedEngine: 'On', staged: [], deployed: [] } },
    'GET /api/server/sec/waf/sites': () => ({ json: { revision: revision('s'), policy: { sites: state.sites }, aiCrawlers: { blocked: [{ name: 'GPTBot', operator: 'OpenAI', page: null }], robotsOnly: ['Google-Extended'] } } }),
    'PUT /api/server/sec/waf/sites': (request) => {
      state.sites = request.postDataJSON().policy.sites
      return { json: {} }
    },
    'PUT /api/server/sec/waf/site': (request) => {
      const { site, level } = request.postDataJSON()
      if (site && level) state.sites = { ...state.sites, [site]: { accountId: 'a0', modsecurity: true, level } }
      return { json: {} }
    },
    'GET /api/server/sec/waf-sensor': request => ({ json: new URL(request.url()).searchParams.get('site')
      ? { cookiesAvailable: true, observedAt: Date.now(), site: 'shop.example', sensor: state.sites['shop.example'] ? sensor : null }
      : { cookiesAvailable: true, observedAt: Date.now(), sites: {} } }),
    'GET /api/server/sec/site-cookies': { site: 'shop.example', state: 'read', cookies: [{ name: 'PHPSESSID', httpOnly: true, secure: true, sameSite: null }] },
    'GET /api/server/sec/cloudflare-waf': request => ({ json: new URL(request.url()).searchParams.get('site')
      ? { site: 'shop.example', accounts: 1, state: state.connected ? 'connected' : 'found', zone: 'shop.example', active: true, proxied: true, checks: [], elsewhere: [] }
      : { accounts: 1, sites: {} } }),
    'POST /api/server/sec/cloudflare-waf/connect': () => { state.connected = true; return { json: {} } },
    'POST /api/server/sec/cloudflare-waf/disconnect': () => { state.connected = false; return { json: {} } },
    'GET /api/domains': { domains: ['shop.example', 'news.example'].map((name, i) => ({ id: `d${i}`, accountId: `a${i}`, name, kind: 'primary' })) },
    'GET /api/accounts': { accounts: ['shop', 'news'].map((username, i) => ({ id: `a${i}`, username })) },
  }
}

async function protectionIsSetByHand(browser, language, width) {
  const { table, protection: text, floodProtection: flood } = TEXT[language]
  const { context, page, sent } = await open(browser, language, width, protection())
  const main = page.getByRole('main')
  const dialog = page.getByRole('dialog')
  const press = (within, name) => within.getByRole('button', { name, exact: true }).click()
  const last = key => sent.filter(one => one.key === key).at(-1)?.body

  // The rules: a key or a drag moves one, and nothing is sent before the whole order is saved.
  await page.goto(`${origin}/whm/security/firewall?tab=rules`)
  const rows = main.locator('.ds-sort > li')
  const order = () => rows.evaluateAll(all => all.map(row => row.dataset.row).join(''))
  await expect(rows).toHaveCount(3)
  await rows.nth(2).locator('.ds-sort__handle').press('Home')
  await expect.poll(order).toBe('cab')
  await expect(rows.nth(0).locator('.ds-sort__handle')).toBeFocused()
  await expect(main.getByRole('status').filter({ hasText: '9090' })).toHaveText(table.movedTo
    .replace('{item}', `${text.letsIn} 9090`).replace('{place}', '1').replace('{count}', '3'))
  await rows.nth(1).evaluate(row => row.scrollIntoView({ block: 'center' }))
  const from = await rows.nth(0).locator('.ds-sort__handle').boundingBox()
  const to = await rows.nth(2).boundingBox()
  await page.mouse.move(from.x + from.width / 2, from.y + from.height / 2)
  await page.mouse.down()
  await page.mouse.move(from.x + from.width / 2, to.y + to.height - 4, { steps: 8 })
  await page.mouse.up()
  await expect.poll(order).toBe('abc')
  // A row let go with Escape goes back, and a key keeps the focus on the row it moved.
  await page.mouse.move(from.x + from.width / 2, from.y + from.height / 2)
  await page.mouse.down()
  await page.mouse.move(from.x + from.width / 2, to.y + to.height - 4, { steps: 8 })
  await page.keyboard.press('Escape')
  await page.mouse.up()
  await expect.poll(order).toBe('abc')
  await rows.nth(0).locator('.ds-sort__handle').press('ArrowDown')
  await expect(rows.nth(1).locator('.ds-sort__handle')).toBeFocused()
  assert.deepEqual(sent, [])
  await press(main, text.saveOrder)
  await expect.poll(() => last('PUT /api/firewall/order')?.ids.join('')).toBe('bac')
  await expect(main.getByText(text.orderChanged)).toHaveCount(0)

  // An address is blocked for a time; the own one never.
  await main.getByRole('tab', { name: text.tabBlocked, exact: true }).click()
  await press(main.getByRole('tabpanel'), text.blockAddress)
  await dialog.getByRole('textbox').fill('192.0.2.1')
  await press(dialog, text.block)
  await expect(dialog.getByText(text.thisIsYou)).toBeVisible()
  await dialog.getByRole('textbox').fill('203.0.113.9')
  await dialog.getByRole('radio', { name: text.sevenDays, exact: true }).check()
  await press(dialog, text.block)
  await expect(dialog).toHaveCount(0)
  assert.deepEqual(last('POST /api/firewall/bans'), { addresses: ['203.0.113.9'], hours: 168 })

  // A level fills the numbers; the change is shown as numbers before it is made.
  await main.getByRole('tab', { name: text.tabFlood, exact: true }).click()
  const rate = main.getByRole('textbox', { name: new RegExp(`^${text.limitWeb}`) })
  await expect(rate).toHaveValue('45')
  await main.getByRole('radio', { name: new RegExp(`^${text.levelStrict}`) }).check()
  await expect(rate).toHaveValue('20')
  await press(main, flood.reviewChanges)
  await expect(dialog.getByRole('row', { name: new RegExp(text.limitWeb) })).toHaveText(new RegExp('45.*20'))
  assert.equal(last('PUT /api/server/sec/flood').dryRun, true)
  await press(dialog, flood.applyChange)
  await expect(dialog).toHaveCount(0)
  const { dryRun, policy } = last('PUT /api/server/sec/flood')
  assert.deepEqual([dryRun, policy.level, policy.webRequestsPerSecond], [undefined, 'strict', null])

  // Both questions are asked at once, and each is answered with one press.
  await page.goto(`${origin}/whm/security/waf`)
  await press(main, text.allowOnPage)
  await expect.poll(() => last('PUT /api/server/sec/waf/site')).toEqual({
    site: 'shop.example', rule: 942100, path: '/admin/save', remove: false, expectedRevision: revision('s'),
  })
  await press(main, text.blockForDay)
  await expect.poll(() => last('POST /api/firewall/bans')).toEqual({ addresses: ['203.0.113.44'], hours: 24 })
  await press(main, text.itIsAttack)
  await press(main, text.ignore)
  await page.reload()
  await expect(main.getByText(text.reachedWebsites)).toBeVisible()
  await expect(main.getByText(text.visitorStopped)).toHaveCount(0)

  // A site gets its own level, and goes back to the server's.
  await main.getByRole('tab', { name: text.tabWebsites, exact: true }).click()
  const site = main.getByRole('group', { name: text.protectionOf.replace('{site}', 'news.example') })
  await site.getByRole('radio', { name: text.siteStrict, exact: true }).click()
  await expect.poll(() => last('PUT /api/server/sec/waf/sites')?.policy.sites).toEqual({ 'news.example': { accountId: 'a1', modsecurity: true, level: 'strict' } })
  await press(main, text.followServer)
  await expect.poll(() => last('PUT /api/server/sec/waf/sites')?.policy.sites).toEqual({})

  // Every website gets a sensor with one switch; one website opens as a page of its own.
  await main.getByRole('switch', { name: text.adaptiveForAll }).click()
  await expect.poll(() => last('PUT /api/server/sec/waf/site')).toEqual({ level: 'adaptive', expectedRevision: revision('s') })
  await main.getByRole('row', { name: /shop\.example/ }).getByRole('button', { name: text.openSite, exact: true }).click()
  await expect(main.getByRole('heading', { name: 'shop.example', exact: true })).toBeVisible()
  await main.getByRole('radio', { name: new RegExp(`^${text.siteAdaptive}`) }).check()
  await expect.poll(() => last('PUT /api/server/sec/waf/site')).toEqual({ site: 'shop.example', level: 'adaptive', expectedRevision: revision('s') })

  // What the sensor found is allowed as narrowly as it was met, or called an attack; a held visitor is let in.
  await press(main, text.allow)
  await expect.poll(() => last('PUT /api/server/sec/waf/site')).toEqual({
    site: 'shop.example', rule: 942100, field: 'ARGS:note', path: ['/cart', '/checkout'], expectedRevision: revision('s'),
  })
  await press(main, text.itIsAttack)
  await expect.poll(() => last('POST /api/server/sec/waf-sensor/decide')).toEqual({ site: 'shop.example', id: '942100 ARGS:note', attack: true })
  await press(main, text.letIn)
  await expect.poll(() => last('POST /api/server/sec/waf-sensor/release')).toEqual({ site: 'shop.example', address: '203.0.113.44' })

  // An exception by hand names what is wrong before anything is sent.
  await press(main, text.addException)
  const field = name => main.getByRole('textbox', { name: new RegExp(`^${name}`) })
  await field(text.ruleNumber).fill('942100')
  await field(text.onlyOnPage).fill('cart')
  await field(text.onlyInField).fill('note')
  await press(main, text.addException)
  await expect(main.getByText(text.pathWrong)).toBeVisible()
  await expect(main.getByText(text.fieldWrong)).toBeVisible()
  await field(text.onlyOnPage).fill('/cart')
  await field(text.onlyInField).fill('ARGS:note')
  await press(main, text.addException)
  await expect(field(text.ruleNumber)).toHaveCount(0)
  assert.deepEqual(last('PUT /api/server/sec/waf/site'), { site: 'shop.example', rule: 942100, path: '/cart', field: 'ARGS:note', expectedRevision: revision('s') })

  // Cloudflare is connected with one press, and leaving it is asked about.
  await press(main, text.connect)
  await expect.poll(() => last('POST /api/server/sec/cloudflare-waf/connect')).toEqual({ site: 'shop.example' })
  await press(main, text.disconnect)
  await press(page.getByRole('alertdialog').or(dialog), text.disconnect)
  await expect.poll(() => last('POST /api/server/sec/cloudflare-waf/disconnect')).toEqual({ site: 'shop.example' })
  await expect(main.getByRole('button', { name: text.connect, exact: true })).toBeVisible()
  await page.goBack()
  await expect(main.getByRole('switch', { name: text.adaptiveForAll })).toBeVisible()

  await press(main, text.attackMode)
  await press(dialog, text.startAttack)
  await expect(dialog).toHaveCount(0)
  assert.deepEqual(last('POST /api/firewall/attack'), { minutes: 60, checkVisitors: false, openSites: [] })
  await expect(page.locator('[data-toast]').filter({ hasText: text.attackStarted })).toBeVisible()
  await context.close()
}

async function sshFormSavesAsOne(browser, language, width) {
  const { shell, common, ssh: text } = TEXT[language]
  const settings = { port: 22, passwordAuth: false, pubkeyAuth: true, rootLogin: 'prohibit-password', loginAlarm: false, previousPort: null, revision: revision('a') }
  const { context, page, sent } = await open(browser, language, width, {
    'GET /api/server/ssh': () => ({ json: { settings, alarmChannels: ['mail'], host: null } }),
    'PUT /api/server/ssh/login-alarm': request => ({ json: Object.assign(settings, { loginAlarm: request.postDataJSON().enabled }) }),
    'PUT /api/server/ssh': (request) => {
      const { expectedRevision, ...next } = request.postDataJSON()
      const changed = Object.entries(next).some(([key, value]) => settings[key] !== value)
      Object.assign(settings, next)
      return { json: { application: { changed } } }
    },
  })
  await page.goto(`${origin}/whm/security/ssh`)
  const save = page.locator('.ds-page-head').getByRole('button', { name: common.saveChanges, exact: true })
  const alarm = page.getByRole('switch', { name: text.alertInteractiveRootSshSignin })
  const dialog = page.getByRole('dialog')
  const keys = () => sent.map(({ key }) => key)

  // The alert waits for Save, like the settings beside it.
  await alarm.click()
  await expect(alarm).toBeChecked()
  assert.deepEqual(keys(), [])
  await save.click()
  await expect.poll(keys).toEqual(['PUT /api/server/ssh/login-alarm', 'PUT /api/server/ssh'])
  await expect(page.locator('[data-toast]')).toContainText(text.sshLoginAlarmEnabled)
  await expect(alarm).toBeChecked()

  // A save that closes a way to sign in asks first and names it.
  await page.getByRole('combobox', { name: text.rootLoginPolicy }).click()
  await page.getByRole('option', { name: text.noDisableRootSsh }).click()
  await save.click()
  await expect(dialog).toContainText('PermitRootLogin no')
  await expect(dialog).toContainText(text.closeSignInEffect)
  await dialog.getByRole('button', { name: shell.cancel, exact: true }).click()
  await expect(dialog).toHaveCount(0)
  assert.equal(sent.length, 2)
  await save.click()
  await dialog.getByRole('button', { name: common.saveChanges, exact: true }).click()
  await expect(dialog).toHaveCount(0)
  assert.deepEqual([sent.length, sent[2].key, sent[2].body.rootLogin], [3, 'PUT /api/server/ssh', 'no'])
  await context.close()
}

async function everyChangedTemplateIsSaved(browser, language, width) {
  const { shell, templates: text } = TEXT[language]
  const state = { revision: revision('a'), default: '<p>Default</p>', suspended: '<p>Suspended</p>' }
  const view = () => ({
    scope: 'server', revision: state.revision, variables: [],
    pages: Object.fromEntries(['default', 'suspended'].map(kind => [kind, { state: 'custom', html: state[kind], updatedAt: null, shipped: '' }])),
  })
  const put = kind => (request) => {
    const { html, expectedRevision } = request.postDataJSON()
    if (expectedRevision !== state.revision) return { status: 409, contentType: 'application/problem+json', body: JSON.stringify({ code: 'CONFLICT', message: 'changed' }) }
    Object.assign(state, { [kind]: html, revision: revision(String.fromCharCode(state.revision.charCodeAt(0) + 1)) })
    return { json: view() }
  }
  const { context, page } = await open(browser, language, width, {
    'GET /api/accounts/web-templates': () => ({ json: view() }),
    'PUT /api/accounts/web-templates/default': put('default'),
    'PUT /api/accounts/web-templates/suspended': put('suspended'),
  })
  await page.goto(`${origin}/whm/accounts/templates`)
  await page.getByRole('main').getByRole('tab').nth(1).click()
  const save = page.locator('.ds-page-head').getByRole('button', { name: text.saveChangedPages, exact: true })
  const editors = page.getByLabel(text.htmlSource)
  await expect(save).toBeDisabled()
  await editors.nth(0).fill('one')
  await editors.nth(1).fill('two')
  await save.click()
  await expect.poll(() => [state.default, state.suspended]).toEqual(['one', 'two'])
  await expect(page.locator('[data-toast]')).toContainText(`${text.defaultWebsitePage}${shell.listSeparator}${text.suspendedAccountPage}`)
  await expect(save).toBeDisabled()

  // The button of one page saves that page, and the edit of the other stays to be saved.
  await editors.nth(0).fill('three')
  await editors.nth(1).fill('four')
  await page.getByRole('tabpanel').getByRole('button', { name: shell.save, exact: true }).first().click()
  await expect.poll(() => state.default).toBe('three')
  await expect(save).toBeEnabled()
  await expect(editors.nth(1)).toHaveValue('four')
  assert.equal(state.suspended, 'two')
  await save.click()
  await expect.poll(() => state.suspended).toBe('four')
  await context.close()
}

async function quotasStartWhereThePageSays(browser, language, width) {
  const { setupServer: text } = TEXT[language]
  const { context, page, sent } = await open(browser, language, width, {
    'GET /api/setup/wizard': {
      setupComplete: true, settings: null, quotaInitialized: false, quotaInitialization: { status: 'disabled', filesystem: '/srv/homes', reason: null },
    },
    'POST /api/server/quotas/init': { filesystem: '/srv/homes', quota: { status: 'disabled' }, diskLimitGaps: [] },
  })
  await page.goto(`${origin}/whm/server/setup`)
  await expect(page.getByText('/srv/homes', { exact: true })).toBeVisible()
  await page.getByRole('button', { name: text.initializeQuotas, exact: true }).click()
  await expect.poll(() => sent).toEqual([{ key: 'POST /api/server/quotas/init', body: { filesystem: '/srv/homes' } }])
  // The page never says that quotas are on when the server answers that they are not.
  await expect(page.locator('[data-toast]')).toContainText(text.quotasStillOff)
  await page.locator('.ds-page-head').getByRole('button', { name: text.saveServerSettings, exact: true }).click()
  await expect.poll(() => sent.at(-1).key).toBe('PUT /api/server/settings')
  await context.close()
}

async function s3KeyIsSaved(browser, language, width) {
  const { shell, backupDestinations: text } = TEXT[language]
  const saved = { ref: 's3-offsite', label: 'Offsite', kind: 's3', accessKeyId: 'EXAMPLEKEY0000000001', secretAccessKey: 'example/secret+0000000000000000000000001' }
  const { context, page, sent } = await open(browser, language, width)
  await page.goto(`${origin}/whm/backups/destinations`)
  await page.locator('.ds-page-head').getByRole('button', { name: shell.moreActions, exact: true }).click()
  await page.getByRole('menuitem', { name: text.credentialProfiles, exact: true }).click()
  const form = page.getByRole('dialog', { name: text.backupCredentialProfiles, exact: true })
  await form.getByLabel(text.profileKind, { exact: true }).click()
  await page.getByRole('option', { name: text.s3Option, exact: true }).click()
  const save = form.getByRole('button', { name: text.saveProfile, exact: true })
  await expect(save).toBeDisabled()
  const fields = form.getByRole('textbox')
  await fields.nth(0).fill(saved.ref)
  await fields.nth(1).fill(saved.label)
  await fields.nth(2).fill(saved.accessKeyId)
  const secret = form.getByLabel(text.secretAccessKey)
  await expect(secret).toHaveAttribute('type', 'password')
  await secret.fill(saved.secretAccessKey)
  await save.click()
  await expect.poll(() => sent).toEqual([{ key: 'POST /api/backups/workspace/credentials', body: saved }])
  await expect(secret).toHaveValue('')
  await context.close()
}

async function dnsReportReadsEveryZone(browser, language, width) {
  const { table, dnsZones: text } = TEXT[language]
  const zones = Array.from({ length: 60 }, (_, i) => ({ zone: `zone${i}.example.test`, drift: [], saved: { stateSerial: 1 }, live: { state: 'answered', serial: 1 } }))
  const pages = []
  const { context, page } = await open(browser, language, width, {
    'GET /api/server/dns-tools/compare': (request) => {
      const at = Number(new URL(request.url()).searchParams.get('page'))
      pages.push(at)
      if (at === 3 && pages.length === 3) return { status: 503, contentType: 'application/problem+json', body: JSON.stringify({ code: 'UNAVAILABLE', message: 'busy' }) }
      return { json: { zones: zones.slice((at - 1) * 25, at * 25), total: zones.length } }
    },
  })
  await page.goto(`${origin}/whm/dns`)
  await page.getByRole('main').getByRole('tab').nth(3).click()
  const compare = page.getByRole('button', { name: text.compareLiveVsSaved, exact: true })
  const cut = page.getByText(table.onlyFirstShown.replace('{count}', '50'), { exact: true })
  // A page that fails leaves what was read, and says that it is a part.
  await compare.click()
  await expect(cut).toBeVisible()
  await expect(page.locator('[data-toast]')).toContainText(text.comparisonFailed)
  await compare.click()
  await expect(page.getByText(table.pageSummary.replace('{from}', '1').replace('{to}', '25').replace('{total}', '60'), { exact: true })).toBeVisible()
  await expect(cut).toHaveCount(0)
  assert.deepEqual(pages, [1, 2, 3, 1, 2, 3])
  await context.close()
}

async function websitesAreCleaned(browser, language, width) {
  const { cleaner: text } = TEXT[language]
  const { domain } = cleanerSite
  const denyRules = [{ name: 'no-programs', directory: '/cache', extensions: ['php'] }]
  const { context, page, sent } = await open(browser, language, width, {
    'GET /api/server/sec/cleaner': cleanerView,
    'GET /api/server/sec/cleaner/site': request => ({ json: new URL(request.url()).searchParams.get('domain') === domain ? cleanerSite
      : { ...cleanerSite, domain: 'site-05.example', state: 'clean', found: [], honest: [], originals: [], last: null } }),
    'GET /api/server/sec/cleaner/file': request => ({ json: cleanerFile(new URL(request.url()).searchParams.get('id')) }),
    'GET /api/server/sec/cleaner/trace': cleanerTrace,
    'GET /api/server/sec/cleaner/rules': cleanerRules,
    // As the server does: only the domains of one account come with the revision a change is made on.
    'GET /api/domains': request => ({ json: { ...(new URL(request.url()).search === '?workspace=1&accountId=a1' ? { revision: revision('d') } : {}), domains: [{ id: 'd1', accountId: 'a1', name: domain, kind: 'primary', site: { visitorLogOff: true, denyRules } }] } }),
  })
  const main = page.getByRole('main')
  const press = name => main.getByRole('button', { name, exact: true }).click()
  const last = key => sent.filter(one => one.key === key).at(-1)?.body
  await page.goto(`${origin}/whm/security/cleaner`)

  // The website that needs a hand most is open, and each of its files shows what goes out before anything is pressed.
  await expect(main.getByRole('heading', { name: domain, exact: true })).toBeVisible()
  await expect(main.locator('[data-marked=out]')).toHaveCount(1)
  await main.getByRole('button', { name: /^wp-includes\/load\.php/ }).click()
  await main.getByRole('radio', { name: text.afterCleaning, exact: true }).check({ force: true })
  await expect(main.locator('[data-marked=out]')).toHaveCount(0)
  await press(text.cleanFile)
  await expect.poll(() => last('POST /api/server/sec/cleaner/clean')).toEqual({ domain, ids: ['f2'] })
  await press(text.notHarmful)
  await expect.poll(() => last('POST /api/server/sec/cleaner/keep')).toEqual({ domain, id: 'f2', honest: true })
  await press(text.cleanWebsite)
  await expect.poll(() => last('POST /api/server/sec/cleaner/clean')).toEqual({ domain })
  await main.getByText(new RegExp(`^${text.groupKept}`)).click()
  await main.getByRole('button', { name: /footer\.php/ }).click()
  await press(text.putBack)
  await expect.poll(() => last('POST /api/server/sec/cleaner/restore')).toEqual({ domain, id: 'o1' })

  // What closes the way in is done from here; the rules the website has stay beside the new one.
  await press(`${text.doIt}: ${text.stepUpdate.replace('{name}', 'Contact')}`)
  await expect.poll(() => last('POST /api/server/sec/cleaner/update')).toEqual({ domain, install: '', slug: 'contact' })
  await press(`${text.doIt}: ${text.stepMedia}`)
  await expect.poll(() => last('PATCH /api/domains/d1')).toEqual({
    expectedRevision: revision('d'),
    site: { visitorLogOff: true, denyRules: [...denyRules, { name: 'no-programs-2', directory: '/wp-content/uploads', extensions: ['php', 'phtml', 'phar'] }] },
  })

  // A search names the websites it finds, and the address keeps the open one.
  await main.getByRole('searchbox').fill('site-05')
  await main.getByRole('button', { name: `site-05.example: ${text.stateClean}`, exact: true }).click()
  await expect(main.getByText(text.nothingFound, { exact: true })).toBeVisible()
  assert.equal(new URL(page.url()).searchParams.get('site'), 'site-05.example')

  await press(text.checkNow)
  await expect.poll(() => last('POST /api/server/sec/cleaner/check')).toEqual({})
  await press(text.whenChecked)
  const dialog = page.getByRole('dialog')
  await dialog.getByRole('switch', { name: text.cleanNightly }).click()
  await expect.poll(() => last('PUT /api/server/sec/cleaner')).toEqual({ policy: { nightly: true, clean: true, arrival: true }, expectedRevision: cleanerView.revision })
  await dialog.getByRole('switch', { name: text.checkArrival }).click()
  await expect.poll(() => last('PUT /api/server/sec/cleaner')).toEqual({ policy: { nightly: true, clean: false, arrival: false }, expectedRevision: cleanerView.revision })
  await page.keyboard.press('Escape')

  // The administrator's own rules are text that is saved as it stands.
  await press(text.ownRules)
  await dialog.getByRole('textbox', { name: text.rulesText }).fill('rule empty { condition: false }')
  await dialog.getByRole('button', { name: TEXT[language].common.saveChanges, exact: true }).click()
  await expect.poll(() => last('PUT /api/server/sec/cleaner/rules')).toEqual({ policy: { rules: 'rule empty { condition: false }' }, expectedRevision: cleanerRules.revision })
  await expect(dialog).toHaveCount(0)
  await context.close()
}

async function connectionsAreWatchedFirst(browser, language, width) {
  const { protection: text, domainProof: proof } = TEXT[language]
  const { context, page, sent } = await open(browser, language, width, {
    ...protection(), 'GET /api/server/sec/outgoing': outgoingView, 'GET /api/server/sec/bad-addresses': knownView,
    'GET /api/server/sec/domain-proof': { revision: revision('p'), policy: { mode: 'watch' }, unproven: [{ name: 'bank.example', account: 'cedar', at: new Date(now).toISOString(), added: true }] },
  })
  const main = page.getByRole('main')
  const dialog = page.getByRole('dialog').or(page.getByRole('alertdialog'))
  const last = key => sent.filter(one => one.key === key).at(-1)?.body
  const outgoing = 'PUT /api/server/sec/outgoing'
  await page.goto(`${origin}/whm/security/firewall?tab=outgoing`)

  // A destination that a website needs is allowed from its own line.
  await main.getByRole('row').filter({ hasText: '203.0.113.9' }).getByRole('button', { name: text.allow, exact: true }).click()
  await dialog.getByRole('button', { name: text.allow, exact: true }).click()
  await expect.poll(() => last(outgoing)).toEqual({
    policy: { ...outgoingView.policy, allowed: [...outgoingView.policy.allowed, { address: '203.0.113.9', port: 5432, account: 'a1' }] },
    expectedRevision: outgoingView.revision,
  })
  await expect(dialog).toHaveCount(0)

  // Blocking says first how many connections of the accounts it holds for would have been refused.
  await main.getByRole('radio', { name: new RegExp(`^${text.block}`) }).click()
  await expect(dialog).toContainText('229')
  await dialog.getByRole('button', { name: text.block, exact: true }).click()
  await expect.poll(() => last(outgoing)?.policy.mode).toBe('block')
  await expect(dialog).toHaveCount(0)

  // A list that was not watched for a day cannot refuse yet; one that was can, and the way in stays open.
  await main.getByRole('tab', { name: text.tabKnown, exact: true }).click()
  const does = source => main.getByRole('group', { name: text.modeOfSource.replace('{source}', source), exact: true })
  await expect(does('blocklist.de').getByRole('radio', { name: text.block, exact: true })).toBeDisabled()
  await does(text.linkedServers).getByRole('radio', { name: text.block, exact: true }).click({ force: true })
  await expect.poll(() => last('PUT /api/server/sec/bad-addresses')).toEqual({
    policy: { ...knownView.policy, sources: { ...knownView.policy.sources, linked: 'block' } }, expectedRevision: knownView.revision,
  })
  await main.getByRole('button', { name: text.linkCrowdsec, exact: true }).click()
  await dialog.getByLabel(text.crowdsecKey).fill('a-key-of-the-test')
  await dialog.getByRole('button', { name: text.link, exact: true }).click()
  await expect.poll(() => last('POST /api/server/sec/bad-addresses/crowdsec')).toEqual({ key: 'a-key-of-the-test', url: 'http://127.0.0.1:8080' })
  await expect(dialog).toHaveCount(0)

  // Who added a domain that is not proven is named, and the proof is asked for with one press.
  await page.goto(`${origin}/whm/security/isolation`)
  await main.getByRole('tab', { name: proof.title, exact: true }).click()
  await expect(main.getByRole('row').filter({ hasText: 'bank.example' })).toContainText('cedar')
  await main.getByRole('radio', { name: new RegExp(`^${proof.block}`) }).click()
  await expect.poll(() => last('PUT /api/server/sec/domain-proof')).toEqual({ policy: { mode: 'block' }, expectedRevision: revision('p') })
  await context.close()
}

async function serverIsRepaired(browser, language, width) {
  const { repairCenter: text } = TEXT[language]
  const { context, page, sent } = await open(browser, language, width, { 'GET /api/server/repair/areas': repairView })
  const main = page.getByRole('main')
  const press = name => main.getByRole('button', { name, exact: true }).click()
  const area = name => main.getByRole('group', { name: text.areas, exact: true }).getByRole('button', { name: new RegExp(name) })
  const last = key => sent.filter(one => one.key === key).at(-1)?.body
  await page.goto(`${origin}/whm/monitoring/repair`)

  // The area that customers feel is open, and its repair starts with one press.
  await expect(area(text.databases)).toHaveAttribute('aria-pressed', 'true')
  await press(text.repair)
  await expect.poll(() => last('POST /api/server/repair/apply')).toEqual({ area: 'databases', steps: ['table-repair:shop_main.orders'] })

  // A line that is left out is not done.
  await area(text.folders).click()
  await main.getByRole('checkbox', { name: new RegExp(text.closeOpenFiles) }).uncheck()
  await press(text.repair)
  await expect.poll(() => last('POST /api/server/repair/apply')).toEqual({ area: 'folders', steps: ['files-owner:cedar'] })
  assert.equal(new URL(page.url()).searchParams.get('area'), 'folders')

  // What leaves for good is asked about first, and is named.
  await area(text.space).click()
  await press(text.freeSpace)
  const dialog = page.getByRole('alertdialog').or(page.getByRole('dialog'))
  await expect(dialog).toContainText(text.logsWeb)
  await dialog.getByRole('button', { name: text.freeSpace, exact: true }).click()
  await expect.poll(() => last('POST /api/server/repair/apply')).toEqual({
    area: 'space', steps: ['logs:web', 'package-cache:', 'kernels:', 'trash:cedar', 'trash:harbor'],
  })

  // A repair is taken back, and the nightly work is saved by its switch.
  await main.getByRole('button', { name: new RegExp(`^${text.undo}`) }).click()
  await expect.poll(() => last('POST /api/server/repair/undo')).toEqual({ id: 'done0' })
  await main.getByRole('switch', { name: text.repairFolders }).click()
  await expect.poll(() => last('POST /api/server/repair/night')).toEqual({
    policy: { ...repairView.night, folders: true }, expectedRevision: repairView.nightRevision,
  })
  await press(text.checkAgain)
  await expect.poll(() => last('POST /api/server/repair/check')).toEqual({ area: 'space' })
  await press(text.checkNow)
  await expect.poll(() => last('POST /api/server/repair/check')).toEqual({})
  await context.close()
}

async function databasesAreLimited(browser, language, width) {
  const { dbUse: text, shell } = TEXT[language]
  const settings = { values: { 'sql.slowQueryLog': false, 'sql.longQueryTime': 2 }, revision: revision('s') }
  const { context, page, sent } = await open(browser, language, width, {
    'GET /api/server/databases/use': databaseUse,
    'GET /api/server/databases/slow-queries': { ...slowQueries, state: 'off', seconds: null, since: null, rows: [] },
    'GET /api/server/tweak-settings': settings,
  })
  const main = page.getByRole('main')
  const dialog = page.getByRole('dialog').or(page.getByRole('alertdialog'))
  const last = key => sent.filter(one => one.key === key).at(-1)?.body
  const limitsOf = account => main.getByRole('row').filter({ hasText: account }).getByRole('button', { name: text.setLimits, exact: true }).click()
  await page.goto(`${origin}/whm/databases/use`)

  // The limits of every account leave those of single accounts as they are.
  await main.getByRole('textbox', { name: text.connections, exact: true }).fill('80')
  await main.getByRole('button', { name: shell.save, exact: true }).click()
  await expect.poll(() => last('PUT /api/server/databases/use')).toEqual({
    policy: { ...databaseUse.policy, connections: 80 }, expectedRevision: databaseUse.revision,
  })

  // An account gets limits of its own, and goes back to those of every account.
  await limitsOf('cedar')
  await dialog.getByRole('radio', { name: text.ownLimits, exact: true }).check()
  await dialog.getByRole('textbox', { name: text.queryTime, exact: true }).fill('60')
  await dialog.getByRole('button', { name: shell.save, exact: true }).click()
  await expect.poll(() => last('POST /api/server/databases/use/account')).toEqual({ account: 'cedar', connections: 50, seconds: 60 })
  await expect(dialog).toHaveCount(0)
  await limitsOf('harbor')
  await dialog.getByRole('radio', { name: text.likeEveryone, exact: true }).check()
  await dialog.getByRole('button', { name: shell.save, exact: true }).click()
  await expect.poll(() => last('POST /api/server/databases/use/account')).toEqual({ account: 'harbor', own: false })
  await expect(dialog).toHaveCount(0)

  // Recording asks first, since MariaDB restarts, and changes no other setting of the server.
  await main.getByRole('button', { name: text.record, exact: true }).click()
  await expect(dialog).toContainText(text.recordEffect)
  assert.equal(last('PUT /api/server/tweak-settings'), undefined)
  await dialog.getByRole('button', { name: text.record, exact: true }).click()
  await expect.poll(() => last('PUT /api/server/tweak-settings')).toEqual({
    values: { ...settings.values, 'sql.slowQueryLog': true }, expectedRevision: settings.revision,
  })
  await context.close()
}

async function blockListsAreAsked(browser, language, width) {
  const { standing: text } = TEXT[language]
  let asked = false
  const { context, page, sent } = await open(browser, language, width, {
    'GET /api/server/mail-quality': mailQuality,
    'GET /api/server/sec/reputation': () => ({ json: asked ? reputation : { checkedAt: null, addresses: [], domains: [], withoutDate: 0 } }),
    'POST /api/server/sec/reputation/check': () => { asked = true; return { json: {} } },
  })
  const main = page.getByRole('main')
  await page.goto(`${origin}/whm/email/quality`)
  await main.getByRole('tab', { name: text.tab, exact: true }).click()
  await expect(main.getByText(text.notAsked, { exact: true })).toBeVisible()
  await main.getByRole('button', { name: text.askNow, exact: true }).click()

  // The listed address comes first, with a way to every list that holds it, and the tab counts it.
  await expect(main.getByRole('tab', { name: text.tabWarned.replace('{count}', '1'), exact: true })).toBeVisible()
  assert.deepEqual(sent.filter(one => one.key.endsWith('/reputation/check')).map(one => one.body), [{}])
  const links = main.getByRole('link', { name: text.removeAt })
  await expect(links).toHaveCount(2)
  assert.ok((await links.evaluateAll(all => all.map(one => one.href))).every(href => href.startsWith('https://')))

  // The nearest end stands on top, and the search finds a domain by its account.
  const ends = main.getByRole('region', { name: text.domains, exact: true }).getByRole('listitem')
  await expect(ends).toHaveCount(reputation.domains.length)
  await expect(ends.first()).toContainText('bakery.example')
  await main.getByRole('searchbox').fill('shopco')
  await expect(ends).toHaveCount(1)
  await context.close()
}

async function certificatesAreOrdered(browser, language, width, picture = async () => {}) {
  const { serviceCertificates: text, shell } = TEXT[language]
  const run = catalog(`sslStore/${language}.json`).run
  const { sslCertificates: ssl } = catalog(`xwhmMail/${language}.json`)
  const stored = completeReply('xwhm', '/api/certificate-workspace', undefined, { mode: 'short', now })
  const domains = [{ ...stored.domains[0], accountId: stored.accounts[0].id, name: 'northwind.example' }]
  const { context, page, sent } = await open(browser, language, width, { 'GET /api/certificate-workspace': { ...stored, domains } })
  const main = page.getByRole('main')
  const dialog = page.getByRole('dialog')
  const last = key => sent.filter(one => one.key === key).at(-1)?.body

  // The panel's certificate: the name the page is open at, asked for once the terms are accepted; another name moves the panel.
  await page.goto(`${origin}/whm/services/certificates`)
  await main.getByRole('button', { name: shell.moreActions }).first().click()
  await page.getByRole('menuitem', { name: text.panelCertificate, exact: true }).click()
  const name = dialog.getByRole('textbox')
  await expect(name).toHaveValue('whm.invalid')
  const order = dialog.getByRole('button', { name: text.requestCertificate, exact: true })
  await expect(order).toBeDisabled()
  await expect(dialog.getByRole('status')).toHaveCount(0)
  await name.fill('203.0.113.10')
  await expect(dialog.getByRole('status')).toContainText('https://203.0.113.10:2087')
  await dialog.getByRole('checkbox').check()
  await picture(page, 'panel')
  await order.click()
  await expect.poll(() => last('POST /api/server/panel-access/certificate')).toEqual({ name: '203.0.113.10', acceptTerms: true })

  // A wildcard is asked for by one switch beside the domain.
  await page.goto(`${origin}/whm/ssl`)
  await main.getByRole('button', { name: ssl.issueAcme, exact: true }).first().click()
  await dialog.getByRole('switch', { name: run.wildcard }).click()
  await picture(page, 'wildcard')
  await dialog.getByRole('button', { name: ssl.issueCertificateButton, exact: true }).click()
  await expect.poll(() => last(`POST /api/accounts/${stored.accounts[0].username}/certificates`)?.domain).toBe('*.northwind.example')
  await context.close()
}

const browser = await chromium.launch()
try {
  await Promise.all(['en', 'ar'].flatMap(language => [1440, 390].map(async (width) => {
    await headerSavesTheFormOnTheScreen(browser, language, width)
    await stackIsSavedByItsOwnButton(browser, language, width)
    await savedListIsNeverReplacedUnseen(browser, language, width)
    await protectionIsSetByHand(browser, language, width)
    await connectionsAreWatchedFirst(browser, language, width)
    await websitesAreCleaned(browser, language, width)
    await serverIsRepaired(browser, language, width)
    await databasesAreLimited(browser, language, width)
    await blockListsAreAsked(browser, language, width)
    await sshFormSavesAsOne(browser, language, width)
    await certificatesAreOrdered(browser, language, width)
    await everyChangedTemplateIsSaved(browser, language, width)
    await quotasStartWhereThePageSays(browser, language, width)
    await s3KeyIsSaved(browser, language, width)
    await dnsReportReadsEveryZone(browser, language, width)
    console.log(`${language} ${width}: ok`)
  })))
} finally {
  await browser.close()
}
