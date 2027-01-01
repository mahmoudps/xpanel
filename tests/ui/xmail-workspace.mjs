// Run against the static bundle. All reads are synthetic. No network is allowed, and no write but the moves of one step.
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { injectTestScript } from '../browser/csp-violations.mjs'

const root = resolve(import.meta.dirname, '../..')
const dist = resolve(process.env.XPANEL_UI_DIST || root + '/apps/ui/dist')
process.env.PLAYWRIGHT_BROWSERS_PATH ??= resolve(root, '.tools/playwright-browsers')
const { chromium, expect } = await import('@playwright/test')
const axe = readFileSync(new URL(import.meta.resolve('axe-core/axe.min.js')), 'utf8')
const origin = 'https://mail.invalid:2096'
const mailbox = 'demo@example.invalid'
const sampleRows = Array.from({ length: 26 }, (_, i) => ({
  uid: i + 1, uidValidity: 7, uidValidityObserved: true, receivedAt: '2026-03-01T12:00:00Z',
  from: 'sender@example.invalid', fromName: 'Example sender', to: mailbox,
  subject: 'Subject #' + (i + 1), sizeBytes: 1200, unread: false, flagged: i === 1,
}))
const button = (scope, name) => scope.getByRole('button', { name, exact: true })
async function measure(page, label, widths) {
  for (const width of widths) {
    await page.setViewportSize({ width, height: width < 960 ? 844 : 900 })
    const metrics = await page.evaluate(async () => {
      // The top bar stays in place: over a page that is scrolled, it covers a part of some buttons.
      scrollTo(0, 0)
      await document.fonts.ready
      const { violations } = await window.axe.run('main', {
        runOnly: { type: 'tag', values: ['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa', 'wcag22aa'] },
      })
      const panes = [...document.querySelectorAll('main section, main article, main form, main [role=group]')]
      return {
        height: document.body.scrollHeight,
        overflow: document.documentElement.scrollWidth > innerWidth || panes.some(el => el.scrollWidth > el.clientWidth + 1),
        violations: violations.map(v => [v.id, v.nodes.map(node => node.target)]),
      }
    })
    assert.deepEqual(metrics.violations, [], label + ' ' + width + ' axe ' + JSON.stringify(metrics.violations))
    assert.equal(metrics.overflow, false, label + ' ' + width + ' overflow')
    console.log(label, width, 'height', metrics.height)
  }
}

const files = ['تقرير المبيعات السنوي 2026.pdf', 'a-long-file-name-without-any-space-that-has-to-be-cut-on-a-phone.tar.gz'].map((filename, place) => ({
  filename, contentType: 'application/octet-stream', sizeBytes: 20480 * (place + 1),
  downloadPath: '/api/webmail/attachment-download/2-7-' + place + '?folder=INBOX',
}))

