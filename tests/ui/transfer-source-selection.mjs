// Only synthetic inventories and the expected requests are served offline. On Move a server, a source is trusted by its host
// key, its accounts are found and chosen, moved, stopped, followed after a reload and read in the log. On the Transfer tool,
// two accounts are synced again, and an archive under review goes through the steps with the other way in, the sign-in to a
// cPanel account, left empty.
import assert from 'node:assert/strict'
import { readFile } from 'node:fs/promises'
import { resolve } from 'node:path'
import { headerAlertReplies } from './fixtures/header-alerts.mjs'

const root = resolve(import.meta.dirname, '../..')
const dist = resolve(root, 'apps/ui/dist')
const origin = 'https://whm.invalid:2087'
const pages = ['/whm/transfers', '/whm/move-server']
const ssh = '/api/transfers/cpanel-imports/ssh'
process.env.PLAYWRIGHT_BROWSERS_PATH ??= resolve(root, '.tools/playwright-browsers')
const { chromium, expect } = await import('@playwright/test')

/** A page of the built interface whose every request is answered by `answer`, or counted as unexpected. */
async function offlinePage(browser, language, path, replies, answer) {
  const context = await browser.newContext({ offline: true, serviceWorkers: 'block' })
  const auth = { surface: 'xwhm', entryPoint: 'xwhm', mfaMode: 'disabled' }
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
    ...replies,
  }
  const unexpected = []
  await context.routeWebSocket('**/*', () => {})
  await context.route('**/*', async route => {
    const request = route.request()
    const url = new URL(request.url())
    if (url.origin === origin && request.method() === 'GET') {
      if (pages.includes(url.pathname)) return route.fulfill({ path: resolve(dist, 'index.html') })
      if (/^\/((assets|fonts\/plex)\/[\w.-]+\.(js|css|woff2|svg|png)|start\.js)$/.test(url.pathname)) {
        return route.fulfill({ path: resolve(dist, url.pathname.slice(1)) })
      }
      if (Object.hasOwn(responses, url.pathname)) return route.fulfill({ json: responses[url.pathname] })
    }
    const reply = url.origin === origin ? await answer(request.method(), url.pathname, request.postDataJSON()) : null
    if (reply) return route.fulfill(reply)
    unexpected.push(`${request.method()} ${url.pathname}`)
    return route.abort()
  })
  const page = await context.newPage()
  page.setDefaultTimeout(5000)
  page.on('pageerror', error => unexpected.push(error.name))
  await page.goto(origin + path)
  await expect(page.locator('html')).toHaveAttribute('dir', language === 'ar' ? 'rtl' : 'ltr')
  return { context, page, unexpected, button: name => page.getByRole('button', { name, exact: true }) }
}

const capabilities = { discover: false, execute: false, live: false, cpanelImport: true, cpanelUploadMaxBytes: 1024 }

