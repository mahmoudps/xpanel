// Add, use and remove a passkey on each surface with the browser's virtual device; no server.
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { injectTestScript } from '../browser/csp-violations.mjs'
import { headerAlertReplies } from './fixtures/header-alerts.mjs'
import { completeReply } from './fixtures/reply-data.mjs'

const root = resolve(import.meta.dirname, '../..')
const dist = resolve(root, 'apps/ui/dist')
const words = language => JSON.parse(readFileSync(resolve(root, `apps/ui/src/lib/locales/signInSecurity/${language}.json`), 'utf8'))
const axe = readFileSync(new URL(import.meta.resolve('axe-core/axe.min.js')), 'utf8')
process.env.PLAYWRIGHT_BROWSERS_PATH ??= resolve(root, '.tools/playwright-browsers')
const { chromium, expect } = await import('@playwright/test')
const PAGES = {
  xwhm: { port: 2087, kind: 'root', page: '/whm/preferences' },
  xpanel: { port: 2083, kind: 'user', page: '/security/account', tab: true },
  xmail: { port: 2096, kind: 'mailbox', page: '/mail/settings/security', tab: true },
}
const challenge = () => Buffer.from(crypto.getRandomValues(new Uint8Array(32))).toString('base64url')

async function check(browser, surface, language, theme, width) {
  const { port, kind, page: home, tab } = PAGES[surface]
  const host = `${surface}.invalid`
  const origin = `https://${host}:${port}`
  const t = words(language)
  const text = (key, name) => t[key].replace('{name}', name)
  const context = await browser.newContext({ offline: true, serviceWorkers: 'block', colorScheme: theme, viewport: { width, height: 900 } })
  const auth = { surface, entryPoint: surface, mfaMode: 'optional' }
  const shown = { ...auth, defaultLocale: language, externalProviders: [], passkeys: true, publicOrigin: origin, offlineMode: false,
    branding: { productName: 'Example', defaultTheme: theme, defaultDensity: 'comfortable' } }
  const mailbox = 'member@example.test'
  // Who signs in with a code as well is asked for one here too.
  const secondFactor = surface === 'xpanel'
  const me = { ...auth, ...(kind === 'mailbox' ? { mailbox, home: '/mail' } : {}), principal: { kind: kind === 'root' ? 'root' : 'user', id: 'member', username: 'member', login: 'member' }, adminPreferences: { language, theme, density: 'comfortable' } }
  const errors = []
  const sent = []
  let session = me
  let passkeys = []
  const answers = {
    'POST /api/auth/passkeys/start': body => {
      assert.deepEqual(body, { currentPassword: 'a sample password', ...(secondFactor && { totpCode: '123456' }) })
      return { publicKey: {
        rp: { id: host, name: 'Example' }, user: { id: challenge(), name: 'member', displayName: 'member' }, challenge: challenge(),
        pubKeyCredParams: [{ type: 'public-key', alg: -7 }], timeout: 60_000,
        authenticatorSelection: { residentKey: 'required', requireResidentKey: true, userVerification: 'required' },
      } }
    },
    'POST /api/auth/passkeys/finish': body => {
      assert.equal(body.name, 'My phone')
      assert.ok(body.credential.response.attestationObject && body.credential.response.clientDataJSON)
      passkeys = [{ id: 'one', name: body.name, host, createdAt: '2026-01-02T00:00:00Z', lastUsedAt: null }]
      return { passkey: passkeys[0] }
    },
    'DELETE /api/auth/passkeys/one': () => { passkeys = []; return { ok: true } },
    'POST /api/auth/passkeys/sign-in': () => ({ publicKey: { challenge: challenge(), rpId: host, timeout: 60_000, userVerification: 'required', allowCredentials: [] } }),
    'POST /api/auth/passkeys/confirm': () => ({ publicKey: { challenge: challenge(), rpId: host, timeout: 60_000, userVerification: 'required' } }),
    'POST /api/auth/login': body => {
      assert.deepEqual(Object.keys(body), ['passkey'])
      assert.ok(body.passkey.response.signature && body.passkey.response.userHandle)
      session = me
      return { ...me, ok: true, csrfToken: 'x' }
    },
    'POST /api/server/terminal': body => {
      assert.deepEqual(Object.keys(body), ['passkey'])
      assert.ok(body.passkey.response.signature)
      return { ticket: { ticket: 'x', expiresAt: '2026-01-02T00:00:00Z' } }
    },
  }
  try {
    await context.routeWebSocket('**/*', () => {})
    await context.route('**/*', route => {
      const request = route.request()
      const url = new URL(request.url())
      if (url.origin !== origin) return route.abort()
      if (/^\/((assets|fonts\/plex)\/[\w.-]+|start\.js)$/.test(url.pathname)) return route.fulfill({ path: resolve(dist, url.pathname.slice(1)) })
      if (!url.pathname.startsWith('/api/')) return route.fulfill({ path: resolve(dist, 'index.html') })
      const call = `${request.method()} ${url.pathname}`
      if (answers[call]) {
        sent.push(call)
        return route.fulfill({ json: answers[call](request.postDataJSON()) })
      }
      if (call === 'GET /api/auth/context') return route.fulfill({ json: shown })
      if (call === 'GET /api/auth/me') return route.fulfill(session ? { json: session } : { status: 401, json: {} })
      if (call === 'GET /api/auth/ui-preferences') return route.fulfill({ json: { state: 'default', uiTheme: 'tools-grid', stylesheet: null, revision: 'offline' } })
      if (call === 'GET /api/auth/passkeys') return route.fulfill({ json: { available: true, host, limit: 10, secondFactor, passkeys } })
      if (call === 'GET /api/webmail/security') return route.fulfill({ json: {
        mailbox, mfaMode: 'optional', totpEnabled: false, enrolled: false, secondFactor: { protects: 'webmail', mailProtocols: 'password', appPasswords: false },
      } })
      if (url.pathname === '/api/webmail/context') return route.fulfill({ json: { mailbox, vacationEnabled: false, sieveRules: null, folderCounts: [], preferences: { messagesPerPage: 25, dateFormat: 'utc' } } })
      if (url.pathname === '/api/webmail/folders') return route.fulfill({ json: { mailbox, folders: [] } })
      if (call === 'GET /api/server/terminal') return route.fulfill({ json: {
        capability: { reauthentication: 'required', secondFactor: 'not_enrolled', audit: 'enabled' }, session: { open: false },
        execution: { state: 'available', idleTimeoutSeconds: 900, absoluteTimeoutSeconds: 3600, maxInputBytes: 4096 },
      } })
      if (Object.hasOwn(headerAlertReplies, url.pathname)) return route.fulfill({ json: headerAlertReplies[url.pathname] })
      const json = request.method() === 'GET' ? completeReply(surface, url.pathname + url.search, undefined, { mode: 'short', now: Date.now() }) : undefined
      return json === undefined ? route.fulfill({ status: 404, json: {} }) : route.fulfill({ json })
    })
    const page = await context.newPage()
    page.on('pageerror', error => errors.push(error.message))
    const device = await context.newCDPSession(page)
    await device.send('WebAuthn.enable')
    const { authenticatorId } = await device.send('WebAuthn.addVirtualAuthenticator', { options: {
      protocol: 'ctap2', transport: 'internal', hasResidentKey: true, hasUserVerification: true, isUserVerified: true, automaticPresenceSimulation: true,
    } })
    const verified = yes => device.send('WebAuthn.setUserVerified', { authenticatorId, isUserVerified: yes })
    const sound = async (where) => {
      await injectTestScript(page, axe)
      const { bad, wide } = await page.evaluate(async () => ({
        bad: (await window.axe.run(document, { runOnly: { type: 'tag', values: ['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa', 'wcag22aa'] } })).violations.map(v => [v.id, v.nodes.map(n => n.target)]),
        wide: document.documentElement.scrollWidth > innerWidth,
      }))
      assert.deepEqual(bad, [], where)
      assert.equal(wide, false, where)
    }
    const open = async () => {
      await page.goto(origin + home)
      if (tab) await page.getByRole('tab', { name: t.passkeys, exact: true }).click()
    }

    await open()
    await expect(page.getByText(t.noPasskeys)).toBeVisible()
    await page.getByRole('button', { name: t.addPasskey }).click()
    const dialog = page.getByRole('dialog')
    await dialog.getByLabel(t.passkeyName).fill('My phone')
    await dialog.locator('input[type="password"]').fill('a sample password')
    const code = dialog.locator('input[autocomplete="one-time-code"]')
    await expect(code).toHaveCount(secondFactor ? 1 : 0)
    if (secondFactor) await code.fill('123456')
    await sound('adding')
    // The person does not confirm on the device: nothing is saved, and the dialog says so.
    await verified(false)
    await dialog.getByRole('button', { name: t.continue }).click()
    await expect(dialog.getByRole('alert')).toContainText(t.passkeyNotGiven)
    assert.deepEqual(passkeys, [])
    await verified(true)
    await dialog.getByRole('button', { name: t.continue }).click()
    await expect(dialog).toHaveCount(0)
    await expect(page.getByText('My phone')).toBeVisible()
    await sound('the list')

    if (surface === 'xwhm') {
      await page.goto(`${origin}/whm/server/terminal`)
      const { terminal } = JSON.parse(readFileSync(resolve(root, `apps/ui/src/lib/locales/xwhmServer/${language}.json`), 'utf8'))
      await page.getByRole('button', { name: terminal.confirmWithPasskey }).click()
      await expect.poll(() => sent.at(-1)).toBe('POST /api/server/terminal')
    }

    session = null
    await page.goto(`${origin}/login`)
    const signIn = page.getByRole('button', { name: t.passkeySignIn })
    await sound('the sign-in page')
    await verified(false)
    await signIn.click()
    await expect.poll(() => sent.at(-1)).toBe('POST /api/auth/passkeys/sign-in')
    await expect(signIn).toBeEnabled()
    assert.ok(!sent.includes('POST /api/auth/login'))
    await verified(true)
    await signIn.click()
    await page.waitForURL(url => url.pathname !== '/login')
    assert.equal(sent.at(-1), 'POST /api/auth/login')

    await open()
    await page.getByRole('button', { name: text('removePasskeyName', 'My phone') }).click()
    await expect(page.getByRole('alertdialog').or(page.getByRole('dialog'))).toContainText(t.removePasskeyEffect)
    await page.getByRole('alertdialog').or(page.getByRole('dialog')).getByRole('button', { name: t.removePasskey, exact: true }).click()
    await expect(page.getByText(t.noPasskeys)).toBeVisible()
    assert.deepEqual(errors, [])
    console.log(`${surface} ${language} ${theme} ${width}px passed`)
  } finally {
    await context.close()
  }
}

const browser = await chromium.launch()
try {
  for (const surface of Object.keys(PAGES)) {
    await Promise.all([check(browser, surface, 'en', 'light', 1280), check(browser, surface, 'ar', 'dark', 390)])
  }
} finally {
  await browser.close()
}
