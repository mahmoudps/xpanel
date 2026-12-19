// Exercise the built shell with the current theme CSS, entirely offline.
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { injectTestScript } from '../browser/csp-violations.mjs'

const root = resolve(import.meta.dirname, '../..')
const dist = resolve(root, 'apps/ui/dist')
const axe = readFileSync(new URL(import.meta.resolve('axe-core/axe.min.js')), 'utf8')
process.env.PLAYWRIGHT_BROWSERS_PATH ??= resolve(root, '.tools/playwright-browsers')
const { chromium, expect } = await import('@playwright/test')

async function checkSkipLink(browser, surface, language, theme) {
  const mail = surface === 'xmail'
  const home = mail ? '/mail' : '/home'
  const origin = mail ? 'https://mail.invalid:2096' : 'https://panel.invalid:2083'
  const auth = { entryPoint: surface, surface, mfaMode: 'disabled' }
  const responses = {
    '/api/auth/context': {
      ...auth, defaultLocale: language, externalProviders: [], offlineMode: false,
      branding: { productName: mail ? 'xMail' : 'xPanel', defaultTheme: theme, defaultDensity: 'comfortable' },
    },
    '/api/auth/me': {
      ...auth, home, principal: { kind: 'user', id: 'demo', accountId: 'demo', username: 'demo', login: 'demo' },
      mailbox: mail ? 'demo@example.test' : null, personalPreferences: { locale: language },
      adminPreferences: { language, theme, density: 'comfortable' },
    },
    '/api/auth/ui-preferences': { state: 'default', uiTheme: 'tools-grid', stylesheet: null, revision: 'offline' },
    '/api/account/home': {
      account: { username: 'demo', primaryDomain: 'example.test', ipv4: '192.0.2.1', home: '/home/demo' },
      plan: { name: 'Example', caps: {}, resources: {} }, lastSignInAt: '2026-01-01T00:00:00Z',
      announcements: [], domains: [], serviceUsers: [], databases: [], usage: null,
    },
  }
  const context = await browser.newContext({ offline: true, serviceWorkers: 'block', colorScheme: theme })
  try {
    await context.routeWebSocket('**/*', () => {})
    await context.route('**/*', route => {
      const request = route.request()
      const url = new URL(request.url())
      const path = url.pathname
      if (request.method() !== 'GET' || url.origin !== origin) return route.abort()
      if (path === home) return route.fulfill({ path: resolve(dist, 'index.html') })
      if (/^\/(assets|fonts\/plex)\/[\w.-]+\.(js|css|woff2|svg|png)$/.test(path)) {
        return route.fulfill({ path: resolve(dist, path.slice(1)) })
      }
      if (Object.hasOwn(responses, path)) return route.fulfill({ json: responses[path] })
      return route.abort()
    })
    const page = await context.newPage()
    await page.goto(origin + home)
    await page.locator('.tg-rail__link[aria-current="page"]').waitFor({ state: 'attached', timeout: 5000 })
    await page.addStyleTag({ path: resolve(root, 'apps/ui/src/themes/tools-grid/tools-grid.css') })
    await page.evaluate(() => document.fonts.ready)
    await expect(page.locator('html')).toHaveAttribute('dir', language === 'ar' ? 'rtl' : 'ltr')
    await expect(page.locator('html')).toHaveAttribute('data-theme', theme)
    await injectTestScript(page, axe)
    await page.keyboard.press('Tab')
    await expect(page.locator('.tg-skip-link')).toBeFocused()
    for (const width of [320, 390, 959, 960, 1280, 1440]) {
      await page.setViewportSize({ width, height: width < 960 ? 844 : 900 })
      const clear = await page.evaluate(() => {
        const skip = document.activeElement.getBoundingClientRect()
        const header = document.querySelector('.tg-header').getBoundingClientRect()
        const nav = document.querySelector('.tg-nav')
        const rail = nav.getBoundingClientRect()
        return skip.width >= 24 && skip.height >= 24 && skip.top >= header.bottom && skip.bottom <= innerHeight
          && skip.left >= 0 && skip.right <= innerWidth
          && (getComputedStyle(nav).visibility === 'hidden' || skip.left >= rail.right || skip.right <= rail.left)
      })
      assert.ok(clear, `${surface} ${language} ${width}px: skip link must clear the header and navigation`)
      if (width === 1440) {
        const targets = await page.evaluate(async () => {
          const audit = await window.axe.run(document, { runOnly: { type: 'rule', values: ['target-size'] } })
          return audit.violations.flatMap(v => v.nodes.map(n => n.target))
        })
        assert.deepEqual(targets, [])
      }
    }
    await page.keyboard.press('Enter')
    await expect(page.locator('#main-content')).toBeFocused()
    console.log(`${surface} ${language} ${theme} skip link passed`)
  } finally {
    await context.close()
  }
}

const browser = await chromium.launch({ headless: true, executablePath: chromium.executablePath() })
try {
  for (const surface of ['xpanel', 'xmail']) {
    for (const language of ['en', 'ar']) {
      for (const theme of ['light', 'dark']) await checkSkipLink(browser, surface, language, theme)
    }
  }
} finally {
  await browser.close()
}
