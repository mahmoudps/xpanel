// No server or mailbox is contacted. Only explicit composer actions may issue writes.
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { injectTestScript } from '../browser/csp-violations.mjs'

const root = resolve(import.meta.dirname, '../..')
const dist = resolve(process.env.XPANEL_UI_DIST || `${root}/apps/ui/dist`)
const axe = readFileSync(new URL(import.meta.resolve('axe-core/axe.min.js')), 'utf8')
process.env.PLAYWRIGHT_BROWSERS_PATH ??= resolve(root, '.tools/playwright-browsers')
const { chromium, expect } = await import('@playwright/test')

const origin = 'https://mail.invalid:2096'
const mailbox = 'demo@example.invalid'
const recipient = 'recipient-with-a-long-local-part-for-mobile@example.invalid'
const originalMessageId = 'outbound.' + 'x'.repeat(96) + '@mail.invalid'
const report = { recipient, originalMessageId }
const initial = {
  uidValidity: 1, uidValidityObserved: true, receivedAt: '2026-03-01T12:00:00Z', unread: false,
  from: recipient, to: mailbox, sizeBytes: 1200, receiptCandidate: true,
}
const messages = {
  INBOX: [
    { ...initial, uid: 5, subject: 'Matched report', unread: true, readReceipt: report },
    { ...initial, uid: 4, subject: 'Unknown report' },
    { ...initial, uid: 3, subject: 'Unmatched report' },
    { ...initial, uid: 2, subject: 'Unconfirmed candidate', unread: true },
    { ...initial, uid: 1, subject: 'Incoming request', receiptCandidate: false, readReceiptRequested: true },
  ],
  Sent: [
    { ...initial, uid: 2, subject: 'Requested', receiptCandidate: false, from: mailbox, to: recipient, readReceiptRequested: true },
    { ...initial, uid: 1, subject: 'Plain', receiptCandidate: false, from: mailbox, to: recipient, readReceiptRequested: false },
  ],
}

function readMessage(folder, row) {
  const message = { ...row, unread: false, body: 'Example body', hasRemoteImages: folder === 'INBOX' }
  if (folder === 'INBOX' && row.uid >= 3) {
    message.readReceipt = { ...report }
    if (row.uid !== 4) message.readReceipt.matchesSent = row.uid === 5
  }
  return { mailbox, folder, message }
}

async function checkLayout(page, scope, label) {
  for (const width of [320, 390, 1280]) {
    await page.setViewportSize({ width, height: width < 960 ? 844 : 900 })
    const metrics = await page.evaluate(async selector => {
      await document.fonts.ready
      const { violations } = await window.axe.run({ include: [[selector]] }, {
        runOnly: { type: 'tag', values: ['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa', 'wcag22aa'] },
      })
      const elements = [...document.querySelectorAll(selector)]
      return {
        height: document.body.scrollHeight,
        overflow: document.documentElement.scrollWidth > innerWidth || elements.some(element => {
          const box = element.getBoundingClientRect()
          return box.left < -1 || box.right > innerWidth + 1 || element.scrollWidth > element.clientWidth + 1
        }),
        violations: violations.map(v => [v.id, v.nodes.map(node => node.target)]),
      }
    }, scope)
    assert.deepEqual(metrics.violations, [], `${label} ${width}px ${JSON.stringify(metrics.violations)}`)
    assert.equal(metrics.overflow, false, `${label} ${width}px horizontal overflow`)
    console.log(`${label} ${width}px height ${metrics.height}`)
  }
}

