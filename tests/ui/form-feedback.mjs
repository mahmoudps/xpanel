// The shared form, toast and error-boundary behaviour of the built interface, on synthetic data offline:
// a page that cannot draw one tab keeps its shell and its other tabs, an invalid form is not sent, a refused
// one shows the message on its field, and a result replaces the older error without covering a button.
import assert from 'node:assert/strict'
import { resolve } from 'node:path'
import { headerAlertReplies } from './fixtures/header-alerts.mjs'

const root = resolve(import.meta.dirname, '../..')
const dist = resolve(root, 'apps/ui/dist')
const origin = 'https://whm.invalid:2087'
process.env.PLAYWRIGHT_BROWSERS_PATH ??= resolve(root, '.tools/playwright-browsers')
const { chromium, expect } = await import('@playwright/test')

const revision = 'a'.repeat(64)
const problem = (status, message, more = {}) => ({
  status, contentType: 'application/problem+json',
  body: JSON.stringify({ code: status === 409 ? 'CONFLICT' : 'VALIDATION', message, detail: message, ...more }),
})

async function open(browser, language, width) {
  const context = await browser.newContext({
    offline: true, serviceWorkers: 'block', viewport: { width, height: width < 600 ? 844 : 900 },
  })
  const auth = { surface: 'xwhm', entryPoint: 'xwhm', mfaMode: 'disabled' }
  const replies = {
    'GET /api/auth/context': {
      ...auth, defaultLocale: language, externalProviders: [], offlineMode: false,
      branding: { productName: 'xWHM', defaultTheme: 'light', defaultDensity: 'comfortable' },
    },
    'GET /api/auth/me': {
      ...auth, home: '/whm', principal: { kind: 'root', id: 'demo', username: 'demo', login: 'demo' },
      adminPreferences: { language, theme: 'light', density: 'comfortable' },
    },
    'GET /api/auth/ui-preferences': { state: 'default', uiTheme: 'tools-grid', stylesheet: null, revision: 'offline' },
    'GET /api/accounts': { accounts: [], revision: 1 },
    'GET /api/plans': { plans: [] },
    'GET /api/resellers': { resellers: [], resellerUsage: {} },
    'GET /api/server/announcements': { state: 'default', revision, announcements: [], choices: { plans: [], resellers: [] } },
    'GET /api/server/settings': { settings: { nameservers: ['ns1.example.test'], defaultTtl: 3600 } },
    'GET /api/server/services/dns': {
      kind: 'dns', observedAt: '2026-01-01T00:00:00.000Z', service: null, zoneDir: '/zones', directory: 'read', savedState: 'read',
      control: { state: 'reachable', version: null }, otherEntries: 0, truncated: false, zones: [],
    },
    'GET /api/server/mailx/relay': {
      section: 'relay', state: 'saved', revision, compositeRevision: revision, application: null,
      policy: { enabled: false, host: null, port: 587, username: null, passwordSet: false },
    },
  }
  for (const [path, value] of Object.entries(headerAlertReplies)) replies[`GET ${path}`] = value
  const sent = []
  await context.routeWebSocket('**/*', () => {})
  await context.route('**/*', async route => {
    const request = route.request()
    const url = new URL(request.url())
    if (url.origin !== origin) return route.abort()
    if (/^\/((assets|fonts\/plex)\/[\w.-]+|start\.js)$/.test(url.pathname)) return route.fulfill({ path: resolve(dist, url.pathname.slice(1)) })
    if (!url.pathname.startsWith('/api/')) return route.fulfill({ path: resolve(dist, 'index.html') })
    const key = `${request.method()} ${url.pathname}`
    if (request.method() !== 'GET') sent.push(key)
    const reply = replies[key]
    if (typeof reply === 'function') return route.fulfill(await reply(request))
    return reply ? route.fulfill({ json: reply }) : route.fulfill(problem(404, 'not served here'))
  })
  const page = await context.newPage()
  page.setDefaultTimeout(5000)
  return { context, page, replies, sent }
}

const TEXT = {
  en: {
    report: 'Nameserver report', zones: /PowerDNS/, retry: 'Retry', add: 'Add reseller', create: 'Create', username: /^Username/, password: /^Password/, login: /^Sign-in/, loginOwn: 'A separate login',
    required: 'This field is required.', close: 'Close', newNotice: 'Send announcement', save: 'Save', title: /^Title \(English\)/,
  },
  ar: {
    report: 'تقرير خوادم الأسماء', zones: /PowerDNS/, retry: 'إعادة المحاولة', add: 'إضافة موزع', create: 'إنشاء', username: /^اسم المستخدم/, password: /^كلمة المرور/, login: /^تسجيل الدخول/, loginOwn: 'اسم دخول مستقل',
    required: 'هذا الحقل مطلوب.', close: 'إغلاق', newNotice: 'إرسال إعلان', save: 'حفظ', title: /^العنوان \(بالإنجليزية\)/,
  },
}

