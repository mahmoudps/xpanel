// Use the existing SPA build. Pass --preview for an interactive, offline simulation.
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { injectTestScript } from '../browser/csp-violations.mjs'
import fixture from './fixtures/ops-assistant.json' with { type: 'json' }

const root = resolve(import.meta.dirname, '../..')
const dist = resolve(root, 'apps/ui/dist')
const origin = 'https://xwhm.invalid:2087'
const routePath = '/whm/monitoring/health/ops-assistant'
const api = '/api/server/ops-assistant'
const preview = process.argv.includes('--preview')
const axe = readFileSync(new URL(import.meta.resolve('axe-core/axe.min.js')), 'utf8')
process.env.PLAYWRIGHT_BROWSERS_PATH ??= resolve(root, '.tools/playwright-browsers')
const { chromium, expect } = await import('@playwright/test')

async function openDemo(browser, { language = 'en', theme = 'light', kind = 'root', enabled = true }) {
  const context = await browser.newContext({
    offline: true, serviceWorkers: 'block', colorScheme: theme, viewport: { width: 1280, height: 900 },
  })
  const auth = { surface: 'xwhm', entryPoint: 'xwhm', mfaMode: 'disabled' }
  const responses = {
    '/api/auth/context': {
      ...auth, defaultLocale: language, externalProviders: [], offlineMode: false,
      branding: { productName: 'xWHM', defaultTheme: theme, defaultDensity: 'comfortable' },
    },
    '/api/auth/me': {
      ...auth, principal: { kind, id: kind, username: kind, login: kind }, opsAssistant: enabled,
      home: '/whm', csrfToken: null, adminPreferences: { language, theme, density: 'comfortable' },
    },
    '/api/auth/ui-preferences': {
      state: 'default', uiTheme: 'tools-grid', stylesheet: null, revision: 'offline',
      choices: [{ id: 'tools-grid' }, { id: 'standard' }],
    },
    [api]: preview ? fixture : { ...fixture, explanation: '<em data-demo>Plain text</em>' },
  }
  const unexpected = []
  let reads = 0
  await context.routeWebSocket('**/*', () => {}) // A local peer with no upstream.
  await context.route('**/*', route => {
    const request = route.request()
    const url = new URL(request.url())
    const path = url.pathname
    if (url.origin === origin && request.method() === 'GET') {
      if (path === routePath) return route.fulfill({ path: resolve(dist, 'index.html') })
      if (/^\/(assets|fonts\/plex)\/[\w.-]+\.(js|css|woff2|svg|png)$/.test(path)) {
        return route.fulfill({ path: resolve(dist, path.slice(1)) })
      }
      if (path === api) reads++
      if (Object.hasOwn(responses, path)) return route.fulfill({ json: responses[path] })
    }
    unexpected.push(request.method() + ' ' + path)
    return route.abort()
  })
  const page = await context.newPage()
  page.on('pageerror', error => unexpected.push(error.message))
  await page.goto(origin + routePath)
  const main = page.getByRole('main')
  if (!enabled || kind !== 'root') {
    await expect(main.getByText('404', { exact: true })).toBeVisible()
    assert.equal(reads, 0)
    await expect(main.getByText('xPanel Ops Assistant')).toHaveCount(0)
  } else {
    await expect(main.locator('h1')).toHaveText('xPanel Ops Assistant')
    await expect(main.getByText(language === 'ar' ? /محاكاة/ : /simulation/i).first()).toBeVisible()
    await expect(main).toContainText(responses[api].explanation)
    await expect(main.locator('[data-demo]')).toHaveCount(0)
    assert.ok(reads > 0)
    if (preview) await page.waitForEvent('close', { timeout: 0 })
    else await checkLayout(page, language, theme)
  }
  if (!preview) assert.deepEqual(unexpected, [])
  await context.close()
}

async function checkLayout(page, language, theme) {
  const html = page.locator('html')
  await expect(html).toHaveAttribute('lang', language)
  await expect(html).toHaveAttribute('dir', language === 'ar' ? 'rtl' : 'ltr')
  await expect(html).toHaveAttribute('data-theme', theme)
  await injectTestScript(page, axe)
  for (const width of [320, 390, 1280]) {
    await page.setViewportSize({ width, height: 900 })
    const { overflow, height, searchHeight, violations } = await page.evaluate(async () => {
      await document.fonts.ready
      const { violations } = await window.axe.run(document, {
        runOnly: { type: 'tag', values: ['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa', 'wcag22aa'] },
      })
      return {
        searchHeight: document.querySelector('.tg-header__search').getBoundingClientRect().height,
        overflow: [document.documentElement, document.querySelector('main')].some(el => el.scrollWidth > el.clientWidth),
        height: document.body.scrollHeight,
        violations: violations.map(v => [v.id, v.nodes.map(n => n.target)]),
      }
    })
    const mode = `${language} ${theme} ${width}px`
    if (width <= 390) assert.ok(searchHeight >= 44, mode)
    assert.equal(overflow, false, mode)
    assert.deepEqual(violations, [], mode)
    console.log(`${mode} passed, body height ${height}px`)
  }
}

// Opt-in local integration uses the disposable Rust fixture, never a supplied host.
async function reviewAndRun(browser) {
  const { createBrowserFixture } = await import('../browser/fixture.mjs')
  process.env.XPANEL_OPS_ASSISTANT = '1'
  process.env.XPANEL_OPS_ACTIONS = 'rebuild-index'
  const panel = await createBrowserFixture({ rootForcePasswordChange: false })
  const page = await browser.newPage()
  let step = 'sign in'
  try {
    page.setDefaultTimeout(15000)
    await page.goto(panel.whmBaseUrl + '/login?lang=en')
    await page.locator('#login-username').fill('root')
    await page.locator('#login-password').fill(panel.rootPassword)
    await page.locator('[data-login-form] button[type="submit"]').click()
    await page.waitForURL('**/whm**')
    step = 'open from Server health'
    await page.goto(panel.whmBaseUrl + '/whm/monitoring/health')
    await page.locator('a[href="' + routePath + '"]').click()
    await expect(page.locator('h1')).toHaveText('xPanel Ops Assistant')
    step = 'select the only grant'
    const main = page.getByRole('main')
    await main.getByRole('combobox').click()
    await page.getByRole('option', { name: 'rebuild-index' }).click()
    step = 'review before execution'
    await main.getByRole('button', { name: 'Review operation' }).click()
    const dialog = page.getByRole('dialog')
    const confirm = dialog.getByRole('button', { name: 'Confirm', exact: true })
    await expect(confirm).toBeDisabled()
    await dialog.getByRole('textbox').fill('rebuild-index')
    step = 'execute once'
    await confirm.click()
    await expect(main.getByText('Index rebuilt.')).toBeVisible()
    console.log('Rust fixture passed, interactive root rebuilt the disposable search index')
  } catch {
    throw new Error('Rust fixture failed during ' + step)
  } finally {
    await page.close()
    await panel.close()
  }
}

const browser = await chromium.launch({ headless: !preview, executablePath: chromium.executablePath() })
try {
  if (process.argv.includes('--rust')) {
    await reviewAndRun(browser)
  } else if (preview) {
    await openDemo(browser, {})
  } else {
    await openDemo(browser, { enabled: false })
    await openDemo(browser, { kind: 'reseller' })
    for (const language of ['en', 'ar']) {
      for (const theme of ['light', 'dark']) await openDemo(browser, { language, theme })
    }
  }
} finally {
  await browser.close()
}
