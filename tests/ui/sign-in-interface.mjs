// Exercise the packaged UI with isolated, in-memory auth responses and no upstream.
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { injectTestScript } from '../browser/csp-violations.mjs'
import { headerAlertReplies } from './fixtures/header-alerts.mjs'
import en from '../../apps/ui/src/lib/locales/en.json' with { type: 'json' }
import ar from '../../apps/ui/src/lib/locales/ar.json' with { type: 'json' }

const root = resolve(import.meta.dirname, '../..')
const dist = resolve(root, 'apps/ui/dist')
const axe = readFileSync(new URL(import.meta.resolve('axe-core/axe.min.js')), 'utf8')
process.env.PLAYWRIGHT_BROWSERS_PATH ??= resolve(root, '.tools/playwright-browsers')
const { chromium, expect } = await import('@playwright/test')

async function measure(page, mode) {
  await injectTestScript(page, axe)
  for (const width of [1280, 390, 320]) {
    await page.setViewportSize({ width, height: width === 1280 ? 900 : width === 390 ? 844 : 640 })
    const metrics = await page.evaluate(async () => {
      await document.fonts.ready
      const { violations } = await window.axe.run(document, {
        runOnly: { type: 'tag', values: ['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa', 'wcag22aa'] },
      })
      const inputs = [...document.querySelectorAll('main input')]
      return {
        violations: violations.map(v => [v.id, v.nodes.map(n => n.target)]),
        overflow: document.documentElement.scrollWidth > innerWidth,
        scroll: Math.max(0, document.body.scrollHeight - innerHeight),
        input: Math.min(...inputs.map(el => el.offsetHeight)),
        target: Math.min(...Array.from(document.querySelectorAll('button, a'), el => Math.min(el.offsetWidth, el.offsetHeight))),
        labelGap: inputs.map(el => el.getBoundingClientRect().top - el.labels[0].getBoundingClientRect().bottom),
        fieldGap: getComputedStyle(document.querySelector('form')).rowGap,
        padding: getComputedStyle(document.querySelector('.ds-card')).paddingInlineStart,
      }
    })
    const label = `${mode} ${width}px`
    assert.deepEqual(metrics.violations, [], label)
    assert.equal(metrics.overflow, false, label)
    assert.ok(metrics.input >= 48, label)
    if (width <= 390) assert.ok(metrics.target >= 44, label)
    assert.deepEqual(metrics.labelGap, [8, 8], label)
    assert.equal(metrics.fieldGap, '16px', label)
    assert.equal(metrics.padding, width === 1280 ? '24px' : '16px', label)
    console.log(`${label} passed, scroll ${metrics.scroll}px`)
  }
}

