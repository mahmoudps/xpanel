// The forms of the xWHM service and security pages in the built interface, on synthetic data offline: the header
// saves only the form on the screen, every form has its own save, an edit outlives a change of the tab, and a
// firewall prefix list is never replaced unseen.
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { headerAlertReplies } from './fixtures/header-alerts.mjs'
import { completeReply } from './fixtures/reply-data.mjs'

const root = resolve(import.meta.dirname, '../..')
const dist = resolve(root, 'apps/ui/dist')
const origin = 'https://whm.invalid:2087'
process.env.PLAYWRIGHT_BROWSERS_PATH ??= resolve(root, '.tools/playwright-browsers')
const { chromium, expect: baseExpect } = await import('@playwright/test')
const expect = baseExpect.configure({ timeout: 60_000 })

const revision = letter => letter.repeat(64)
const now = Date.UTC(2026, 0, 1)
const catalog = path => JSON.parse(readFileSync(resolve(root, 'apps/ui/src/lib/locales', path), 'utf8'))
const TEXT = Object.fromEntries(['en', 'ar'].map(language => [language, { shell: catalog(`${language}.json`).common, ...catalog(`xwhmSecurity/${language}.json`) }]))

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
    if (/^\/(assets|fonts\/plex)\/[\w.-]+$/.test(url.pathname)) return route.fulfill({ path: resolve(dist, url.pathname.slice(1)) })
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
const APPLY = 'common.reviewApply'
const PAGES = {
  '/whm/services/web': [[true, null], [true, APPLY], [false, 'webServer.applyStack']],
  '/whm/services/dns': [[false, null], [true, APPLY], [false, null]],
  '/whm/services/ftp': [[true, APPLY], [false, null]],
  '/whm/security/ssh': [[true, APPLY], [false, null], [false, null], [false, null]],
  '/whm/security/waf': [[true, APPLY], [false, 'waf.deployRules'], [false, null]],
  '/whm/security/isolation': [[false, null], [true, APPLY], [true, 'accountIsolation.saveDisabledFunctions'], [false, 'shell.save']],
  '/whm/security/panel-access': [[true, 'panelAccess.saveIpAllowlists'], [true, 'panelAccess.saveGateSettings'], [false, 'panelAddress.movePanel'], [false, null]],
  '/whm/security/sign-in': [[true, APPLY], [false, null], [false, null]],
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
  await page.getByRole('main').getByRole('tab').nth(2).click()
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
  await tabs.nth(2).click()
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

const browser = await chromium.launch()
try {
  for (const language of ['en', 'ar']) for (const width of [1440, 390]) {
    await headerSavesTheFormOnTheScreen(browser, language, width)
    await stackIsSavedByItsOwnButton(browser, language, width)
    await savedListIsNeverReplacedUnseen(browser, language, width)
    console.log(`${language} ${width}: ok`)
  }
} finally {
  await browser.close()
}
