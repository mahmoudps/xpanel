// Email accounts in xPanel and the settings for mail programs, there and in xMail's Connect devices, on synthetic data
// offline: the list shows the used space of its mailboxes from one read, the settings tell whether mail programs can send
// and what is missing, and an empty or wrong address is told on its field and nothing is sent.
import assert from 'node:assert/strict'
import { resolve } from 'node:path'

const root = resolve(import.meta.dirname, '../..')
const dist = resolve(root, 'apps/ui/dist')
process.env.PLAYWRIGHT_BROWSERS_PATH ??= resolve(root, '.tools/playwright-browsers')
const { chromium, expect } = await import('@playwright/test')

const mailbox = 'info@example.test'
const other = 'sales@example.test'
const usage = '/api/account/email/disk-usage'
const setup = {
  mailbox, username: mailbox, hostname: 'mail.example.test', context: { username: 'demo', mailboxes: [mailbox] },
  incoming: [{ protocol: 'imap', port: 993, security: 'implicit-tls' }],
  outgoing: [{ protocol: 'smtp', port: 465, security: 'implicit-tls' }],
  pop3: 'not-offered', authentication: 'password', passwordIncluded: false, downloads: [],
  sending: { state: 'open', missingName: null },
}
const TEXT = {
  en: { unavailable: 'Unavailable', works: 'Works now', closed: 'Mail programs cannot send yet', devices: 'Devices', send: /^Send/, required: 'This field is required.', email: 'Enter an email address such as name@example.com.' },
  ar: { unavailable: 'غير متاح', works: 'يعمل الآن', closed: 'لا يمكن الإرسال من برامج البريد بعد', devices: 'الأجهزة', send: /^إرسال/, required: 'هذا الحقل مطلوب.', email: 'أدخل عنوان بريد مثل name@example.com.' },
}
const SURFACES = {
  xpanel: {
    origin: 'https://xpanel.invalid:2083', page: '/email/accounts', send: '/api/account/email/connect-devices/send-instructions',
    replies: {
      '/api/service-users': { serviceUsers: [mailbox, other].map(login => ({
        id: login, accountId: 'demo', login, services: { email: true, ftp: false, webdisk: false }, mailboxQuotaMb: 1024, ftpDir: '',
      })) },
      [usage]: { mailboxes: [{ mailbox, totalBytes: 12.5 * 1024 ** 2 }, { mailbox: other, totalBytes: null }] },
      '/api/domains': { domains: [{ id: 'd', name: 'example.test' }] },
      '/api/account/email/connect-devices': setup,
    },
  },
  xmail: {
    origin: 'https://mail.invalid:2096', page: '/mail/tools/connect-devices', send: '/api/webmail/connect-devices/send-instructions',
    replies: { '/api/webmail/connect-devices': setup },
  },
}

async function open(browser, name, language, width, sending = setup.sending) {
  const { origin, page: path, replies } = SURFACES[name]
  const context = await browser.newContext({ offline: true, serviceWorkers: 'block', viewport: { width, height: 900 } })
  const auth = { surface: name, entryPoint: name, mfaMode: 'disabled' }
  const looks = { language, theme: 'light', density: 'comfortable' }
  const served = {
    '/api/auth/context': {
      ...auth, defaultLocale: language, externalProviders: [], offlineMode: false,
      branding: { productName: 'xPanel', defaultTheme: 'light', defaultDensity: 'comfortable' },
    },
    '/api/auth/me': {
      ...auth, home: path, mailbox, disabledFeatures: [], preferences: looks, adminPreferences: looks, personalPreferences: { locale: language },
      principal: { kind: 'user', id: 'demo', accountId: 'demo', username: 'demo', login: 'demo' },
    },
    '/api/auth/ui-preferences': { state: 'default', uiTheme: 'tools-grid', stylesheet: null, revision: 'offline' },
    ...replies,
  }
  const sent = []
  const read = []
  await context.routeWebSocket('**/*', () => {})
  await context.route('**/*', async route => {
    const request = route.request()
    const url = new URL(request.url())
    if (url.origin !== origin) return route.abort()
    if (/^\/((assets|fonts\/plex)\/[\w.-]+|start\.js)$/.test(url.pathname)) return route.fulfill({ path: resolve(dist, url.pathname.slice(1)) })
    if (!url.pathname.startsWith('/api/')) return route.fulfill({ path: resolve(dist, 'index.html') })
    if (request.method() !== 'GET') {
      sent.push([url.pathname, request.postDataJSON()])
      return route.fulfill({ json: { sent: true } })
    }
    read.push(url.pathname + url.search)
    const reply = served[url.pathname] === setup ? { ...setup, sending } : served[url.pathname]
    return reply ? route.fulfill({ json: reply }) : route.fulfill({ status: 404, json: { code: 'NOT_FOUND', message: 'not served here' } })
  })
  const page = await context.newPage()
  page.setDefaultTimeout(5000)
  await page.goto(origin + path)
  return { context, page, sent, read }
}

