// Only synthetic inventories and the two expected sync requests are served offline. An archive under review then goes
// through the steps with the other ways in, the sign-in to a cPanel account and SSH, left empty or wrong.
import assert from 'node:assert/strict'
import { resolve } from 'node:path'
import { headerAlertReplies } from './fixtures/header-alerts.mjs'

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
  const imports = ['pendingmail', 'retrymail'].map((targetUsername, index) => ({
    id: `00000000-0000-4000-8000-00000000000${index}`, filename: `cpmove-${targetUsername}.tar.gz`,
    origin: 'ssh', sourceFetchedAt: 1797760000, targetUsername, state: 'imported', revision: `review-${index}`, conflicts: [], unmapped: [],
    syncReviewRequired: index === 0, syncError: index === 0 ? 'Comparison failed' : 'Mailbox quota',
  }))
  const syncs = []
  const responses = {
    ...headerAlertReplies,
    '/api/auth/context': {
      ...auth, defaultLocale: language, externalProviders: [], offlineMode: false,
      branding: { productName: 'xWHM', defaultTheme: 'light', defaultDensity: 'comfortable' },
    },
    '/api/auth/me': {
      ...auth, home: '/whm', principal: { kind: 'root', id: 'demo', username: 'demo', login: 'demo' },
      adminPreferences: { language, theme: 'light', density: 'comfortable' },
    },
    '/api/auth/ui-preferences': { state: 'default', uiTheme: 'tools-grid', stylesheet: null, revision: 'offline' },
    '/api/jobs': { jobs: [] },
    '/api/plans': { plans: [{ id: 'starter', name: 'Starter' }] },
    '/api/transfers/credentials': { revision: 'offline', credentials: [] },
    '/api/transfers/cpanel-imports/inbox': { folder: '/var/lib/xpanel/server/transfers/inbox', files: [] },
    '/api/transfers/sessions': {
      sessions: [], cpanelImports: imports,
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
      const archive = imports.find(item => path === `/api/transfers/cpanel-imports/${item.id}`)
      if (url.origin === origin && request.method() === 'PATCH' && archive && archive.state === 'imported') {
        syncs.push({ id: archive.id, body: request.postDataJSON() })
        archive.state = 'syncing'
        return route.fulfill({ status: 202, json: { cpanelImport: archive } })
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

    const review = button(ar ? 'مراجعة قبل إعادة المحاولة' : 'Review before retry')
    const retry = button(ar ? 'إعادة المزامنة' : 'Retry sync')
    const dialog = page.getByRole('dialog')
    await review.click()
    await expect(dialog).toContainText(ar ? 'تتكرر الرسائل' : 'duplicate messages')
    await expect(dialog).toContainText(imports[0].targetUsername)
    await expect(dialog.getByRole('textbox')).toHaveCount(0)
    await page.keyboard.press('Escape')
    await expect(dialog).toHaveCount(0)
    assert.deepEqual(syncs, [])
    await review.click()
    await retry.click()
    await expect(dialog).toHaveCount(0)
    await expect(review).toHaveCount(0)
    const normal = button(ar ? 'مزامنة التغييرات' : 'Sync changes')
    await normal.click()
    await expect(normal).toHaveCount(0)
    assert.deepEqual(syncs, [
      { id: imports[0].id, body: { expectedRevision: 'review-0', action: 'sync', reviewedPartial: true } },
      { id: imports[1].id, body: { expectedRevision: 'review-1', action: 'sync' } },
    ])

    imports.unshift({ ...imports[0], id: '00000000-0000-4000-8000-000000000009', filename: 'cpmove-reviewed.tar.gz', origin: 'upload',
      sourceFetchedAt: null, state: 'review', revision: 'review-9', syncReviewRequired: false, syncError: null })
    await page.reload()
    const address = page.getByLabel(ar ? 'عنوان خادم cPanel' : 'cPanel server address')
    const missing = page.getByText(ar ? 'هذا الحقل مطلوب.' : 'This field is required.', { exact: true })
    await address.focus()
    await page.keyboard.press('Tab')
    await expect(missing).toHaveCount(1)
    await expect(button(ar ? 'قراءة الحساب' : 'Read account')).toBeDisabled()
    await port.fill('0')
    await expect(port).toHaveAttribute('aria-invalid', 'true')
    const next = button(ar ? 'التالي' : 'Next')
    const step = name => page.getByRole('heading', { name, exact: true })
    await next.click()
    await expect(step(ar ? 'المراجعة وتعيين الخطة' : 'Review & map plan')).toBeVisible()
    await expect(missing).toHaveCount(0)
    await next.click()
    await expect(step(ar ? 'تنفيذ الاستيراد' : 'Execute import')).toBeVisible()
    await expect(page.getByRole('main')).toContainText('cpmove-reviewed.tar.gz')
    await expect(button(ar ? 'بدء الاستيراد' : 'Start import')).toBeEnabled()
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
