// Render only the account page, with the real hooks, tables and styles. No server or disk bundle.
import assert from 'node:assert/strict'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'
import tailwindcss from '@tailwindcss/vite'
import { build } from 'vite'

const root = fileURLToPath(new URL('../', import.meta.url))
const entry = join(root, 'src/mail-fixture.tsx')
process.env.PLAYWRIGHT_BROWSERS_PATH ??= join(root, '../../.tools/playwright-browsers')
const { chromium, expect } = await import('@playwright/test')
const fixture = `
  import { createRoot } from 'react-dom/client'
  import { BrowserRouter } from 'react-router'
  import { I18nProvider, loadCatalog, resolveInitialLocale } from './lib/i18n.tsx'
  import { ToastProvider } from './components/Toast.tsx'
  import { DeliverabilityPage } from './surfaces/xpanel/email/DeliverabilityPage.tsx'
  import './tokens/tokens.css'

  await loadCatalog(resolveInitialLocale())
  createRoot(document.querySelector('main')).render(<I18nProvider><ToastProvider><BrowserRouter>
    <DeliverabilityPage surface="xpanel" page={{ id: 'deliverability', name: 'Deliverability' }}
      section={{ id: 'email', name: 'Email' }} />
  </BrowserRouter></ToastProvider></I18nProvider>)
`
const [bundle] = await build({
  root, configFile: false, publicDir: false, logLevel: 'error', define: { 'process.env.NODE_ENV': '"production"' },
  plugins: [tailwindcss(), { name: 'mail-fixture', resolveId: id => id === entry ? id : null, load: id => id === entry ? fixture : null }],
  build: { write: false, lib: { entry, formats: ['es'] }, rolldownOptions: { output: { codeSplitting: false } } },
})
const script = bundle.output.find(asset => asset.type === 'chunk').code
const styles = bundle.output.find(asset => asset.fileName.endsWith('.css')).source
const origin = 'https://mail-test.invalid'
const accountPath = '/api/account/mailx/deliverability'
const names = ['pass.invalid', 'unknown.invalid', 'warning.invalid', 'missing.invalid', 'sender.sub.example.invalid']
const domains = names.map(domain => ({ domain, mailboxes: 1, zone: domain }))
const verdict = (state, cause, detail = '') => ({ state, cause, detail, fix: '/whm/dns' })
const pass = verdict('pass', 'ok')
const result = domain => {
  const item = { domain, spf: pass, dkim: pass, dmarc: pass, ptr: pass, mx: pass }
  if (domain === names[1]) item.spf = verdict('unknown', 'lookup_timeout')
  if (domain === names[2]) item.mx = verdict('warn', 'mx_elsewhere', 'mx.example.invalid')
  if (domain === names[4]) {
    item.dmarc = verdict('fail', 'dmarc_missing')
    item.ptr = verdict('warn', 'ptr_hostname_mismatch')
    item.dkim = verdict('fail', 'dkim_mismatch', 'sender._domainkey.' + domain)
  }
  return item
}
const zones = [{
  name: names[4], serial: 1, records: [
    { type: 'TXT', id: 'selector', name: 'sender._domainkey', content: 'v=DKIM1; p=example' },
    { type: 'TXT', id: 'other', name: 'sibling', content: 'v=spf1 include:sibling.invalid -all' },
  ],
}]
const browser = await chromium.launch({ executablePath: chromium.executablePath() })
try {
  const page = await browser.newPage({ offline: true, serviceWorkers: 'block' })
  const unexpected = []
  const checks = []
  const changes = []
  let denied = false
  let incomplete = false
  page.on('pageerror', err => unexpected.push(err.message))
  page.setDefaultTimeout(4500)
  await page.routeWebSocket('**/*', () => {})
  await page.route('**/*', route => {
    const req = route.request()
    const { pathname, origin: host } = new URL(req.url())
    if (host === origin && req.method() === 'GET') {
      if (pathname === '/') return route.fulfill({ contentType: 'text/html', body: '<!doctype html><title>DNS</title><main class="p-4"></main>' })
      if (/^\/fonts\/plex\/[\w.-]+\.woff2$/.test(pathname)) return route.fulfill({ path: join(root, 'public', pathname) })
      if (pathname === accountPath) return route.fulfill({ json: { domains, maxCheck: 2 } })
      if (pathname === '/api/dns/zones') return route.fulfill(denied ? { status: 403, json: {} } : { json: { zones } })
    }
    if (host === origin && req.method() === 'POST' && pathname === accountPath) {
      const body = req.postDataJSON()
      checks.push(body)
      const results = body.domains.filter(name => name !== names[3]).map(result)
      return route.fulfill({ json: {
        checkedAt: '2026-12-19T00:00:00Z', timedOut: body.domains.includes(names[1]), results,
      } })
    }
    if (host === origin && req.method() === 'POST' && pathname === '/api/dns/email-auth/batch') {
      const body = req.postDataJSON()
      changes.push(body)
      return route.fulfill({ json: {
        nativeApplied: true,
        provisioned: incomplete ? [] : body.domains.map(domain => ({ domain, spf: 'v=spf1 ~all', dkim: 'v=DKIM1; p=example', dmarc: 'v=DMARC1; p=quarantine' })),
      } })
    }
    unexpected.push(req.method() + ' ' + pathname)
    return route.abort()
  })
  async function load(language) {
    checks.length = changes.length = 0
    await page.goto(origin + '/?lang=' + language)
    await page.addStyleTag({ content: styles })
    await page.addScriptTag({ type: 'module', content: script })
    await page.addScriptTag({ path: fileURLToPath(import.meta.resolve('axe-core/axe.min.js')) })
    await page.locator('tbody tr').first().waitFor()
    await expect(page.locator('html')).toHaveAttribute('dir', language === 'ar' ? 'rtl' : 'ltr')
    await page.evaluate(async () => { await document.fonts.ready })
  }
  const button = name => page.getByRole('button', { name, exact: true })
  const rows = page.locator('tbody tr')
  const review = button('Review DNS changes')
  const apply = button('Apply DNS changes')
  for (const language of ['en', 'ar']) {
    await load(language)
    assert.deepEqual(checks, [])
    await button(language === 'ar' ? 'فحص كل النطاقات' : 'Check all domains').click()
    await expect(rows.first()).toContainText(names[4])
    assert.deepEqual(checks, [names.slice(0, 2), names.slice(2, 4), names.slice(4)].map(domains => ({ domains })))
    assert.deepEqual(changes, [])
    for (const theme of ['light', 'dark']) {
      await page.evaluate(value => document.documentElement.dataset.theme = value, theme)
      for (const width of [320, 390, 1280]) {
        await page.setViewportSize({ width, height: 844 })
        const report = await page.evaluate(async () => {
          await document.fonts.ready
          await Promise.allSettled(document.getAnimations().filter(a => a instanceof CSSTransition).map(a => a.finished))
          const { violations } = await window.axe.run(document.querySelector('main'), {
            runOnly: { type: 'tag', values: ['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa', 'wcag22aa'] },
          })
          const overflow = [document.documentElement, ...document.querySelectorAll('tbody td, .ds-table-wrap')]
            .filter(el => el.scrollWidth > el.clientWidth + 1).map(el => el.tagName)
          return { height: document.body.scrollHeight, overflow, violations: violations.map(v => v.id) }
        })
        console.log(language, theme, width, report)
        assert.deepEqual(report.overflow, [])
        assert.deepEqual(report.violations, [])
      }
    }
  }

  await load('en')
  await button('Check all domains').click()
  await expect(rows.first()).toContainText('DKIM')
  await expect(rows.locator('td[data-cell="metric"]').filter({ hasText: 'Incomplete' })).toHaveCount(2)
  await expect(rows.locator('td[data-cell="metric"]').filter({ hasText: 'Passed' })).toHaveCount(1)
  await page.getByRole('combobox', { name: 'Filter by result' }).click()
  await page.getByRole('option', { name: 'Needs review (2)' }).click()
  await expect(rows).toHaveCount(2)
  await rows.first().getByRole('checkbox').check()
  await button('Check selected').click()
  await expect(rows).toHaveCount(2)
  assert.deepEqual(checks.at(-1), { domains: [names[4]] })
  await page.setViewportSize({ width: 320, height: 640 })
  await button('Details ' + names[4]).click()
  const drawer = page.getByRole('dialog')
  await expect(drawer.getByText('sender._domainkey.' + names[4])).toHaveCount(2)
  await expect(drawer).not.toContainText('sibling.invalid')
  await expect(drawer.locator('a[href^="/whm/"]')).toHaveCount(0)
  assert.equal(await drawer.evaluate(el => el.scrollWidth > el.clientWidth), false)
  await drawer.getByRole('button', { name: 'Review DNS changes' }).click()
  await button('Cancel').click()
  assert.deepEqual(changes, [])
  await review.click()
  incomplete = true
  await apply.click()
  await expect(page.getByRole('alert')).toContainText('did not confirm every DNS change')
  assert.deepEqual(changes, [{ domains: [names[4]] }])

  incomplete = false
  await load('en')
  await button('Check domain ' + names[4]).click()
  await expect(rows.first()).toContainText('DKIM')
  await button('Details ' + names[4]).click()
  await review.click()
  await apply.click()
  // The confirmation closes once the saved zones were read again.
  await expect(drawer).toHaveCount(1)
  await expect(drawer).toContainText('DNS records saved')
  await expect(drawer).toContainText('Check this domain')
  assert.deepEqual(changes, [{ domains: [names[4]] }])
  await button('Check domain').click()
  await expect(drawer).toContainText('The published key differs')
  assert.equal(checks.length, 2)

  denied = true
  await load('en')
  await button('Check domain ' + names[4]).click()
  await expect(rows.first()).toContainText('DKIM')
  await button('Details ' + names[4]).click()
  await expect(drawer).toContainText('DNS management is unavailable')
  await expect(review).toHaveCount(0)
  assert.deepEqual(changes, [])
  assert.deepEqual(unexpected, [])
} finally {
  await browser.close()
}