const alerts = page => page.locator('[data-toast]')

/** No part of a toast lies over `button`. */
async function expectClear(page, button) {
  const boxes = await alerts(page).evaluateAll(items => items.map(item => item.getBoundingClientRect().toJSON()))
  const under = await button.evaluate(item => item.getBoundingClientRect().toJSON())
  assert.ok(boxes.length, 'a toast is shown')
  for (const box of boxes) {
    const over = box.left < under.right && box.right > under.left && box.top < under.bottom && box.bottom > under.top
    assert.ok(!over, `a toast covers the button: ${JSON.stringify({ box, under })}`)
  }
}

async function brokenTabKeepsThePage(browser, language, width) {
  const text = TEXT[language]
  const { context, page, replies } = await open(browser, language, width)
  // A reply the page cannot draw: the row has no name lists.
  const report = 'GET /api/server/dns/nameserver-report'
  replies[report] = { zones: [{ zone: 'one.example.test' }] }
  await page.goto(`${origin}/whm/services/dns`)
  await page.getByRole('tab', { name: text.report }).click()
  const retry = page.getByRole('tabpanel').getByRole('button', { name: text.retry, exact: true })
  await expect(retry).toBeVisible()
  await expect(page.locator('header').first()).toBeVisible()
  await page.getByRole('tab', { name: text.zones }).click()
  await expect(page.getByRole('tabpanel').getByRole('table')).toBeVisible()
  replies[report] = { zones: [{ zone: 'one.example.test', nameservers: ['ns1.example.test'], expected: ['ns1.example.test'], state: 'aligned' }] }
  await page.reload()
  await page.getByRole('tab', { name: text.report }).click()
  await expect(page.getByRole('tabpanel')).toContainText('one.example.test')
  await context.close()
}

async function formIsCheckedThenRefused(browser, language, width) {
  const text = TEXT[language]
  const { context, page, replies, sent } = await open(browser, language, width)
  await page.goto(`${origin}/whm/resellers`)
  await page.getByRole('button', { name: text.add, exact: true }).first().click()
  const dialog = page.getByRole('dialog')
  const create = dialog.getByRole('button', { name: text.create, exact: true })
  const username = dialog.getByLabel(text.username)
  await dialog.getByLabel(text.login).click()
  await page.getByRole('option', { name: text.loginOwn }).click()

  // Leaving a required field empty says so; pressing the button does too, sends nothing and moves to the field.
  await username.focus()
  await page.keyboard.press('Tab')
  await expect(dialog.getByText(text.required)).toHaveCount(1)
  await create.click()
  await expect(username).toBeFocused()
  await expect(username).toHaveAttribute('aria-invalid', 'true')
  await expect(dialog.getByText(text.required)).toHaveCount(2)
  assert.deepEqual(sent, [])

  // The server's field error shows on its field and goes when the value changes.
  await username.fill('newseller')
  await dialog.getByLabel(text.password).first().fill('Long-enough-1')
  await expect(dialog.getByText(text.required)).toHaveCount(0)
  replies['POST /api/resellers'] = () => problem(409, 'reseller "newseller" already exists', { fields: [{ field: 'username' }] })
  await create.click()
  await expect(dialog.getByRole('alert').filter({ hasText: 'already exists' })).toBeVisible()
  await expect(username).toBeFocused()
  await expect(alerts(page)).toHaveCount(0)
  await username.fill('otherseller')
  await expect(dialog.getByText('already exists')).toHaveCount(0)

  // Another refusal is a toast inside the dialog: over no button, dismissed without closing the dialog.
  replies['POST /api/resellers'] = () => problem(400, 'first refusal')
  await create.click()
  await expect(dialog.locator('[data-toast]')).toContainText('first refusal')
  await expect(create).toBeInViewport({ ratio: 1 })
  await expectClear(page, create)
  await dialog.locator('[data-toast]').getByRole('button', { name: text.close }).click()
  await expect(alerts(page)).toHaveCount(0)
  await expect(dialog).toBeVisible()
  await create.click()
  await expect(alerts(page)).toHaveCount(1)

  // The next submit takes the old error away before its answer, and the success stands alone.
  const answer = Promise.withResolvers()
  replies['POST /api/resellers'] = async () => {
    await answer.promise
    return { json: { reseller: {} } }
  }
  await create.click()
  await expect(alerts(page)).toHaveCount(0)
  answer.resolve()
  await expect(dialog).toHaveCount(0)
  await expect(alerts(page)).toHaveCount(1)
  await context.close()
}

