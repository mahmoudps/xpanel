// Exercise the compiled examples without a host, a real clipboard or any token issuance.
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { headerAlertReplies } from './fixtures/header-alerts.mjs'

const root = resolve(import.meta.dirname, '../..')
const dist = resolve(process.env.XPANEL_UI_DIST || resolve(root, 'apps/ui/dist'))
process.env.PLAYWRIGHT_BROWSERS_PATH ??= resolve(root, '.tools/playwright-browsers')
const { chromium, expect } = await import('@playwright/test')
const targets = [
  ['xmail', 'https://mail.invalid:2096', '/mail/settings/security', 'mailbox'],
  ['xpanel', 'https://panel.invalid:2083', '/security/account', 'user'],
  ['xwhm', 'https://whm.invalid:2087', '/whm/panel/api-tokens', 'root'],
  ['xmail', 'https://mail.invalid:2096', '/mail/settings/autoresponder', 'mailbox', 'vacation'],
  ['xmail', 'https://mail.invalid:2096', '/mail/settings/filters', 'mailbox', 'filters'],
  ['xpanel', 'https://panel.invalid:2083', '/email/filters', 'user', 'filters'],
  ['xpanel', 'https://panel.invalid:2083', '/files/directory-privacy', 'user', 'directives'],
]

function responsesFor(surface, role, language, theme, ui) {
  const admin = surface === 'xwhm'
  const mail = surface === 'xmail'
  const mailbox = mail ? 'demo@example.invalid' : null
  const auth = { surface, entryPoint: surface, mfaMode: 'disabled' }
  const responses = {
    ...headerAlertReplies,
    '/api/auth/context': {
      ...auth, defaultLocale: language, externalProviders: [], offlineMode: false,
      branding: { productName: admin ? 'xWHM' : mail ? 'xMail' : 'xPanel', defaultTheme: theme, defaultDensity: 'comfortable' },
    },
    '/api/auth/me': {
      ...auth, mailbox, home: admin ? '/whm' : mail ? '/mail' : '/home',
      principal: { kind: admin ? 'root' : 'user', id: 'demo', accountId: 'demo', username: 'demo', login: 'demo' },
      personalPreferences: { locale: language }, adminPreferences: { language, theme, density: 'comfortable' },
    },
    '/api/auth/ui-preferences': { state: 'saved', uiTheme: ui, stylesheet: null, revision: 'offline' },
    '/api/auth/api-tokens': { role, resources: [], tokens: [] },
  }
  if (mail) responses['/api/webmail/security'] = {
    mailbox, mfaMode: 'disabled', totpEnabled: false, enrolled: false,
    secondFactor: { protects: 'xmail-sign-in', mailProtocols: 'password', appPasswords: false },
  }
  if (surface === 'xpanel') {
    responses['/api/account/security/summary'] = {
      accountSecuritySummary: { activeSessions: 1, apiTokens: 0, sshKeys: null, totpEnabled: false },
      authPersonal: {
        state: 'ready', username: 'demo', canReadSessions: true, canReadSshKeys: false,
        canReadApiTokens: true, canManageApiTokens: true, canRevokeSessions: false, canChangePassword: false,
      },
    }
    responses['/api/auth/sessions'] = { sessions: [] }
  }
  return responses
}

function previewData(responses, surface, preview) {
  const comment = '# Verify exact text and whitespace, including long lines inside the preview.'
  if (preview === 'directives') {
    const directives = [comment, 'AuthType Basic', 'Require valid-user']
    responses['/api/web-features/demo/directory-privacy'] = {
      context: { accountId: 'demo', username: 'demo' },
      roots: [], capabilities: { canSave: true, reason: null }, application: { status: 'read' },
      directories: [{ path: 'public_html/private', enabled: true, authName: 'Restricted', users: [],
        revision: 'offline', conflict: null, directives, url: null }],
    }
    responses['/api/account/leech-protection'] = { capabilities: { canSave: true }, folders: [], limit: 1 }
    return directives.join('\n')
  }
  const vacation = preview === 'vacation'
  const compiledSieve = comment + '\n' + (vacation ? 'require "vacation";\nvacation "Away";' : 'if true {\n  keep;\n}') + '\n'
  if (vacation) {
    responses['/api/webmail/vacation'] = {
      revision: 'offline', application: { state: 'applied', reason: null },
      vacation: { enabled: true, subject: 'Away', body: 'Away', htmlBody: '', startDate: null, endDate: null,
        replyIntervalHours: 24, compiledSieve },
    }
  } else {
    responses['/api/service-users'] = { serviceUsers: [] }
    responses[surface === 'xmail' ? '/api/webmail/filters' : '/api/mail/filters'] = {
      filters: [], revision: 'offline', compilation: { status: 'ready' }, compiledSieve,
    }
  }
  return compiledSieve
}