async function signIn(browser, product, port, language, theme) {
  const surface = product.toLowerCase()
  const origin = `https://${surface}.invalid:${port}`
  const copy = language === 'ar' ? ar : en
  const context = await browser.newContext({ offline: true, serviceWorkers: 'block', colorScheme: theme })
  const unexpected = []
  const submissions = []
  const auth = {
    surface, entryPoint: surface, defaultLocale: language, offlineMode: false, mfaMode: 'optional',
    externalProviders: [{ id: 'example', label: 'Example' }],
    branding: { productName: 'Example', defaultTheme: theme, defaultDensity: 'comfortable' },
  }
  let session = null
  await context.routeWebSocket('**/*', socket => {
    if (!session || session.passwordChangeRequired || new URL(socket.url()).pathname !== '/api/ws') unexpected.push('socket')
  })
  await context.route('**/*', route => {
    const req = route.request()
    const { origin: host, pathname } = new URL(req.url())
    if (host === origin && req.method() === 'GET') {
      if (['/login', '/login/team-password', '/account/password'].includes(pathname)) {
        return route.fulfill({ path: resolve(dist, 'index.html') })
      }
      if (/^\/((assets|fonts\/plex)\/[\w.-]+\.(js|css|woff2|svg|png)|start\.js)$/.test(pathname)) {
        return route.fulfill({ path: resolve(dist, pathname.slice(1)) })
      }
      if (pathname === '/api/auth/context') return route.fulfill({ json: auth })
      if (pathname === '/api/auth/me') return route.fulfill(session ? { json: session } : { status: 401, json: {} })
      if (session && Object.hasOwn(headerAlertReplies, pathname)) return route.fulfill({ json: headerAlertReplies[pathname] })
      if (session && pathname === '/api/auth/ui-preferences') return route.fulfill({ json: {
        state: 'default', uiTheme: 'tools-grid', stylesheet: null, revision: 'offline',
        choices: [{ id: 'tools-grid' }, { id: 'standard' }],
      } })
    }
    if (host === origin && req.method() === 'POST' && pathname === '/api/auth/login') {
      submissions.push(Object.keys(req.postDataJSON()).sort())
      return route.fulfill({ status: 401, json: { message: 'Example rejection', mfaRequired: submissions.length === 2 } })
    }
    unexpected.push(req.method() + ' ' + pathname)
    return route.abort()
  })
  const page = await context.newPage()
  page.on('pageerror', () => unexpected.push('runtime error'))
  const username = page.locator('#login-username')
  const password = page.locator('#login-password')
  const toggle = page.locator('button[aria-controls="login-password"]')
  const submit = page.locator('form button[type="submit"]')
  const sample = crypto.randomUUID()
  const login = surface === 'xmail' ? 'member@example.invalid' : 'member'
  await page.goto(`${origin}/login?lang=${language}&theme=${theme}`)
  await expect(username).toBeFocused()
  await expect(page.locator('html')).toHaveAttribute('dir', language === 'ar' ? 'rtl' : 'ltr')
  await expect(page.locator('html')).toHaveAttribute('data-theme', theme)
  await expect(page.getByRole('heading', { level: 1 })).toHaveText(copy.auth.signInTitle.replace('{product}', product))
  await expect(page.locator('main a')).toHaveCount(surface === 'xmail' ? 0 : 1)
  await expect(username).toHaveAttribute('inputmode', surface === 'xmail' ? 'email' : 'text')
  await expect(username).toHaveAttribute('autocomplete', 'username')
  await expect(password).toHaveAttribute('autocomplete', 'current-password')
  await measure(page, `${product} ${language} ${theme}`)

  await username.press('Enter')
  await expect(username).toBeFocused()
  await expect(username).toHaveAccessibleDescription(surface === 'xmail' ? copy.auth.mailboxRequired : copy.auth.usernameRequired)
  await expect(password).toHaveAccessibleDescription(copy.auth.passwordPlaceholder)
  await username.fill(login)
  await expect(username).not.toHaveAttribute('aria-invalid', 'true')
  await username.press('Enter')
  await expect(password).toBeFocused()
  await password.fill(sample)
  await page.keyboard.press('Tab')
  await expect(toggle).toBeFocused()
  await toggle.click()
  await expect(password).toHaveAttribute('type', 'text')
  await password.focus()
  await toggle.click()
  await expect(password).toHaveAttribute('type', 'password')
  await toggle.press('Enter')
  await expect(password).toHaveAttribute('type', 'text')
  await expect(toggle).toHaveAccessibleName(copy.common.hidePassword)
  await toggle.press('Escape')
  await expect(password).toHaveAttribute('type', 'password')
  await toggle.press('Space')
  await expect(password).toHaveAttribute('type', 'text')
  await page.keyboard.press('Tab')
  await expect(submit).toBeFocused()
  await expect(password).toHaveAttribute('type', 'password')
  assert.deepEqual(submissions, [])
  await submit.press('Enter')
  await expect(page.getByRole('alert')).toContainText('Example rejection')
  await expect(page.locator('form > :focus')).toContainText(copy.auth.signInFailed)
  await expect(username).toHaveValue(login)
  await expect(password).toHaveValue('')
  assert.deepEqual(submissions, [['password', 'username']])

  if (surface === 'xpanel') {
    await password.fill(sample)
    await password.press('Enter')
    const otp = page.locator('input[name="totpCode"]')
    await expect(otp).toBeFocused()
    await expect(otp).toHaveAttribute('autocomplete', 'one-time-code')
    await otp.press('Enter')
    await expect(otp).toHaveAccessibleDescription(copy.auth.totpRequired)
    await page.getByRole('button', { name: copy.auth.useRecoveryCode }).click()
    const recovery = page.locator('input[name="recoveryCode"]')
    await expect(recovery).toBeFocused()
    await expect(recovery).toHaveAttribute('autocomplete', 'off')
    await expect(page.getByText(copy.auth.recoveryHint)).toBeVisible()
    await page.getByRole('button', { name: copy.auth.backToSignIn }).click()
    await expect(password).toBeFocused()
    await expect(password).toHaveValue('')
    await expect(username).toHaveValue(login)

    auth.supportEmail = 'help@example.test'
    auth.supportUrl = 'https://help.example.test/start'
    await page.goto(origin + '/login?external=failed&reason=untrusted-example')
    await expect(page.getByRole('link', { name: auth.supportEmail })).toHaveAttribute('href', 'mailto:' + auth.supportEmail)
    await expect(page.getByRole('link', { name: 'help.example.test/start' })).toHaveAttribute('href', auth.supportUrl)
    await expect(page.getByRole('alert')).toContainText(copy.auth.externalFailed)
    await expect(page.locator('body')).not.toContainText('untrusted-example')
    await page.goto(origin + '/login/team-password#token=' + crypto.randomUUID())
    const first = page.locator('input[name="password"]')
    const confirm = page.locator('input[name="confirmPassword"]')
    await first.fill(sample)
    await confirm.fill(crypto.randomUUID())
    await confirm.press('Enter')
    await expect(confirm).toBeFocused()
    await expect(confirm).toHaveAccessibleDescription(copy.auth.passwordMismatch)
    await confirm.fill(sample)
    await expect(confirm).not.toHaveAttribute('aria-invalid', 'true')

    for (const passwordChangeRequired of [true, false]) {
      session = {
        surface, entryPoint: surface, passwordChangeRequired,
        principal: { kind: 'user', id: 'member', username: login, login },
      }
      await page.goto(origin + '/account/password')
      const current = page.locator('input[name="currentPassword"]')
      await expect(current).toBeVisible()
      await expect(page.getByRole('main')).toHaveCount(1)
      await expect(page.getByText(passwordChangeRequired ? copy.auth.changePasswordSubtitle : copy.auth.changePasswordHint)).toBeVisible()
      await current.press('Enter')
      await expect(current).toBeFocused()
      await expect(current).toHaveAccessibleDescription(copy.auth.passwordPlaceholder)
      assert.equal(await page.evaluate(() => document.documentElement.scrollWidth > innerWidth), false)
    }
    assert.deepEqual(submissions, [['password', 'username'], ['password', 'username']])
  }
  assert.deepEqual(unexpected, [])
  await context.close()
}

