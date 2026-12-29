// The Apache status page reads by itself, keeps a finished request for a while and can be paused. Runs offline on
// the built interface.
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { headerAlertReplies } from './fixtures/header-alerts.mjs'

const root = resolve(import.meta.dirname, '../..')
const dist = resolve(root, 'apps/ui/dist')
process.env.PLAYWRIGHT_BROWSERS_PATH ??= resolve(root, '.tools/playwright-browsers')
const { chromium, expect } = await import('@playwright/test')
const origin = 'https://whm.invalid:2087'
const auth = { entryPoint: 'xwhm', surface: 'xwhm', mfaMode: 'disabled' }
const start = Date.parse('2026-12-19T00:00:00Z')

async function check(browser, language, width) {
  const texts = JSON.parse(readFileSync(resolve(root, `apps/ui/src/lib/locales/xwhmMonitoring/${language}.json`), 'utf8')).webStatus
  let reads = 0
  let served = ['long.test', 'short.test']
  let ended = []
  const link = `/vb/${'a'.repeat(120)}?t=7&p=8`
  const status = (now) => ({
    observedAt: new Date(now).toISOString(), state: 'partial', engine: 'apache', nginx: null,
    apache: {
      version: '2.4.66', uptimeSeconds: 300, requestsPerSecond: 1, bytesPerSecond: 1, idle: 2, busy: served.length,
      scoreboard: '_W_W', accesses: 52, bytes: 1900, activeRequests: served.length, truncated: false, ended,
      requests: served.map((virtualHost, slot) => ({
        slot, pid: 70 + slot, mode: 'W', elapsedMs: now - start + 1000,
        client: '192.0.2.1', virtualHost, request: 'GET /…',
      })),
    },
  })
  const replies = {
    ...headerAlertReplies,
    '/api/auth/context': {
      ...auth, defaultLocale: language, externalProviders: [], offlineMode: false,
      branding: { productName: 'xWHM', defaultTheme: 'light', defaultDensity: 'comfortable' },
    },
    '/api/auth/me': {
      ...auth, home: '/whm', principal: { kind: 'root', id: 'demo', accountId: 'demo', username: 'demo', login: 'demo' },
      mailbox: null, personalPreferences: { locale: language }, adminPreferences: { language, theme: 'light', density: 'comfortable' },
    },
    '/api/auth/ui-preferences': { state: 'saved', uiTheme: 'tools-grid', stylesheet: null, revision: 'offline' },
    '/api/account/plugins': { items: [] },
    '/api/admin/favorites': { routes: [] },
  }
  const context = await browser.newContext({ offline: true, serviceWorkers: 'block', viewport: { width, height: 900 } })
  try {
    // An open socket that never tells anything: only the page's own interval reads again.
    await context.routeWebSocket('**/*', () => {})
    const page = await context.newPage()
    await page.clock.install({ time: start })
    await context.route('**/*', async (route) => {
      const url = new URL(route.request().url())
      if (route.request().method() !== 'GET' || url.origin !== origin) return route.abort()
      if (url.pathname === '/api/server/services/web-status') {
        reads += 1
        return route.fulfill({ json: status(await page.evaluate(() => Date.now())) })
      }
      if (Object.hasOwn(replies, url.pathname)) return route.fulfill({ json: replies[url.pathname] })
      if (url.pathname.startsWith('/api/')) return route.abort()
      if (/^\/(assets|fonts)\//.test(url.pathname)) return route.fulfill({ path: resolve(dist, url.pathname.slice(1)) })
      return route.fulfill({ path: resolve(dist, 'index.html') })
    })
    await page.goto(`${origin}/whm/services/web-status`)
    const row = host => page.getByRole('row').filter({ hasText: host })
    const next = async () => {
      const before = reads
      await page.clock.runFor(2_000)
      await expect.poll(() => reads).toBe(before + 1)
    }
    await expect(row('short.test')).toContainText(texts.modes.writing)
    await page.clock.pauseAt(new Date(await page.evaluate(() => Date.now()) + 100))

    // The server goes on answering a request that ended for a while; the page still lets it go in time.
    served = ['long.test']
    ended = [{ id: 7, elapsedMs: 12, client: '192.0.2.2', virtualHost: 'short.test', request: `GET ${link}` }]
    await next()
    await expect(row('short.test')).toContainText(texts.ended)
    await expect(row('short.test')).toContainText(link)
    await expect(row('long.test')).toContainText(texts.modes.writing)
    await next()
    await expect(row('short.test')).toContainText(texts.ended)
    await next()
    await expect(row('short.test')).toHaveCount(0)
    await expect(row('long.test')).toContainText(texts.modes.writing)
    assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), `${language} ${width}: no sideways scroll`)

    const refresh = page.getByRole('switch', { name: texts.autoRefresh })
    await expect(refresh).toBeChecked()
    await refresh.click()
    const paused = reads
    served = []
    ended = [{ id: 9, elapsedMs: 9000, client: '192.0.2.1', virtualHost: 'long.test', request: 'GET /' }]
    await page.clock.runFor(20_000)
    assert.equal(reads, paused, `${language} ${width}: a paused page must not read`)
    await expect(row('long.test')).toContainText(texts.modes.writing)
    await refresh.click()
    await expect.poll(() => reads).toBe(paused + 1)
    await expect(row('long.test')).toContainText(texts.ended)
    console.log(language, width, 'ok')
  } finally {
    await context.close()
  }
}

const browser = await chromium.launch()
try {
  await Promise.all([check(browser, 'en', 1280), check(browser, 'ar', 390)])
} finally {
  await browser.close()
}