// Keep only the number of attempts and the outcome of exact, untrimmed comparisons.
function mockClipboard() {
  const probe = window.copyProbe = { attempts: 0, index: -1, denied: false, exact: true }
  Object.defineProperty(navigator, 'clipboard', { value: {
    async writeText(text) {
      probe.attempts++
      const current = document.querySelectorAll('section[data-code-block]')[probe.index]
      probe.exact &&= Boolean(current) && text === current.querySelector('pre code').textContent
      if (probe.denied) throw new DOMException('Clipboard access denied', 'NotAllowedError')
    },
  } })
}

async function checkLayout(page, width) {
  await page.setViewportSize({ width, height: width < 960 ? 844 : 900 })
  const result = await page.evaluate(async () => {
    await document.fonts.ready
    const blocks = [...document.querySelectorAll('section[data-code-block]')]
    const inside = el => {
      const box = el.getBoundingClientRect()
      return box.width > 0 && box.left >= -1 && box.right <= innerWidth + 1
    }
    let scrollable = 0
    for (const block of blocks) {
      const pre = block.querySelector('pre')
      const code = pre.querySelector('code')
      if (!inside(block) || !inside(pre) || !inside(block.querySelector('button'))) return 'block outside viewport'
      if (block.dir !== 'ltr' || code.lang !== 'en' || pre.tabIndex !== 0) return 'language, direction or keyboard focus'
      for (const el of [pre, code]) {
        const style = getComputedStyle(el)
        if (style.direction !== 'ltr' || !['left', 'start'].includes(style.textAlign)) return 'code alignment'
      }
      if (!code.textContent.trim() || /[\u0600-\u06ff]/u.test(code.textContent)) return 'localized or empty sample'
      if (pre.scrollWidth > pre.clientWidth + 1) {
        if (!['auto', 'scroll'].includes(getComputedStyle(pre).overflowX)) return 'clipped sample'
        pre.scrollLeft = 1
        if (pre.scrollLeft > 0) scrollable++
        pre.scrollLeft = 0
      }
    }
    if (innerWidth <= 390 && !scrollable) return 'long lines must scroll within the sample'
    return document.documentElement.scrollWidth > innerWidth + 1 ? 'document overflow' : 'ok'
  })
  assert.equal(result, 'ok', width + 'px: ' + result)
}