async function checkMove(browser, language) {
  const ar = language === 'ar'
  const sourceA = 'source-a.invalid'
  const sourceB = 'source-b.invalid'
  const pinA = 'SHA256:' + 'A'.repeat(43)
  const pinB = 'SHA256:' + 'B'.repeat(43)
  const pinC = 'SHA256:' + 'C'.repeat(43)
  const record = (user, host, port, pin, more) => ({
    id: `id-${user}`, origin: 'ssh', filename: `cpmove-${user}.tar.gz`, targetUsername: user, state: 'imported', running: false, error: null,
    revision: 'r', conflicts: [], unmapped: [], jobIds: [], createdAccountId: null, createdAt: '2026-12-27T09:00:00Z',
    domain: `${user}.example.test`, ssh: { host, port, hostKeyFingerprint: pin, cpanelUser: user }, ...more,
  })
  const imports = []
  const workspace = { sessions: [], cpanelImports: imports, capabilities }
  // The key each source shows, and the accounts it lists.
  const keys = { [sourceA]: pinA, [sourceB]: pinB }
  const inventory = host => ['sharedacct', 'shopacct', 'lastacct'].map((user, index) => ({
    user, domain: index ? `${user}.example.test` : host, domains: index === 1 ? ['a', 'b', 'c', 'd', 'e'].map(name => `${name}.shop.example.test`) : [],
    plan: index ? 'Gold' : 'Basic', diskBytes: 1024, suspended: false, standing: standings[user] ?? null,
  }))
  // What the accounts are here already when a source is read.
  let standings = {}
  const reads = []
  const moves = []
  const stops = []
  let pending = null
  let blocking = ['stagingSpace']
  const { context, page, unexpected, button } = await offlinePage(browser, language, '/whm/move-server', {
    '/api/transfers/sessions': workspace,
    '/api/transfers/ssh-key': { publicKey: 'ssh-ed25519 AAAAexample xpanel-transfer', fingerprint: 'SHA256:own', addCommand: "mkdir -p -m 700 /root/.ssh && (echo; echo 'ssh-ed25519 AAAAexample xpanel-transfer') >> /root/.ssh/authorized_keys" },
    '/api/jobs/job-1': { job: {
      id: 'job-1', kind: 'restore.cpanel-import.fetch', status: 'failed', progress: 50, summary: '', summaryValues: [], steps: [], error: 'Synthetic failure',
      failureClass: null, cancelRequested: false, cancellable: false, logBytes: 10,
      meter: { startedAt: '2026-12-27T09:00:00Z', updatedAt: '2026-12-27T09:01:00Z', steps: [{ id: 'files', state: 'done', finishedAt: '2026-12-27T09:00:40Z' }, { id: 'databases', state: 'failed', finishedAt: '2026-12-27T09:01:00Z' }] },
    } },
    '/api/jobs/job-1/log': { text: '[2026-12-27T09:00:40Z] Files: done\n', totalBytes: 40 },
  }, async (method, path, body) => {
    if (method !== 'POST' || !path.startsWith(ssh)) return null
    if (path === `${ssh}/accounts` && !pending) {
      reads.push(body)
      pending = Promise.withResolvers()
      await pending.promise
      pending = null
      return { json: {
        source: { panel: 'cpanel', os: 'Linux', freeBytes: 2 ** 32, stagingFreeBytes: 2 ** 32, memoryFreeBytes: 2 ** 31, importLimit: 2 ** 30, tools: ['pkgacct'], databasesRead: false },
        accounts: inventory(body.host), stateChanged: false,
      } }
    }
    if (path === `${ssh}/stop`) {
      stops.push(body)
      const waiting = imports.filter(rec => rec.state === 'queued')
      for (const rec of waiting) imports.splice(imports.indexOf(rec), 1)
      return { json: { stopped: waiting.length } }
    }
    if (path !== ssh) return null
    if (!body.hostKeyFingerprint) return { json: { hostKeys: [{ type: 'ssh-ed25519', fingerprint: keys[body.host] }] } }
    moves.push(body)
    const users = body.cpanelUsers ?? [body.cpanelUser]
    if (!body.reviewDigest) {
      return { json: {
        source: { importLimit: 2 ** 30 }, accounts: users.map(user => ({ user })), skipped: [], parallelism: 1, stagingRequiredBytes: 4096,
        blocking, warnings: [], digest: 'reviewed', stateChanged: false,
      } }
    }
    imports.push(...users.map((user, index) => record(user, body.host, body.port, body.hostKeyFingerprint, {
      state: index ? 'queued' : 'fetching', running: true, createdAt: '2026-12-27T10:00:00Z', importWith: body.importWith, queue: 'now',
    })))
    return { status: 201, json: { cpanelImports: imports.slice(-users.length), skipped: [] } }
  })
  try {
    const host = page.getByLabel(ar ? 'عنوان الخادم' : 'Server address')
    const port = page.getByLabel(ar ? 'منفذ SSH' : 'SSH port')
    const connect = button(ar ? 'اتصال' : 'Connect')
    const trust = button(ar ? 'الثقة بهذا المفتاح وقراءة الحسابات' : 'Trust this key and read the accounts')
    const change = button(ar ? 'تغيير الخادم' : 'Change server')
    const rows = page.locator('main tbody tr')
    const row = user => rows.filter({ hasText: user })
    const check = user => row(user).getByRole('checkbox')
    const move = count => button(ar
      ? { 1: 'نقل حساب واحد', 2: 'نقل حسابين' }[count]
      : { 1: 'Move 1 account', 2: 'Move 2 accounts' }[count])

    const finishRead = async (expectedHost, expectedPort, expectedPin) => {
      await expect.poll(() => Boolean(pending)).toBe(true)
      assert.deepEqual(reads.at(-1), { host: expectedHost, port: expectedPort, hostKeyFingerprint: expectedPin })
      pending.resolve()
      await expect(row('sharedacct')).toContainText(expectedHost)
      await expect(check('sharedacct')).not.toBeChecked()
      await expect(move(1)).toHaveCount(0)
    }
    const trustKey = async (expectedHost, expectedPort, expectedPin) => {
      await expect(trust).toHaveCount(0)
      await connect.click()
      await expect(page.getByRole('main')).toContainText(expectedPin)
      await trust.click()
      await expect.poll(() => Boolean(pending)).toBe(true)
      // Nothing changes under a reading that goes on.
      for (const control of [host, port, connect, trust]) await expect(control).toHaveJSProperty('disabled', true)
      await finishRead(expectedHost, expectedPort, expectedPin)
    }

    await host.fill(sourceA)
    await trustKey(sourceA, 22, pinA)
    await check('sharedacct').check()
    await expect(move(1)).toBeEnabled()

    // Another server starts without the choice, the accounts and the key of the one before.
    await change.click()
    await expect(rows).toHaveCount(0)
    await expect(host).toHaveValue('')
    await host.fill(sourceB)
    await trustKey(sourceB, 22, pinB)

    // A key belongs to one address: a change of the server or the port takes it back.
    await change.click()
    await host.fill(sourceB)
    await connect.click()
    await expect(trust).toBeEnabled()
    await port.fill('2222')
    await expect(trust).toHaveCount(0)
    await connect.click()
    await expect(trust).toBeEnabled()
    await host.fill(sourceA)
    await expect(trust).toHaveCount(0)
    for (const invalid of ['0', '65536', '22.5', '']) {
      await port.fill(invalid)
      await expect(port).toHaveAttribute('aria-invalid', 'true')
      await expect(connect).toHaveJSProperty('disabled', true)
    }
    await host.fill(sourceB)
    await port.fill('2222')
    await trustKey(sourceB, 2222, pinB)
    assert.equal(reads.length, 3)

    // A choice stays while a search hides it; the search reads every domain, with or without www.
    const search = page.getByRole('main').getByRole('searchbox')
    await check('sharedacct').check()
    await search.fill('www.E.shop.example')
    await expect(rows).toHaveCount(1)
    await expect(rows.getByText('e.shop.example.test')).toBeVisible()
    await check('shopacct').check()
    await search.fill('')
    await expect(rows).toHaveCount(3)
    await expect(check('sharedacct')).toBeChecked()
    await page.getByRole('combobox', { name: ar ? 'خطة الاستضافة' : 'Hosting plan', exact: true }).click()
    await page.getByRole('option', { name: 'Gold', exact: true }).click()
    await expect(rows).toHaveCount(2)
    await expect(move(2)).toBeEnabled()

    // The options stand under the list on this page, and the bar above it leads to them.
    await button(ar ? 'الانتقال إلى طريقة النقل' : 'Go to the move options').click()
    await expect(page.getByRole('heading', { name: ar ? 'طريقة النقل' : 'How to move', exact: true }).locator('span')).toBeFocused()

    // A check that blocks starts nothing; without one, the same press reviews and starts.
    const request = {
      host: sourceB, port: 2222, hostKeyFingerprint: pinB, cpanelUsers: ['sharedacct', 'shopacct'],
      importWith: { planFromSource: true, importMailRouting: true, cleanup: 'all' },
    }
    await move(2).click()
    await expect(page.getByRole('alert')).toContainText(ar ? 'مساحة الأرشيفات هنا غير كافية' : 'archive space here')
    assert.deepEqual(moves.splice(0), [request])
    blocking = []
    await move(2).click()
    const running = page.getByRole('heading', { name: ar ? 'النقل جارٍ' : 'The move is running', exact: true })
    await expect(running).toBeVisible()
    assert.deepEqual(moves.splice(0), [request, { ...request, reviewDigest: 'reviewed' }])
    await expect(move(2)).toHaveCount(0)

    // The move goes on without the page: its source opens again by itself, with the key that was trusted. An account that
    // was moved before and deleted here since is on its way as well.
    imports.push(record('shopacct', sourceB, 2222, pinB, { id: 'earlier' }), record('lastacct', sourceB, 2222, pinB, { queue: 'earlier', createdAccountId: 'here' }))
    standings = { shopacct: { state: 'moving', reason: null, importId: 'id-shopacct' } }
    await page.reload()
    await finishRead(sourceB, 2222, pinB)
    await expect(running).toBeVisible()
    await expect(row('shopacct')).toContainText(ar ? 'ينتظر دوره' : 'Waits for its turn')
    // What an earlier move brought is no part of the one that runs.
    await expect(page.getByRole('main').getByRole('status').filter({ hasText: ar ? 'قيد العمل' : 'At work' })).toContainText(ar ? 'نُقل 0 من 2' : '0 of 2 moved')
    await button(ar ? 'إيقاف بعد الحسابات الحالية' : 'Stop after the current accounts').click()
    await expect(button(ar ? 'إيقاف بعد الحسابات الحالية' : 'Stop after the current accounts')).toHaveCount(0)
    assert.deepEqual(stops, [{ host: sourceB, port: 2222 }])
    await expect(running).toBeVisible()

    // An account that was deleted here goes only by its own checkbox, and one whose name is in use under another name.
    imports.splice(0, imports.length, record('oldacct', sourceB, 2222, pinB, {}))
    standings = { sharedacct: { state: 'taken', reason: 'Synthetic holder', importId: null }, shopacct: { state: 'removed', reason: null, importId: 'gone' } }
    await page.reload()
    await button(ar ? 'قراءة حساباته' : 'Read its accounts').click()
    await expect.poll(() => Boolean(pending)).toBe(true)
    pending.resolve()
    await expect(row('sharedacct')).toContainText('Synthetic holder')
    await expect(check('sharedacct')).toBeDisabled()
    await page.locator('main thead').getByRole('checkbox').check()
    await expect(check('lastacct')).toBeChecked()
    await expect(check('shopacct')).not.toBeChecked()
    await check('shopacct').check()
    await expect(move(2)).toBeEnabled()
    await row('sharedacct').getByRole('button').click()
    await expect(check('lastacct')).not.toBeChecked()
    await expect(move(1)).toBeDisabled()
    await expect(page.getByLabel(ar ? 'اسم مستخدم آخر هنا' : 'Another username here')).toBeFocused()
    await page.keyboard.type('sharednew')
    await move(1).click()
    await expect(running).toBeVisible()
    const { cpanelUsers: _, ...one } = request
    assert.deepEqual(moves.splice(0), [undefined, 'reviewed'].map(reviewDigest => ({
      ...one, cpanelUser: 'sharedacct', targetUsername: 'sharednew', ...(reviewDigest && { reviewDigest }),
    })))
    standings = {}

    // The log needs no source; a source used before is one press away, and its changed key is named.
    imports.splice(0, imports.length, record('sharedacct', sourceB, 2222, pinB, { state: 'failed', error: 'Synthetic failure', jobIds: ['job-1'], seconds: 60 }), record('oldacct', sourceA, 22, pinA, {}))
    await page.reload()
    const before = page.getByRole('listitem').filter({ hasText: `${sourceB}:2222` })
    await expect(before.getByRole('button')).toBeEnabled()
    keys[sourceB] = pinC
    await host.fill(sourceB)
    await port.fill('2222')
    await connect.click()
    await expect(page.getByRole('main')).toContainText(ar ? 'هذا ليس المفتاح الذي وثقت به من قبل' : 'This is not the key you trusted before')
    await page.getByRole('tab', { name: ar ? 'سجل النقل' : 'Transfer log', exact: true }).click()
    await expect(rows).toHaveCount(2)
    await search.fill('sharedacct')
    await expect(rows).toHaveCount(1)
    await expect(rows).toContainText('Synthetic failure')
    const saving = page.waitForEvent('download')
    await button(ar ? 'تنزيل السجل' : 'Download the log').click()
    const text = await readFile(await (await saving).path(), 'utf8')
    assert.match(text, /sharedacct/)
    assert.match(text, /Files: done/)
    assert.doesNotMatch(text, /oldacct/)
    const details = rows.getByRole('button')
    await details.click()
    const drawer = page.getByRole('dialog')
    await expect(drawer).toContainText('2026-12-27 09:00:40 UTC')
    await expect(drawer).toContainText('Synthetic failure')
    await page.keyboard.press('Escape')
    await expect(drawer).toHaveCount(0)
    await expect(details).toBeFocused()
    assert.deepEqual(unexpected, [])
    console.log(`Move of a server passed (${language})`)
  } finally {
    pending?.resolve()
    await context.close()
  }
}