async function pageToastLeavesTheButton(browser, language, width) {
  const text = TEXT[language]
  const { context, page, replies } = await open(browser, language, width)
  replies['PUT /api/server/mailx/relay'] = () => problem(400, 'refused relay')
  await page.goto(`${origin}/whm/email/relay`)
  const save = page.getByRole('button', { name: text.save, exact: true })
  await save.click()
  await expect(alerts(page)).toContainText('refused relay')
  await expectClear(page, save)
  // The error belongs to its page.
  await page.evaluate(() => {
    const link = document.querySelector('a[href="/whm"]')
    link.click()
  })
  await expect(page).toHaveURL(/\/whm$/)
  await expect(alerts(page).filter({ hasText: 'refused relay' })).toHaveCount(0)
  await context.close()
}

/** A button partly under a toast: the pointer's click arrives, and the keyboard's focus brings the button out. */
async function buttonUnderToastTakesTheClick(browser, language, width) {
  const text = TEXT[language]
  const { context, page, replies } = await open(browser, language, width)
  replies['PUT /api/server/mailx/relay'] = () => problem(400, 'refused relay')
  await page.goto(`${origin}/whm/email/relay`)
  await page.getByRole('button', { name: text.save, exact: true }).click()
  await expect(alerts(page)).toContainText('refused relay')
  const edge = await alerts(page).first().evaluate(toast => {
    const over = toast.getBoundingClientRect()
    const button = document.createElement('button')
    button.id = 'under-toast'
    button.style.cssText = `position:absolute;left:${over.left + scrollX}px;top:${over.top + scrollY - 36}px;width:120px;height:44px`
    button.addEventListener('click', () => { button.dataset.pressed = 'true' })
    document.body.append(button)
    return { x: over.left + 60, y: over.top - 6 }
  })
  const button = page.locator('#under-toast')
  await page.mouse.move(edge.x, edge.y)
  await page.mouse.down()
  await page.mouse.up()
  await expect(button).toHaveAttribute('data-pressed', 'true')
  await button.evaluate(item => item.blur())
  await page.keyboard.press('Shift')
  await button.focus()
  await expectClear(page, button)
  await context.close()
}

async function savedRowShowsAtOnce(browser, language, width) {
  const text = TEXT[language]
  const { context, page, replies } = await open(browser, language, width)
  await page.goto(`${origin}/whm/accounts/announcements`)
  await page.getByRole('button', { name: text.newNotice, exact: true }).first().click()
  const dialog = page.getByRole('dialog')
  const fields = dialog.locator('input[maxlength="140"], textarea')
  for (const [index, value] of ['Work', 'صيانة', 'Text', 'نص'].entries()) {
    await fields.nth(index).fill(value)
  }
  const saved = {
    id: '00000000-0000-4000-8000-000000000001', title: { en: 'Work', ar: 'صيانة' }, body: { en: 'Text', ar: 'نص' },
    severity: 'info', audience: { kind: 'all' }, startsAt: null, endsAt: null, status: 'active', phase: 'live',
    createdAt: '2026-01-01T00:00:00.000Z', createdBy: 'demo', updatedAt: '2026-01-01T00:00:00.000Z', updatedBy: 'demo',
  }
  const view = { state: 'saved', revision: 'b'.repeat(64), announcements: [saved], choices: { plans: [], resellers: [] } }
  replies['POST /api/server/announcements'] = { ...view, changed: saved.id }
  // The list read never answers again: the row comes from what the change answered.
  replies['GET /api/server/announcements'] = () => new Promise(() => {})
  await dialog.getByRole('button', { name: text.save, exact: true }).click()
  await expect(page.getByRole('table')).toContainText(saved.title[language])
  await context.close()
}

const browser = await chromium.launch()
const failures = []
try {
  for (const language of ['en', 'ar']) {
    for (const width of [1280, 390, 320]) {
      for (const check of [brokenTabKeepsThePage, formIsCheckedThenRefused, pageToastLeavesTheButton, buttonUnderToastTakesTheClick, savedRowShowsAtOnce]) {
        try {
          await check(browser, language, width)
        } catch (error) {
          failures.push(new Error(`${check.name} (${language}, ${width})`, { cause: error }))
        }
      }
    }
  }
} finally {
  await browser.close()
}
if (failures.length) throw new AggregateError(failures, `${failures.length} checks failed`)
console.log(JSON.stringify({ passed: true, checks: 30 }))
