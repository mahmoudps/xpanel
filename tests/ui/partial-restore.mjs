// Exercise the partial restore of a backup with more entries than one table page, with a synthetic account and no server.
import assert from 'node:assert/strict'
import { resolve } from 'node:path'

const root = resolve(import.meta.dirname, '../..')
const dist = resolve(root, 'apps/ui/dist')
const origin = 'https://xpanel.invalid:2083'
const home = '/files/backup'
const restoration = '/api/account/file-restoration'
const shots = process.argv.find(arg => arg.startsWith('--shots='))?.slice(8)
process.env.PLAYWRIGHT_BROWSERS_PATH ??= resolve(root, '.tools/playwright-browsers')
const { chromium, expect } = await import('@playwright/test')

const file = 'backup-demo-20260101T100000Z.tar.gz'
const entries = Array.from({ length: 30 }, (_, index) => ({ path: `page-${String(index + 1).padStart(2, '0')}.html`, bytes: 1024 }))

async function check(browser, language, width) {
  const ar = language === 'ar'
  const text = (en, arabic) => (ar ? arabic : en)
  const context = await browser.newContext({ offline: true, serviceWorkers: 'block', viewport: { width, height: 900 } })
  const auth = { surface: 'xpanel', entryPoint: 'xpanel', mfaMode: 'disabled' }
  const responses = {
    '/api/auth/context': {
      ...auth, defaultLocale: language, externalProviders: [], offlineMode: false,
      branding: { productName: 'xPanel', defaultTheme: 'light', defaultDensity: 'comfortable' },
    },
    '/api/auth/me': {
      ...auth, home: '/home', disabledFeatures: [],
      principal: { kind: 'user', id: 'demo', accountId: 'demo', username: 'demo', login: 'demo' },
      preferences: { language, theme: 'light', density: 'comfortable' },
    },
    '/api/auth/ui-preferences': { state: 'default', uiTheme: 'tools-grid', stylesheet: null, revision: 'offline' },
    '/api/jobs': { jobs: [] },
    [restoration]: { archives: [{ file, bytes: 4096, createdAt: '2026-01-01T10:00:00Z', integrity: 'unverified', reason: null }] },
  }
  const previews = []
  const unexpected = []
  try {
    await context.routeWebSocket('**/*', () => {})
    await context.route('**/*', async route => {
      const request = route.request()
      const url = new URL(request.url())
      const path = url.pathname
      if (url.origin === origin && request.method() === 'GET') {
        if (path === home) return route.fulfill({ path: resolve(dist, 'index.html') })
        if (/^\/((assets|fonts\/plex)\/[\w.-]+\.(js|css|woff2|svg|png)|start\.js)$/.test(path)) {
          return route.fulfill({ path: resolve(dist, path.slice(1)) })
        }
        if (Object.hasOwn(responses, path)) return route.fulfill({ json: responses[path] })
        if (path.startsWith('/api/')) {
          return route.fulfill({ status: 403, contentType: 'application/problem+json', json: { code: 'FORBIDDEN', status: 403, message: 'not part of this check' } })
        }
      }
      if (url.origin === origin && request.method() === 'POST' && path === `${restoration}/browse`) {
        return route.fulfill({ json: { archive: { file, integrity: 'verified', reason: null, bytes: 4096, sha256: null }, folder: '', entries } })
      }
      if (url.origin === origin && request.method() === 'POST' && path === `${restoration}/preview`) {
        const body = request.postDataJSON()
        previews.push(body)
        return route.fulfill({ json: {
          rows: entries.map((entry, i) => ({
            ...entry, destination: `xpanel-restored/${entry.path}`,
            ...(i === 1 ? { action: 'refuse', reason: 'mail-preserved', exists: 'unchecked' } : { action: 'restore', reason: null, exists: 'no' }),
          })),
          counts: { restore: entries.length - 1, present: 0, refused: 1 },
          quota: { limitMb: 'unlimited', plannedBytes: 1024, fits: true }, writer: 'available', revision: 'r1',
        } })
      }
      unexpected.push(request.method() + ' ' + path)
      return route.abort()
    })
    const page = await context.newPage()
    page.setDefaultTimeout(8000)
    page.on('pageerror', error => unexpected.push(error.message))
    await page.goto(origin + home)
    const main = page.getByRole('main')
    const button = name => main.getByRole('button', { name, exact: true })
    const nextPage = main.getByRole('button', { name: text('Next page', 'الصفحة التالية') })
    const previousPage = main.getByRole('button', { name: text('Previous page', 'الصفحة السابقة') })
    await button(text('Open archive', 'فتح الأرشيف')).click()
    await expect(main.getByText(text('Opened', 'مفتوح'), { exact: true })).toBeVisible()
    await button(text('Next', 'التالي')).click()

    // The folder's first page ends at entry 25; the entries after it are on the next one and can be chosen.
    const last = main.getByRole('checkbox', { name: 'page-26.html', exact: true })
    await main.getByRole('checkbox', { name: 'page-01.html', exact: true }).check()
    await expect(last).toHaveCount(0)
    await nextPage.click()
    await last.check()
    if (shots) await page.screenshot({ path: `${shots}/restore-${language}-${width}-files.png`, fullPage: true })
    await previousPage.click()
    await expect(main.getByRole('checkbox', { name: 'page-01.html', exact: true })).toBeChecked()
    await button(text('Next', 'التالي')).click()

    // The plan names every file, and says in words why one is refused.
    await button(text('Compute restore preview', 'حساب معاينة الاستعادة')).click()
    await expect(main.getByText('xpanel-restored/page-01.html', { exact: true })).toBeVisible()
    await expect(main.getByText(text('Mail is kept', 'البريد باقٍ كما هو'), { exact: true })).toBeVisible()
    await expect(main.getByText(text('Extract into a new xpanel-restored folder (safest)', 'استخراج إلى مجلد جديد xpanel-restored (الأكثر أماناً)'), { exact: true })).toBeVisible()
    await nextPage.click()
    await expect(main.getByText('xpanel-restored/page-30.html', { exact: true })).toBeVisible()
    if (shots) await page.screenshot({ path: `${shots}/restore-${language}-${width}-plan.png`, fullPage: true })
    assert.deepEqual(previews, [{ file, paths: ['page-01.html', 'page-26.html'], destination: 'new-folder' }])
    assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth))
    assert.deepEqual(unexpected, [])
    console.log(language, width, 'ok')
  } finally {
    await context.close()
  }
}

const browser = await chromium.launch()
try {
  for (const language of ['ar', 'en']) for (const width of [390, 1280]) await check(browser, language, width)
} finally {
  await browser.close()
}