async function checkSync(browser, language) {
  const ar = language === 'ar'
  const imports = ['pendingmail', 'retrymail'].map((targetUsername, index) => ({
    id: `00000000-0000-4000-8000-00000000000${index}`, filename: `cpmove-${targetUsername}.tar.gz`,
    origin: 'ssh', sourceFetchedAt: 1797760000, targetUsername, state: 'imported', revision: `review-${index}`, conflicts: [], unmapped: [],
    syncReviewRequired: index === 0, syncError: index === 0 ? 'Comparison failed' : 'Mailbox quota',
  }))
  const syncs = []
  const { context, page, unexpected, button } = await offlinePage(browser, language, '/whm/transfers', {
    '/api/transfers/credentials': { revision: 'offline', credentials: [] },
    '/api/transfers/cpanel-imports/inbox': { folder: '/var/lib/xpanel/server/transfers/inbox', files: [] },
    '/api/transfers/sessions': { sessions: [], cpanelImports: imports, capabilities },
  }, async (method, path, body) => {
    const archive = imports.find(item => path === `/api/transfers/cpanel-imports/${item.id}`)
    if (method !== 'PATCH' || archive?.state !== 'imported') return null
    syncs.push({ id: archive.id, body })
    archive.state = 'syncing'
    return { status: 202, json: { cpanelImport: archive } }
  })
  try {
    await expect(page.getByRole('link', { name: ar ? 'نقل خادم' : 'Move a server', exact: true }).last()).toHaveAttribute('href', '/whm/move-server')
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
      sourceFetchedAt: null, state: 'review', revision: 'review-9', syncReviewRequired: false, syncError: null,
      plan: { ...imports[0].plan, services: [['web', 23], ['php', 3], ['databases', 4], ['mail', 0], ['dns', 4], ['ftp', 5], ['cron', 3], ['certificates', 4], ['limits', 7], ['programs', 1]]
        .map(([service, found]) => ({ service, held: 'read', found })) },
      unmapped: [
        { code: 'database-skipped', message: 'old_shop has no dump', missing: true },
        { code: 'cron-paused', message: '3 cron jobs are imported paused' },
        { code: 'database-events-off', message: 'to run the events, add this and save the file:', snippet: '[mysqld]\nevent_scheduler = ON\n# ' + 'a long line '.repeat(20) },
        { code: 'home-path-in-files', message: 'these files name the new home folder: '.concat('site/config.php, '.repeat(12)) },
      ] })
    await page.reload()
    const address = page.getByLabel(ar ? 'عنوان خادم cPanel' : 'cPanel server address')
    const missing = page.getByText(ar ? 'هذا الحقل مطلوب.' : 'This field is required.', { exact: true })
    await address.focus()
    await page.keyboard.press('Tab')
    await expect(missing).toHaveCount(1)
    await expect(button(ar ? 'قراءة الحساب' : 'Read account')).toBeDisabled()
    const next = button(ar ? 'التالي' : 'Next')
    const step = name => page.getByRole('heading', { name, exact: true })
    await next.click()
    await expect(step(ar ? 'المراجعة وتعيين الخطة' : 'Review & map plan')).toBeVisible()
    await expect(missing).toHaveCount(0)
    const main = page.getByRole('main')
    await expect(main).toContainText(ar ? 'لا يُنقل: 1' : 'Not moved: 1')
    await expect(main).toContainText('old_shop has no dump')
    const notes = main.locator('details')
    await expect(notes).toHaveCount(3)
    await notes.first().locator('summary').focus()
    await page.keyboard.press('Enter')
    await expect(notes.first()).toHaveAttribute('open', '')
    await button(ar ? 'عرض كل الملاحظات' : 'Open every note').click()
    await expect(main.locator('details[open]')).toHaveCount(3)
    await expect(main.locator('[data-code-block] pre code')).toHaveText(/^\[mysqld\]\nevent_scheduler = ON\n# a long line/)
    for (const width of [320, 390, 1280]) {
      await page.setViewportSize({ width, height: 900 })
      assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), `the review does not fit ${width}px`)
    }
    await next.click()
    await expect(step(ar ? 'تنفيذ الاستيراد' : 'Execute import')).toBeVisible()
    await expect(page.getByRole('main')).toContainText('cpmove-reviewed.tar.gz')
    await expect(button(ar ? 'بدء الاستيراد' : 'Start import')).toBeEnabled()
    assert.deepEqual(unexpected, [])
    console.log(`Transfer sync and review passed (${language})`)
  } finally {
    await context.close()
  }
}

const browser = await chromium.launch({ headless: true, executablePath: chromium.executablePath() })
try {
  const failures = []
  for (const check of [checkMove, checkSync]) {
    for (const language of ['en', 'ar']) {
      try {
        await check(browser, language)
      } catch (error) {
        failures.push(new Error(`${check.name} failed (${language})`, { cause: error }))
      }
    }
  }
  if (failures.length) throw new AggregateError(failures)
} finally {
  await browser.close()
}
