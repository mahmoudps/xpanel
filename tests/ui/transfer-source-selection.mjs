// Only account inventories are served. A scan, archive fetch or other write fails this offline check.
import assert from 'node:assert/strict'
import { resolve } from 'node:path'

const root = resolve(import.meta.dirname, '../..')
const dist = resolve(root, 'apps/ui/dist')
const origin = 'https://whm.invalid:2087'
const home = '/whm/transfers'
const ssh = '/api/transfers/cpanel-imports/ssh'
process.env.PLAYWRIGHT_BROWSERS_PATH ??= resolve(root, '.tools/playwright-browsers')
const { chromium, expect } = await import('@playwright/test')

async function checkSelection(browser, language) {
  const context = await browser.newContext({ offline: true, serviceWorkers: 'block' })
  const auth = { surface: 'xwhm', entryPoint: 'xwhm', mfaMode: 'disabled' }
  const responses = {
    '/api/auth/context': {
      ...auth, defaultLocale: language, externalProviders: [], offlineMode: false,
      branding: { productName: 'xWHM', defaultTheme: 'light', defaultDensity: 'comfortable' },
    },
    '/api/auth/me': {
      ...auth, home: '/whm', principal: { kind: 'root', id: 'demo', username: 'demo', login: 'demo' },
      adminPreferences: { language, theme: 'light', density: 'comfortable' },
    },
    '/api/auth/ui-preferences': { state: 'default', uiTheme: 'tools-grid', stylesheet: null, revision: 'offline' },
    '/api/plans': { plans: [] },
    '/api/transfers/credentials': { revision: 'offline', credentials: [] },
    '/api/transfers/sessions': {
      sessions: [], cpanelImports: [],
      capabilities: { discover: false, execute: false, live: false, cpanelImport: true, cpanelUploadMaxBytes: 1024 },
    },
  }
  const unexpected = []
  const requests = []
  let pending = null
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
      }
      if (url.origin === origin && request.method() === 'POST' && path === `${ssh}/accounts` && !pending) {
        const body = request.postDataJSON()
        requests.push(body)
        pending = Promise.withResolvers()
        await pending.promise
        pending = null
        return route.fulfill({ json: {
          source: { panel: 'cpanel', os: 'Linux', freeBytes: 2 ** 32, stagingFreeBytes: 2 ** 32,
            importLimit: 2 ** 30, tools: ['pkgacct'], databasesRead: false },
          accounts: [{ user: 'sharedacct', domain: body.host, plan: 'demo', diskBytes: 1024, suspended: false }],
        } })
      }
      unexpected.push(path === ssh ? 'unexpected scan or fetch' : 'unexpected request')
      return route.abort()
    })

    const page = await context.newPage()
    page.setDefaultTimeout(5000)
    page.on('pageerror', error => unexpected.push(error.name))
    await page.goto(origin + home)
    const ar = language === 'ar'
    const host = page.getByLabel(ar ? 'المضيف البعيد' : 'Remote host', { exact: true })
    const port = page.getByLabel(ar ? 'منفذ SSH' : 'SSH port', { exact: true })
    const fingerprint = page.getByLabel(ar ? 'بصمة مفتاح المضيف' : 'Host key fingerprint', { exact: true })
    const target = page.getByLabel(ar ? 'اسم المستخدم المستهدف (اختياري)' : 'Destination username (optional override)', { exact: true })
    const button = name => page.getByRole('button', { name, exact: true })
    const scan = button(ar ? 'فحص مفاتيح المضيف' : 'Scan host keys')
    const list = button(ar ? 'فحص المصدر' : 'Inspect source')
    const bulk = button(ar ? 'مراجعة خطة النقل' : 'Review transfer plan')
    const checkbox = page.getByRole('checkbox', { name: /sharedacct/ })
    const sourceA = 'source-a.invalid'
    const sourceB = 'source-b.invalid'
    const pinA = 'SHA256:' + 'A'.repeat(43)
    const pinB = 'SHA256:' + 'B'.repeat(43)
    const pinC = 'SHA256:' + 'C'.repeat(43)

    async function listAndSelect(expectedHost, expectedPort, expectedPin, checkBusy = false) {
      await expect(list).toBeEnabled()
      await list.click()
      await expect.poll(() => Boolean(pending)).toBe(true)
      try {
        assert.deepEqual(requests.at(-1), { host: expectedHost, port: expectedPort, hostKeyFingerprint: expectedPin })
        if (checkBusy) {
          for (const control of [host, port, fingerprint, target, scan, list]) {
            await expect(control).toHaveJSProperty('disabled', true)
          }
          await expectReset()
        }
      } finally {
        pending.resolve()
      }
      await expect(list).toBeEnabled()
      await expect(checkbox).toBeVisible()
      await expect(page.getByRole('row').filter({ has: checkbox })).toContainText(expectedHost)
      await expect(checkbox).not.toBeChecked()
      await expect(bulk).toHaveCount(0)
      await checkbox.check()
      await expect(bulk).toBeEnabled()
    }

    async function expectReset() {
      await expect(checkbox).toHaveCount(0)
      await expect(bulk).toHaveCount(0)
    }

    await host.fill(sourceA)
    await expect(page.locator('html')).toHaveAttribute('dir', ar ? 'rtl' : 'ltr')
    await fingerprint.fill(pinA)
    await listAndSelect(sourceA, 22, pinA)
    await host.fill(sourceB)
    await expectReset()
    await expect(fingerprint).toHaveValue('')
    await expect(list).toBeDisabled()
    await fingerprint.fill(pinB)
    await listAndSelect(sourceB, 22, pinB)
    await port.fill('2222')
    await expectReset()
    await expect(fingerprint).toHaveValue('')
    await expect(list).toBeDisabled()
    await fingerprint.fill(pinB)
    await listAndSelect(sourceB, 2222, pinB)
    await fingerprint.fill(pinC)
    await expectReset()
    await listAndSelect(sourceB, 2222, pinC)
    await listAndSelect(sourceB, 2222, pinC, true)
    for (const invalid of ['0', '65536', '22.5', '']) {
      await port.fill(invalid)
      await expectReset()
      await expect(port).toHaveAttribute('aria-invalid', 'true')
      await fingerprint.fill(pinC)
      await expect(scan).toHaveJSProperty('disabled', true)
      await expect(list).toHaveJSProperty('disabled', true)
    }
    assert.equal(requests.length, 5)
    assert.deepEqual(unexpected, [])
    console.log(`Transfer source selection passed (${language})`)
  } finally {
    pending?.resolve()
    await context.close()
  }
}

const browser = await chromium.launch({ headless: true, executablePath: chromium.executablePath() })
try {
  const failures = []
  for (const language of ['en', 'ar']) {
    try {
      await checkSelection(browser, language)
    } catch (error) {
      failures.push(new Error(`Transfer source selection failed (${language})`, { cause: error }))
    }
  }
  if (failures.length) throw new AggregateError(failures)
} finally {
  await browser.close()
}