// A file the network drops while the page opens: the page loads itself again, and stops when it never comes.
async function lostFile(browser, kind, drops) {
  const context = await browser.newContext({ serviceWorkers: 'block' })
  let dropped = 0
  let opened = 0
  await context.route('**/*', route => {
    const { pathname } = new URL(route.request().url())
    if (pathname === '/login') {
      opened++
      return route.fulfill({ path: resolve(dist, 'index.html') })
    }
    if (new RegExp(`^/assets/\\S+\\.${kind}$`).test(pathname) && dropped < drops) {
      dropped++
      return route.abort('internetdisconnected')
    }
    if (pathname.startsWith('/api/')) return route.fulfill({ status: 401, json: {} })
    return route.fulfill({ path: resolve(dist, pathname.slice(1)) })
  })
  const page = await context.newPage()
  await page.clock.install()
  await page.goto('https://xpanel.invalid:2083/login')
  // The pauses pass at once. A page that is being replaced refuses the call; the next round asks the new one.
  const pass = () => page.clock.runFor(10_000).catch(() => {})
  const ended = drops === Infinity
    ? async () => { await pass(); return opened >= 6 }
    : async () => { await pass(); return page.locator('#login-username').isVisible() }
  await expect.poll(ended, { timeout: 20_000 }).toBe(true)
  await page.waitForTimeout(1000)
  const settled = opened
  await page.waitForTimeout(1000)
  assert.equal(opened, settled, `${kind}: the page keeps loading itself`)
  // Besides the five tries, the started panel loads itself again for a stale build that misses the same file.
  if (drops === Infinity) assert.ok(opened <= 9, `${kind} never comes, page opened ${opened} times`)
  else assert.equal(opened, 2, `${kind} dropped ${dropped} times`)
  await context.close()
  console.log(`${kind} dropped ${dropped} times, page opened ${opened} times`)
}

const browser = await chromium.launch({ executablePath: chromium.executablePath() })
try {
  await lostFile(browser, 'js', 1)
  await lostFile(browser, 'css', 1)
  await lostFile(browser, 'css', Infinity)
  for (const [product, port] of [['xPanel', 2083], ['xWHM', 2087], ['xMail', 2096]]) {
    for (const language of ['en', 'ar']) {
      for (const theme of ['light', 'dark']) await signIn(browser, product, port, language, theme)
    }
  }
} finally {
  await browser.close()
}