async function checkMail(browser, language, theme) {
  const ar = language === 'ar'
  const context = await browser.newContext({
    offline: true, serviceWorkers: 'block', viewport: { width: 320, height: 844 }, colorScheme: theme,
  })
  const auth = { surface: 'xmail', entryPoint: 'xmail', mfaMode: 'disabled' }
  const responses = {
    '/api/auth/context': {
      ...auth, defaultLocale: language, externalProviders: [], offlineMode: false,
      branding: { productName: 'xMail', defaultTheme: theme, defaultDensity: 'comfortable' },
    },
    '/api/auth/me': {
      ...auth, mailbox, home: '/mail', principal: { kind: 'user', id: 'demo', accountId: 'demo', username: 'demo', login: 'demo' },
      personalPreferences: { locale: language }, adminPreferences: { language, theme, density: 'comfortable' },
    },
    '/api/auth/ui-preferences': { state: 'default', uiTheme: 'tools-grid', stylesheet: null, revision: 'offline' },
    '/api/webmail/context': { mailbox, vacationEnabled: false, sieveRules: [], folderCounts: [], preferences: null },
    '/api/webmail/identities': { mailbox, identities: [] },
    '/api/webmail/folders': { mailbox, folders: [] },
  }
  const writes = []
  const unexpected = []
  const opened = []
  let delivered = false
  let reads = 0
  let allowed = null
  try {
    await context.routeWebSocket('**/*', socket => {
      if (!socket.url().startsWith('wss://mail.invalid:2096/api/ws')) unexpected.push('unexpected socket')
    })
    await context.route('**/*', route => {
      const request = route.request()
      const url = new URL(request.url())
      const path = url.pathname
      if (url.origin === origin && request.method() === 'GET') {
        if (path.startsWith('/api/')) reads++
        if (path === '/mail/compose' || path === '/mail/inbox') return route.fulfill({ path: resolve(dist, 'index.html') })
        if (/^\/((assets|fonts\/plex)\/[\w.-]+\.(js|css|woff2|svg|png)|start\.js)$/.test(path)) {
          return route.fulfill({ path: resolve(dist, path.slice(1)) })
        }
        if (Object.hasOwn(responses, path)) return route.fulfill({ json: responses[path] })
        const folder = url.searchParams.get('folder')
        if (Object.hasOwn(messages, folder) && !url.searchParams.has('remoteImages')) {
          const rows = folder === 'INBOX' && !delivered ? messages.INBOX.slice(1) : messages[folder]
          if (path === '/api/webmail/inbox') {
            return route.fulfill({ json: {
              mailbox, folder, complete: true, capabilities: { move: true, flag: true },
              messages: rows, total: rows.length, offset: 0, hasMore: false, nextOffset: null,
            } })
          }
          const row = rows.find(item => path === `/api/webmail/inbox/${item.uid}`)
          if (row) {
            opened.push(row.subject)
            return route.fulfill({ json: readMessage(folder, row) })
          }
        }
      }
      if (url.origin === origin && request.method() === 'POST' && path === allowed) {
        allowed = null
        writes.push(request.postDataJSON())
        const draft = { uid: 1, uidValidity: 1, revision: 'offline', messageId: originalMessageId }
        const json = path === '/api/webmail/drafts'
          ? { mailbox, folder: 'Drafts', status: 'saved', draft, previousDraft: 'none', reviewRequired: false }
          : { mailbox, messageId: originalMessageId, savedToSent: true }
        return route.fulfill({ json })
      }
      unexpected.push(url.origin === origin ? 'unexpected request' : 'external request')
      return route.abort()
    })

    const page = await context.newPage()
    await page.clock.install()
    page.setDefaultTimeout(5000)
    page.on('pageerror', error => unexpected.push(error.name))
    await page.goto(origin + '/mail/compose?requestReadReceipt=true')
    const form = page.locator('form.ds-form')
    const optIn = page.locator('#compose-request-read-receipt')
    const preflight = page.locator('#compose-check-message')
    const checks = page.locator('#compose-checks')
    const submit = form.locator('button[type="submit"]')
    await expect(optIn).toBeVisible()
    await expect(optIn).not.toBeChecked()
    await expect(optIn).toHaveAccessibleDescription(ar ? /يمكن للمستلم رفض الطلب/ : /Recipients can decline/)
    await expect(page.locator('html')).toHaveAttribute('dir', ar ? 'rtl' : 'ltr')
    await expect(page.locator('html')).toHaveAttribute('data-theme', theme)
    await injectTestScript(page, axe)
    const beforeCheck = reads
    await preflight.click()
    await expect(checks.locator('li')).toHaveCount(4)
    await expect(checks).toContainText(ar ? 'أدخل موضوعًا' : 'Enter a subject')
    await page.locator('#compose-to').fill(recipient + ', second@example.invalid')
    await page.locator('#compose-review-recipients').click()
    const bcc = page.locator('#compose-bcc')
    await expect(bcc).toBeFocused()
    await bcc.fill(recipient)
    const subject = form.getByLabel(ar ? 'الموضوع' : 'Subject')
    const text = form.locator('textarea')
    await subject.fill('Offline')
    await text.fill('Example body')
    await expect(checks).toContainText(ar ? 'أحد عناوين' : 'also visible')
    await expect(checks).not.toContainText(recipient)
    await optIn.press('Space')
    await expect(optIn).toBeChecked()
    await checkLayout(page, 'form.ds-form', `compose ${language} ${theme}`)
    assert.equal(reads, beforeCheck, 'Preflight must stay local')
    assert.deepEqual(unexpected, [])
    assert.equal(writes.length, 0)
    await bcc.press('Backspace')
    await bcc.fill('hidden@example.invalid')
    const expected = {
      to: recipient + ', second@example.invalid', cc: '', bcc: 'hidden@example.invalid',
      subject: 'Offline', text: 'Example body', requestReadReceipt: true,
    }
    allowed = '/api/webmail/drafts'
    await form.getByRole('button', { name: ar ? 'حفظ المسودة' : 'Save draft', exact: true }).click()
    await expect(submit).toBeEnabled()
    assert.deepEqual(writes, [expected])
    allowed = '/api/webmail/send'
    await submit.click()
    await expect(page).toHaveURL(origin + '/mail/inbox')
    assert.deepEqual(writes, [expected, expected])

    const title = ar ? 'وصل تقرير عرض' : 'New display report'
    const matched = ar ? 'تطابق مع نسخة في المُرسَلات' : 'Sent copy matched'
    const toast = page.locator('[aria-live="polite"] [role="status"]').filter({ hasText: title })
    await expect(page.locator('[data-row-select]')).toHaveCount(4)
    await expect(toast).toHaveCount(0)
    assert.deepEqual(opened, [])
    // The local WebSocket remains connected without sending any mail events.
    delivered = true
    await page.clock.fastForward(31_000)
    await expect(toast).toHaveCount(1)
    await expect(toast).toBeVisible()
    await expect(toast).toContainText('1.')
    await expect(toast).not.toContainText(recipient)
    const notice = page.locator('#mail-receipt-notice')
    const pane = page.locator('article')
    await expect(pane).toHaveCount(0)
    assert.deepEqual(opened, [])
    await open('Matched report')
    assert.deepEqual(opened, ['Matched report'])
    await expect(notice).toContainText(matched)
    for (const token of [recipient, originalMessageId]) {
      await expect(notice.locator('bdi[dir="ltr"]').filter({ hasText: token })).toBeVisible()
    }
    await expect(pane.getByRole('note')).toContainText(ar ? 'حُجبت الصور الخارجية' : 'Remote images are blocked')
    await expect(pane.getByRole('button', { name: ar ? 'تحميل الصور البعيدة' : 'Load remote images' })).toBeVisible()
    await expect(pane.locator('img')).toHaveCount(0)
    await checkLayout(page, '#mail-receipt-notice, article [role="note"], [aria-live="polite"] [role="status"], section [role="group"]', `inbox ${language} ${theme}`)
    await page.setViewportSize({ width: 320, height: 844 })
    async function open(subject) {
      await page.locator('li button').filter({ has: page.getByText(subject, { exact: true }) }).click()
      await expect(pane).toHaveAccessibleName(subject)
    }
    await page.getByRole('button', { name: ar ? 'تقارير العرض' : 'Display reports', exact: true }).click()
    await expect(page.locator('[data-row-select]')).toHaveCount(4)
    await open('Unknown report')
    await expect(notice).toContainText(originalMessageId)
    await expect(notice).toContainText(ar ? 'لم تُفحص النسخة في المُرسَلات' : 'Sent copy not checked')
    await expect(notice).not.toContainText(matched)
    await open('Unmatched report')
    await expect(notice).toContainText(originalMessageId)
    await expect(notice).toContainText(ar ? 'لم نجد نسخة مطابقة في المُرسَلات' : 'No matching Sent copy found')
    await expect(notice).not.toContainText(matched)
    await open('Unconfirmed candidate')
    await expect(notice).toContainText(ar ? 'تعذّر تأكيد عرض الرسالة' : 'This report could not confirm')
    await expect(notice).not.toContainText(originalMessageId)
    await page.getByRole('button', { name: ar ? 'الكل' : 'All', exact: true }).click()
    await open('Incoming request')
    await expect(notice).toContainText(ar ? 'فتح الرسالة لا يرسل أي ردّ' : 'Opening this message sends no reply')
    await expect(pane.locator('img')).toHaveCount(0)
    await page.locator('#xmail-mobile-folder').selectOption('Sent')
    await expect(page.locator('[data-row-select]')).toHaveCount(2)
    await expect(pane).toHaveCount(0)
    assert.ok(!opened.includes('Requested'))
    await open('Requested')
    await expect(notice).toContainText(ar ? 'طلبت إشعارًا بالقراءة' : 'You requested a read receipt')
    await checkLayout(page, '#mail-receipt-notice', `sent ${language} ${theme}`)
    await open('Plain')
    await expect(notice).toHaveCount(0)
    assert.equal(writes.length, 2)
    assert.deepEqual(unexpected, [])
    const persisted = await page.evaluate(id =>
      [localStorage, sessionStorage].some(storage => JSON.stringify(storage).includes(id)), originalMessageId)
    assert.equal(persisted, false, 'Report identifiers must not persist in browser storage')

    await page.goto(origin + '/mail/compose')
    await expect(optIn).not.toBeChecked()
    await page.locator('#compose-to').fill(recipient)
    await subject.fill('Plain')
    await text.fill('No request')
    allowed = '/api/webmail/send'
    await submit.click()
    await expect(page).toHaveURL(origin + '/mail/inbox')
    assert.equal(writes.length, 3)
    assert.deepEqual(writes[2], { to: recipient, cc: '', bcc: '', subject: 'Plain', text: 'No request' })
    assert.deepEqual(unexpected, [])
  } finally {
    await context.close()
  }
}

const browser = await chromium.launch({ headless: true, executablePath: chromium.executablePath() })
try {
  for (const language of ['en', 'ar']) {
    for (const theme of ['light', 'dark']) await checkMail(browser, language, theme)
  }
} finally {
  await browser.close()
}