async function exercise(browser, language, theme) {
  const ar = language === 'ar'
  const context = await browser.newContext({
    offline: true, serviceWorkers: 'block', viewport: { width: 390, height: 844 }, colorScheme: theme,
  })
  const auth = { surface: 'xmail', entryPoint: 'xmail', mfaMode: 'disabled' }
  const fixtures = {
    '/api/auth/context': {
      ...auth, defaultLocale: language, externalProviders: [], offlineMode: false,
      branding: { productName: 'xMail', defaultTheme: theme, defaultDensity: 'comfortable' },
    },
    '/api/auth/me': {
      ...auth, mailbox, home: '/mail', principal: { kind: 'user', id: 'demo', accountId: 'demo', username: 'demo', login: 'demo' },
      personalPreferences: { locale: language }, adminPreferences: { language, theme, density: 'comfortable' },
    },
    '/api/auth/ui-preferences': { state: 'default', uiTheme: 'tools-grid', stylesheet: null, revision: 'offline' },
    '/api/webmail/context': { mailbox, vacationEnabled: false, sieveRules: null, folderCounts: [], preferences: { messagesPerPage: 25, dateFormat: 'utc' } },
    '/api/webmail/identities': { mailbox, identities: [] },
    '/api/webmail/folders': { mailbox, folders: [] },
  }
  let blocked = true
  let filesRefused = true
  let rows = sampleRows
  let movable = null
  let listDue = null
  const opened = []
  const unexpected = []
  try {
    await context.addInitScript(() => {
      window.layoutShift = 0
      new PerformanceObserver(list => {
        for (const entry of list.getEntries()) if (!entry.hadRecentInput) window.layoutShift += entry.value
      }).observe({ type: 'layout-shift', buffered: true })
    })
    await context.routeWebSocket('**/*', socket => {
      if (!socket.url().startsWith('wss://mail.invalid:2096/api/ws')) unexpected.push('socket')
    })
    await context.route('**/*', async route => {
      const request = route.request()
      const url = new URL(request.url())
      const path = url.pathname
      if (url.origin === origin && request.method() === 'GET') {
        if (path === '/mail/inbox' || path === '/mail/compose') return route.fulfill({ path: resolve(dist, 'index.html') })
        if (/^\/((assets|fonts\/plex)\/[\w.-]+\.(js|css|woff2|svg|png)|start\.js)$/.test(path)) {
          return route.fulfill({ path: resolve(dist, path.slice(1)) })
        }
        if (Object.hasOwn(fixtures, path)) return route.fulfill({ json: fixtures[path] })
        const folder = url.searchParams.get('folder')
        if (folder === 'INBOX' && !url.searchParams.has('remoteImages')) {
          if (path === '/api/webmail/inbox') {
            await listDue
            if (blocked) return route.fulfill({ status: 503, json: { code: 'ENGINE_UNAVAILABLE', message: 'Mailbox reader unavailable' } })
            const offset = Number(url.searchParams.get('offset'))
            const end = offset + Number(url.searchParams.get('limit'))
            return route.fulfill({ json: {
              mailbox, folder, complete: true, capabilities: { move: true, flag: true },
              messages: rows.slice(offset, end), total: rows.length, offset,
              hasMore: end < rows.length, nextOffset: end < rows.length ? end : null,
            } })
          }
          if (path === '/api/webmail/search' && url.searchParams.get('q') === 'absent') {
            return route.fulfill({ json: {
              context: { mailbox, folder, query: 'absent', uidValidity: 7 },
              messages: [], page: { totalMatches: 0, nextCursor: null },
            } })
          }
          if (path === '/api/webmail/search' && url.searchParams.get('q') === 'linked') {
            return route.fulfill({ json: {
              context: { mailbox, folder, query: 'linked', uidValidity: 7 },
              messages: rows.slice(2, 4), page: { limit: 25, totalMatches: 2, nextCursor: null },
            } })
          }
          if (path === '/api/webmail/search-message') {
            const found = rows.find(item => item.uid === Number(url.searchParams.get('uid')))
            return route.fulfill({ json: { context: { mailbox, folder, uidValidity: 7 }, message: { ...found, body: 'Example text' }, bodyTruncated: false } })
          }
          const row = rows.find(item => path === '/api/webmail/inbox/' + item.uid)
          if (row) {
            opened.push(row.uid)
            return route.fulfill({ json: { mailbox, folder, message: {
              ...row, body: 'Example text ' + 'x'.repeat(160), hasRemoteImages: true,
              ...(row.uid === 2 && { attachments: files.map(file => ({ name: file.filename, sizeBytes: file.sizeBytes })) }),
            } } })
          }
          if (path === '/api/webmail/attachment-workspace') {
            assert.equal(url.search, '?uid=2&folder=INBOX&uidValidity=7')
            if (filesRefused) return route.fulfill({ status: 503, json: { code: 'SERVICE_UNAVAILABLE', message: 'Mailbox reader unavailable' } })
            return route.fulfill({ json: { context: { mailbox, folder, uid: 2, uidValidity: 7 }, attachments: files } })
          }
        }
      }
      const moved = /^\/api\/webmail\/inbox\/(\d+)\/move$/.exec(path)
      if (movable && moved && request.method() === 'POST') {
        const uid = Number(moved[1])
        if (!movable.includes(uid)) return route.fulfill({ status: 409, json: { code: 'CONFLICT', message: 'Mailbox is locked' } })
        rows = rows.filter(row => row.uid !== uid)
        return route.fulfill({ json: { ok: true, uid: 900 + uid, uidValidity: 7, destinationUidKnown: true } })
      }
      unexpected.push(request.method())
      return route.abort()
    })
    const page = await context.newPage()
    page.setDefaultTimeout(5000)
    page.on('pageerror', err => unexpected.push(err.name))
    await page.goto(origin + '/mail/inbox')
    await expect(page.locator('html')).toHaveAttribute('dir', ar ? 'rtl' : 'ltr')
    await expect(page.locator('html')).toHaveAttribute('data-theme', theme)
    await injectTestScript(page, axe)
    const main = page.locator('main')
    const article = main.locator('article')
    const list = main.locator('section').filter({ has: page.locator('form[role=search]') })
    const search = list.getByRole('searchbox')
    const range = (shown, total) => ar ? 'عرض ' + shown + ' من ' + total : 'Showing ' + shown + ' of ' + total
    await expect(list).toContainText('Mailbox reader unavailable')
    await expect(list).not.toContainText(range(0, 0))
    await expect(list.getByRole('checkbox')).toHaveCount(0)
    await expect(article).toHaveCount(0)
    await expect(list.locator('form svg')).toHaveCount(1)
    await measure(page, language + ' ' + theme + ' blocked', [390, 1280])
    blocked = false
    await button(list, ar ? 'تحديث' : 'Refresh').click()
    await expect(list).toContainText(range(25, 26))
    await expect(article).toHaveCount(0)
    assert.deepEqual(opened, [])
    await button(list, ar ? 'تحميل الأقدم' : 'Load older').click()
    await expect(list).toContainText(range(26, 26))
    const last = list.locator('li button').filter({ hasText: 'Subject #26' })
    await expect(last).toBeVisible()
    await measure(page, language + ' ' + theme + ' inbox', [1280, 960, 320, 390])
    await last.press('Enter')
    await expect(article).toHaveAccessibleName('Subject #26')
    await expect(article).toBeFocused()
    assert.deepEqual(opened, [26])
    // The message stands at the top of the phone's screen, not under the end of the list.
    await expect.poll(() => article.evaluate(el => Math.round(el.getBoundingClientRect().top))).toBeLessThan(120)
    await button(article, ar ? 'العودة إلى قائمة الرسائل' : 'Back to messages').click()
    await expect(last).toBeFocused()
    await list.locator('[data-row-select]').last().check()
    await expect(main.locator('[data-bulk-bar]')).toBeVisible()
    await button(list, ar ? 'المميزة بنجمة' : 'Starred').click()
    await expect(main.locator('[data-bulk-bar]')).toHaveCount(0)
    await expect(list).toContainText(range(1, 26))
    await button(list, ar ? 'الكل' : 'All').click()
    await button(list, ar ? 'بمرفقات' : 'Attachments').click()
    await expect(list).toContainText(ar ? 'لا توجد مرفقات مؤكدة' : 'No confirmed attachments')
    await expect(list).not.toContainText(ar ? 'لا توجد رسائل مطابقة' : 'No matching messages')
    await button(list, ar ? 'الكل' : 'All').click()
    await search.fill('absent')
    await search.press('Enter')
    await expect(list).toContainText(ar ? 'لا توجد رسائل مطابقة' : 'No matching messages')
    await expect(list).toContainText(range(0, 0))
    await expect(article).toHaveCount(0)
    await button(list, ar ? 'مسح البحث' : 'Clear search').click()
    await expect(list).toContainText(range(25, 26))
    await expect(search).toBeFocused()
    // A search opened by a link offers what the same results offer inside the page.
    await page.goto(origin + '/mail/inbox?q=linked')
    await expect(list).toContainText(range(2, 2))
    await expect(article).toHaveAccessibleName('Subject #3')
    await expect(button(list, ar ? 'تمييز بنجمة' : 'Star message')).toHaveCount(2)
    for (const name of ar ? ['نقل إلى', 'نقل إلى المهملات'] : ['Move to', 'Move to Trash']) await expect(button(article, name)).toBeEnabled()
    await list.locator('[data-row-select]').first().check()
    for (const name of ar ? ['الأرشيف', 'حذف'] : ['Archive', 'Delete']) await expect(button(main.locator('[data-bulk-bar]'), name)).toBeEnabled()
    await page.goto(origin + '/mail/inbox?uid=2')
    await expect(article).toHaveAccessibleName('Subject #2')
    // The files of a message are links; when they cannot be read, the page says why and tries again.
    await expect(article).toContainText('Mailbox reader unavailable')
    filesRefused = false
    await button(article, ar ? 'تحميل المرفقات' : 'Load attachments').click()
    for (const file of files) {
      const link = article.getByRole('link', { name: file.filename })
      await expect(link).toHaveAttribute('href', file.downloadPath)
      await expect(link).toHaveAttribute('download', file.filename)
    }
    await expect(button(article, ar ? 'تحميل المرفقات' : 'Load attachments')).toHaveCount(0)
    await injectTestScript(page, axe)
    await measure(page, language + ' ' + theme + ' attachments', [320, 390, 1280])
    if (process.env.XPANEL_SHOTS) for (const width of [390, 1280]) {
      await page.setViewportSize({ width, height: 900 })
      await article.screenshot({ path: `${process.env.XPANEL_SHOTS}/files-${language}-${theme}-${width}.png` })
    }
    await button(list, ar ? 'تحديث' : 'Refresh').click()
    await expect(article).toHaveAccessibleName('Subject #2')
    rows = rows.filter(row => row.uid !== 2)
    await button(list, ar ? 'تحديث' : 'Refresh').click()
    await expect(list).toContainText(range(25, 25))
    await expect(article).toHaveCount(0)
    assert.deepEqual(opened, [26, 2])
    // A run over several messages that ends early says what is done, keeps the rest selected and reloads the list.
    movable = [1, 3]
    for (const subject of ['#1', '#3', '#4', '#5']) await list.locator('li').filter({ hasText: new RegExp(subject + '$') }).locator('[data-row-select]').check()
    await button(main.locator('[data-bulk-bar]'), ar ? 'الأرشيف' : 'Archive').click()
    await expect(page.locator('body')).toContainText(ar ? 'المنجز: 2. غير المنجز أو غير المؤكد: 2. Mailbox is locked' : 'Done: 2. Not done or not confirmed: 2. Mailbox is locked')
    await expect(list).toContainText(range(23, 23))
    await expect(list.locator('[data-row-select]:checked')).toHaveCount(2)
    movable = null
    // The list comes after the page is on screen, as it does from a real mailbox: nothing may move for it.
    for (const held of [rows, []]) {
      for (const width of [390, 1280]) {
        let send
        listDue = new Promise(done => { send = done })
        rows = held
        await page.setViewportSize({ width, height: width < 960 ? 844 : 900 })
        await page.goto(origin + '/mail/inbox')
        await expect(main.locator('[aria-busy=true]:visible')).toHaveCount(1)
        await page.waitForTimeout(300)
        send()
        await expect(list).toContainText(range(held.length, held.length))
        await page.waitForTimeout(300)
        const moved = await page.evaluate(() => window.layoutShift)
        assert.ok(moved < 0.05, language + ' ' + theme + ' ' + width + ' with ' + held.length + ' messages moves by ' + moved)
      }
    }
    listDue = null
    await page.goto(origin + '/mail/compose')
    await main.locator('button[type=submit]').click()
    await expect(main.locator('#compose-to')).toBeFocused()
    await button(main, ar ? 'إظهار نسخة / مخفية' : 'Show Cc / Bcc').click()
    await expect(main.locator('#compose-cc')).toBeFocused()
    assert.deepEqual(unexpected, [])
  } finally {
    await context.close()
  }
}

const browser = await chromium.launch({ headless: true, executablePath: chromium.executablePath() })
try {
  for (const language of ['en', 'ar']) {
    for (const theme of ['light', 'dark']) await exercise(browser, language, theme)
  }
} finally {
  await browser.close()
}