async function listShowsUsedSpace(browser, name, language, width) {
  const { context, page, read } = await open(browser, name, language, width)
  const row = login => page.getByRole('row').filter({ hasText: login })
  await expect(row(mailbox)).toContainText('12.5 MiB')
  await expect(row(other)).toContainText(TEXT[language].unavailable)
  assert.deepEqual(read.filter(path => path.startsWith(usage)), [usage])
  await context.close()
}

async function sendingIsTold(browser, name, language, width) {
  const text = TEXT[language]
  for (const sending of [setup.sending, { state: 'closed', missingName: 'mail.example.test' }]) {
    const { context, page } = await open(browser, name, language, width, sending)
    if (name === 'xpanel') await page.getByRole('button', { name: text.devices, exact: true }).first().click()
    const shown = page.locator('form:has(input[type="email"])')
    await expect(shown).toBeVisible()
    const works = sending.state === 'open'
    await expect(page.getByText(text.works, { exact: true })).toHaveCount(works ? 1 : 0)
    await expect(page.getByText(text.closed, { exact: true })).toHaveCount(works ? 0 : 1)
    await expect(page.getByText(/465.*mail\.example\.test/)).toHaveCount(works ? 0 : 1)
    const over = await page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth)
    assert.equal(over, 0, 'no sideways scroll')
    await context.close()
  }
}

async function addressIsChecked(browser, name, language, width) {
  const text = TEXT[language]
  const { context, page, sent } = await open(browser, name, language, width)
  if (name === 'xpanel') await page.getByRole('button', { name: text.devices, exact: true }).first().click()
  const address = page.locator('form input[type="email"]')
  const form = page.locator('form:has(input[type="email"])')
  for (const [value, message] of [['', text.required], ['info', text.email], ['info@example', text.email]]) {
    await address.fill(value)
    await form.getByRole('button', { name: text.send }).click()
    await expect(form.getByRole('alert')).toHaveText(message)
    await expect(address).toBeFocused()
    await expect(address).toHaveAttribute('aria-invalid', 'true')
  }
  assert.deepEqual(sent, [])
  await address.fill(' someone@example.test ')
  await form.getByRole('button', { name: text.send }).click()
  await expect(page.locator('[data-toast]')).toHaveCount(1)
  assert.equal(sent[0][0], SURFACES[name].send)
  assert.equal(sent[0][1].email, 'someone@example.test')
  await context.close()
}

const browser = await chromium.launch()
const failures = []
let count = 0
try {
  for (const [check, names] of [[listShowsUsedSpace, ['xpanel']], [sendingIsTold, ['xpanel', 'xmail']], [addressIsChecked, ['xpanel', 'xmail']]]) {
    for (const name of names) {
      for (const language of ['en', 'ar']) {
        for (const width of [1280, 390, 320]) {
          count += 1
          try {
            await check(browser, name, language, width)
          } catch (error) {
            failures.push(new Error(`${check.name} (${name}, ${language}, ${width})`, { cause: error }))
          }
        }
      }
    }
  }
} finally {
  await browser.close()
}
if (failures.length) throw new AggregateError(failures, `${failures.length} checks failed`)
console.log(JSON.stringify({ passed: true, checks: count }))