async function checkExamples(browser, [surface, origin, path, role, preview], language, ui, theme) {
  const locale = JSON.parse(readFileSync(resolve(root, 'apps/ui/src/lib/locales', language + '.json'), 'utf8'))
  const strings = locale.apiAccess
  const responses = responsesFor(surface, role, language, theme, ui)
  const source = preview && previewData(responses, surface, preview)
  const context = await browser.newContext({
    offline: true, serviceWorkers: 'block', reducedMotion: 'reduce', colorScheme: theme,
    locale: language, viewport: { width: 320, height: 844 },
  })
  const unexpected = []
  let requests = 0
  try {
    await context.addInitScript(mockClipboard)
    await context.routeWebSocket('**/*', socket => {
      const url = new URL(socket.url())
      if (url.origin !== origin.replace('https:', 'wss:') || url.pathname !== '/api/ws') unexpected.push('socket')
    })
    await context.route('**/*', route => {
      // The header's alerts read themselves again every 30 seconds while the page is offline.
      if (!Object.hasOwn(headerAlertReplies, new URL(route.request().url()).pathname)) requests++
      const req = route.request()
      const url = new URL(req.url())
      if (req.method() === 'GET' && url.origin === origin) {
        if (url.pathname === path) return route.fulfill({ path: resolve(dist, 'index.html') })
        if (/^\/((assets|fonts\/plex)\/[\w.-]+\.(js|css|woff2|svg|png)|start\.js)$/.test(url.pathname)) {
          return route.fulfill({ path: resolve(dist, url.pathname.slice(1)) })
        }
        if (Object.hasOwn(responses, url.pathname)) return route.fulfill({ json: responses[url.pathname] })
      }
      unexpected.push(url.origin !== origin ? 'external request' : 'unexpected ' + req.method())
      return route.abort()
    })
    const page = await context.newPage()
    page.setDefaultTimeout(5000)
    page.on('pageerror', () => unexpected.push('uncaught exception'))
    await page.goto(origin + path + '?ui=' + ui)
    await expect(page.locator('html')).toHaveAttribute('dir', language === 'ar' ? 'rtl' : 'ltr')
    await expect(page.locator('html')).toHaveAttribute('data-theme', theme)
    if (preview === 'directives') {
      await page.getByRole('button', { name: '.htaccess', exact: true }).click()
    } else if (preview) {
      await page.locator('.ds-page-head').getByRole('button', { name: locale.common.moreActions }).click()
      await page.getByRole('menuitem', { name: /Sieve/ }).click()
    } else if (surface !== 'xwhm') {
      await page.getByRole('tab', { name: strings.title }).click()
    }
    const blocks = page.locator('section[data-code-block]')
    const count = preview ? 1 : surface === 'xmail' ? 3 : 4
    await expect(blocks).toHaveCount(count)
    const examples = blocks.locator('pre code')
    if (source) {
      assert.equal(await examples.textContent(), source)
    } else {
      for (const fragment of ['curl ', 'access.get', 'mcpServers']) {
        await expect(examples.filter({ hasText: fragment })).toHaveCount(1)
      }
      await expect(examples.filter({ hasText: 'xpanel-mcp ' })).toHaveCount(count - 3)
    }
    await checkLayout(page, 320)
    let attempts = 0
    async function copy(index, denied, keyboard) {
      const block = blocks.nth(index)
      const button = block.locator('button')
      await expect(button).toBeVisible()
      await expect(button).toContainText(strings.copy)
      await block.locator('pre').focus()
      await expect(block.locator('pre')).toBeFocused()
      assert.equal(await page.evaluate(() => window.copyProbe.attempts), attempts)
      const before = requests
      await page.evaluate(params => Object.assign(window.copyProbe, params), { index, denied })
      if (keyboard) await button.press('Enter')
      else await button.click()
      const outcome = block.getByRole(denied ? 'alert' : 'status')
      await expect(outcome).toHaveText(denied ? strings.copyFailed : strings.copied)
      if (denied) {
        await expect(outcome).toBeVisible()
        await expect(block.getByRole('status')).toBeEmpty()
      } else {
        await expect(button).toHaveText(strings.copied)
        await expect(block.getByRole('alert')).toHaveCount(0)
      }
      const measured = await page.evaluate(() => window.copyProbe)
      assert.equal(measured.attempts, ++attempts)
      assert.equal(measured.exact, true, 'Copy must preserve all lines, spaces and punctuation')
      assert.equal(requests, before, 'Copy must stay local')
    }
    await copy(0, true, false)
    await copy(0, false, true)
    await checkLayout(page, 390)
    await checkLayout(page, 1280)
    for (let index = 1; index < count; index++) await copy(index, false, false)
    assert.deepEqual(unexpected, [])
    console.log('Code samples passed', surface, preview ?? 'api', language, ui, theme)
  } finally {
    await context.close()
  }
}

const browser = await chromium.launch({ headless: true, executablePath: chromium.executablePath() })
try {
  for (const target of targets) {
    for (const language of ['en', 'ar']) {
      await checkExamples(browser, target, language, 'standard', 'light')
      await checkExamples(browser, target, language, 'tools-grid', 'dark')
    }
  }
} finally {
  await browser.close()
}
