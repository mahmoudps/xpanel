// Exercise the complete reversible flow with a synthetic account and no server.
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { injectTestScript } from '../browser/csp-violations.mjs'

const root = resolve(import.meta.dirname, '../..')
const dist = resolve(root, 'apps/ui/dist')
const origin = 'https://xwhm.invalid:2087'
const home = '/whm/accounts'
const trash = '/api/server/account-trash'
const axe = readFileSync(new URL(import.meta.resolve('axe-core/axe.min.js')), 'utf8')
process.env.PLAYWRIGHT_BROWSERS_PATH ??= resolve(root, '.tools/playwright-browsers')
const { chromium, expect } = await import('@playwright/test')

async function check(browser, language, theme, width) {
  const ar = language === 'ar'
  const context = await browser.newContext({
    offline: true, serviceWorkers: 'block', colorScheme: theme, viewport: { width, height: 900 },
  })
  const auth = { surface: 'xwhm', entryPoint: 'xwhm', mfaMode: 'disabled' }
  const account = {
    username: 'testacct', id: '00000000-0000-4000-8000-000000000001', status: 'active', uid: 21004,
    primaryDomain: 'example.test', ipv4: '192.0.2.3', createdAt: '2026-01-01T10:00:00Z', planId: 'demo',
  }
  const responses = {
    '/api/auth/context': {
      ...auth, defaultLocale: language, externalProviders: [], offlineMode: false,
      branding: { productName: 'xWHM', defaultTheme: theme, defaultDensity: 'comfortable' },
    },
    '/api/auth/me': {
      ...auth, home: '/whm', principal: { kind: 'root', id: 'demo', username: 'demo', login: 'demo' },
      adminPreferences: { language, theme, density: 'comfortable' },
    },
    '/api/auth/ui-preferences': { state: 'default', uiTheme: 'tools-grid', stylesheet: null, revision: 'offline' },
    '/api/plans': { plans: [] },
    '/api/resellers': { resellers: [] },
  }
  const unexpected = []
  let revision = 2
  let held = false
  try {
    await context.routeWebSocket('**/*', () => {})
    await context.route('**/*', async route => {
      const request = route.request()
      const url = new URL(request.url())
      const path = url.pathname
      if (url.origin === origin && request.method() === 'GET') {
        if (path === home) return route.fulfill({ path: resolve(dist, 'index.html') })
        if (/^\/(assets|fonts\/plex)\/[\w.-]+\.(js|css|woff2|svg|png)$/.test(path)) {
          return route.fulfill({ path: resolve(dist, path.slice(1)) })
        }
        if (Object.hasOwn(responses, path)) return route.fulfill({ json: responses[path] })
        if (path === '/api/accounts') return route.fulfill({ json: { accounts: held ? [] : [account], revision } })
        if (path === trash) return route.fulfill({ json: { accounts: held
          ? [{ ...account, movedAt: '2026-01-02T00:00:00Z', wasSuspended: false }] : [], revision } })
      }
      if (url.origin === origin && request.method() === 'POST' && path === trash) {
        assert.deepEqual(request.postDataJSON(), {
          action: held ? 'restore' : 'trash', accountId: account.id, confirmUsername: account.username,
          expectedRevision: revision,
        })
        revision++
        held = !held
        return route.fulfill({ json: { trashed: held, reconcile: 'applied' } })
      }
      unexpected.push(request.method() + ' ' + path)
      return route.abort()
    })
    const page = await context.newPage()
    page.setDefaultTimeout(5000)
    page.on('pageerror', e => unexpected.push(e.message))
    await page.goto(origin + home)
    const main = page.getByRole('main')
    await expect(main.getByText(account.username, { exact: true })).toBeVisible()
    await page.evaluate(() => document.fonts.ready)
    const height = await page.evaluate(() => document.body.scrollHeight)
    console.log(language, theme, width, 'body', height)
    if (process.argv.includes('--measure')) return
    const button = (parent, name) => parent.getByRole('button', { name, exact: true })
    const move = ar ? 'نقل إلى السلة' : 'Move to trash'
    const restore = ar ? 'استعادة' : 'Restore'
    const dialog = page.getByRole('dialog').last()
    const typed = async name => {
      const input = dialog.getByRole('textbox')
      await input.fill('different')
      await expect(button(dialog, name)).toBeDisabled()
      await input.fill(account.username)
      await button(dialog, name).press('Enter')
    }
    await main.locator('tbody button[aria-haspopup=menu]').first().click()
    await page.getByRole('menuitem', { name: move }).click()
    await typed(move)
    await expect(main.getByText(account.username, { exact: true })).toHaveCount(0)
    await button(main, ar ? 'سلة الحسابات' : 'Account trash').click()
    await expect(button(dialog, restore)).toBeVisible()
    await injectTestScript(page, axe)
    const issues = await page.evaluate(async () => {
      const { violations } = await window.axe.run(document, { runOnly: ['wcag2a', 'wcag2aa', 'wcag21aa', 'wcag22aa'] })
      return violations.map(v => v.id)
    })
    assert.deepEqual(issues, [])
    assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth))
    await button(dialog, restore).click()
    await typed(restore)
    await expect(dialog.getByText(ar ? 'سلة الحسابات فارغة' : 'Account trash is empty')).toBeVisible()
    await page.keyboard.press('Escape')
    await expect(main.getByText(account.username, { exact: true })).toBeVisible()
    assert.equal(revision, 4)
    assert.equal(held, false)
    assert.deepEqual(unexpected, [])
  } finally {
    await context.close()
  }
}

const browser = await chromium.launch()
try {
  for (const language of ['ar', 'en']) for (const theme of ['light', 'dark']) {
    for (const width of [320, 390, 1280]) await check(browser, language, theme, width)
  }
} finally {
  await browser.close()
}
