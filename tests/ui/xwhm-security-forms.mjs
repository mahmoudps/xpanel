// The forms of the xWHM service and security pages in the built interface, on synthetic data offline: the header
// saves only the form on the screen, every form has its own save, and an edit outlives a change of the tab.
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
  const { context, page, sent } = await open(browser, language, width)
  await page.goto(`${origin}/whm/services/web`)
  const tabs = page.getByRole('main').getByRole('tab')
  const timeout = page.getByLabel(text.webServer.requestTimeoutSeconds)
  await tabs.nth(1).click()
  await timeout.fill('77')
  await tabs.nth(2).click()
  await page.getByRole('tabpanel').getByRole('button', { name: text.webServer.applyStack, exact: true }).click()
  await expect.poll(() => sent.map(({ key }) => key)).toEqual(['POST /api/server/web-stack/apply'])
  // The unsaved edit of the other form is still there.
  await tabs.nth(1).click()
  await expect(timeout).toHaveValue('77')
  await context.close()
}

const browser = await chromium.launch()
try {
  for (const language of ['en', 'ar']) for (const width of [1440, 390]) {
    await headerSavesTheFormOnTheScreen(browser, language, width)
    await stackIsSavedByItsOwnButton(browser, language, width)
    console.log(`${language} ${width}: ok`)
  }
} finally {
  await browser.close()
}
