import { readFileSync } from 'node:fs'
import { request as httpRequest } from 'node:http'
import { fileURLToPath } from 'node:url'
import { createBrowserFixture } from './fixture.mjs'
import { injectTestScript, recordCspViolations } from './csp-violations.mjs'

const loginForm = '[data-login-form="true"]'

export async function runBrowserAcceptance({ chromium, expect }) {
  const browser = await chromium.launch({ headless: true, executablePath: chromium.executablePath(), timeout: 20000 })
  const outcomes = []
  const axeSource = readFileSync(fileURLToPath(import.meta.resolve('axe-core/axe.min.js')), 'utf8')

  async function scenario(id, title, action, options = {}) {
    const outcome = { id, title, status: 'running', observations: [] }
    const started = Date.now()
    let panel
    let context
    let lastStep = 'fixture'
    const pageErrors = []
    const cspViolations = []
    const record = (step, observation = {}) => { lastStep = step; outcome.observations.push({ step, ...observation }) }
    try {
      panel = await createBrowserFixture()
      context = await browser.newContext({ viewport: options.mobile ? { width: 390, height: 844 } : { width: 1280, height: 900 } })
      const page = await context.newPage()
      await recordCspViolations(page, cspViolations)
      page.setDefaultTimeout(10000)
      page.setDefaultNavigationTimeout(15000)
      page.on('pageerror', error => pageErrors.push(error.name))
      await action({ page, panel, context, record })
      record('served_javascript', { page_errors: pageErrors.length })
      expect(pageErrors, 'Served JavaScript must execute without browser exceptions').toEqual([])
      record('content_security_policy', { violations: cspViolations.length })
      expect(cspViolations, 'Served pages must run under their Content-Security-Policy without a violation').toEqual([])
      outcome.status = 'passed'
    } catch (error) {
      // Locator errors, DOM snapshots, request bodies, traces and screenshots can contain credentials.
      // Persist only controlled observations, never Playwright's raw error or page content.
      outcome.status = 'failed'
      outcome.failure = { step: lastStep, error_kind: error?.name ?? 'Error', ...(typeof error?.matcherResult?.name === 'string' ? { assertion: error.matcherResult.name } : {}) }
    } finally {
      await context?.close()
      await panel?.close()
      outcome.page_errors = pageErrors
      outcome.csp_violations = cspViolations
      outcome.duration_ms = Date.now() - started
      outcomes.push(outcome)
    }
  }

  async function submit(page, form, endpoint, record) {
    const [response] = await Promise.all([
      page.waitForResponse(response => new URL(response.url()).pathname === endpoint && response.request().method() === 'POST'),
      page.locator(`${form} button[type="submit"]`).click(),
    ])
    record(endpoint, { status: response.status(), json_request: response.request().headers()['content-type']?.includes('application/json') === true })
    expect(response.request().headers()['content-type']).toContain('application/json')
    return response
  }

  async function login(page, username, password, record) {
    await page.locator('#login-username').waitFor({ state: 'visible' })
    await page.locator('#login-username').fill(username)
    await page.locator('#login-password').fill(password)
    return submit(page, loginForm, '/api/auth/login', record)
  }

  async function accessibility(page, record) {
    await injectTestScript(page, axeSource)
    await page.evaluate(async () => {
      await document.fonts.ready
      // An endless animation, such as a loading pulse, never finishes: wait only for the ones that end.
      await Promise.all(document.getAnimations().filter(a => a.effect?.getComputedTiming().iterations !== Infinity).map(a => a.finished.catch(() => {})))
    })
    const results = await page.evaluate(() => window.axe.run(document, { runOnly: { type: 'tag', values: ['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa', 'wcag22aa'] } }))
    const violations = results.violations.filter(item => item.impact === 'critical' || item.impact === 'serious').map(item => ({ id: item.id, impact: item.impact, count: item.nodes.length, targets: item.nodes.slice(0, 3).map(node => `${node.target.join(' ')}: ${node.failureSummary ?? ''}`) }))
    record('accessibility', { serious_or_critical: violations })
    expect(violations, 'Automated axe-core checks must find no serious or critical WCAG 2.2 AA violations').toEqual([])
  }

  try {
    for (const locale of ['en', 'ar']) {
      await scenario(`BR-LOGIN-${locale.toUpperCase()}`, `JSON login failure remains inline and localized (${locale})`, async ({ page, panel, record }) => {
        await page.goto(`${panel.whmBaseUrl}/whm?lang=${locale}`)
        await page.waitForURL(url => url.pathname === '/login')
        record('unauthenticated_redirect', { path: new URL(page.url()).pathname })
        await page.goto(`${panel.whmBaseUrl}/login?lang=${locale}`)
        await page.locator(loginForm).waitFor({ state: 'visible' })
        const response = await login(page, 'root', 'IncorrectBrowserFixturePassword!', record)
        expect(response.status()).toBe(401)
        const alert = page.locator(`${loginForm} [role="alert"]`)
        await expect(alert).toBeVisible()
        expect(new URL(page.url()).pathname).toBe('/login')
        const errorText = await alert.innerText()
        record('inline_login_error', { non_empty: errorText.trim().length > 0 })
        expect(errorText.trim().length).toBeGreaterThan(0)
        if (locale === 'ar') {
          expect(await page.locator('html').getAttribute('dir')).toBe('rtl')
          expect(await page.locator('html').getAttribute('lang')).toBe('ar')
          const alignment = await page.locator('#login-username').evaluate(input => {
            const labelRect = document.querySelector('label[for="login-username"]')?.getBoundingClientRect()
            const inputRect = input.getBoundingClientRect()
            return {
              hasLabel: Boolean(labelRect),
              labelAboveInput: labelRect ? labelRect.bottom <= inputRect.top : false,
              rightAlignedGap: labelRect ? Math.abs(labelRect.right - inputRect.right) : 999,
            }
          })
          record('rtl_field_alignment', alignment)
          expect(alignment.hasLabel).toBe(true)
          expect(alignment.labelAboveInput).toBe(true)
          expect(alignment.rightAlignedGap).toBeLessThan(8)
        } else {
          const button = page.locator(`${loginForm} button[type="submit"]`)
          const box = await button.boundingBox()
          record('login_button_hit_area', { height: box?.height ?? 0 })
          expect(box?.height ?? 0).toBeGreaterThanOrEqual(44)
        }
        await accessibility(page, record)
      })
    }

    await scenario('BR-ROOT-BOOTSTRAP', 'Root changes the bootstrap password, enters the SPA workspace, enforces CSRF, and signs out', async ({ page, panel, context, record }) => {
      const bootstrap = await panel.rootState()
      record('initial_root_state', bootstrap)
      expect(bootstrap).toEqual({ exists: true, force_password_change: true, mfa_enabled: false })
      await page.goto(`${panel.whmBaseUrl}/login`)
      expect((await login(page, 'root', panel.rootPassword, record)).status()).toBe(200)
      await page.waitForURL(url => url.pathname === '/account/password')
      await page.locator('input[autocomplete="current-password"]').fill(panel.rootPassword)
      const newPasswordInputs = page.locator('input[autocomplete="new-password"]')
      await newPasswordInputs.nth(0).fill(panel.replacementPassword)
      await newPasswordInputs.nth(1).fill(panel.replacementPassword)
      expect((await submit(page, 'form.ds-form', '/api/auth/change-password', record)).status()).toBe(200)
      await page.waitForURL(url => url.pathname === '/login')
      expect((await login(page, 'root', panel.replacementPassword, record)).status()).toBe(200)
      await page.waitForURL(url => url.pathname === '/home' || url.pathname === '/whm')
      // The URL changes before the shell renders; scan and use the workspace, not its loading skeleton.
      await page.locator('header.tg-header, header[data-topbar="true"]').first().waitFor({ state: 'visible' })
      record('root_workspace_loaded', { path: new URL(page.url()).pathname })

      const sessionCookies = (await context.cookies()).filter(cookie => cookie.name.endsWith('xwhm_session'))
      record('session_cookie', { count: sessionCookies.length, http_only: sessionCookies[0]?.httpOnly, same_site: sessionCookies[0]?.sameSite })
      expect(sessionCookies.length).toBe(1)
      expect(sessionCookies[0].httpOnly).toBe(true)
      expect(sessionCookies[0].sameSite).toBe('Strict')

      const before = (await panel.store.listFeatureLists()).length
      const csrf = await page.evaluate(async () => (await fetch('/api/feature-lists', {
        method: 'POST',
        headers: { 'content-type': 'application/json', 'x-xpanel-csrf': 'invalid-browser-csrf' },
        body: JSON.stringify({ name: 'Must remain absent', ownerId: null, disabled: [] }),
      })).status)
      record('invalid_csrf', { status: csrf })
      expect(csrf).toBe(403)
      expect((await panel.store.listFeatureLists()).length).toBe(before)

      await accessibility(page, record)

      record('command_palette_open', {})
      await page.keyboard.press('Control+k')
      const palette = page.locator('[role="dialog"]')
      await palette.waitFor({ state: 'visible' })
      record('command_palette_sign_out', {})
      await palette.locator('input[type="text"]').fill('Sign out')
      const [logout] = await Promise.all([
        page.waitForResponse(response => new URL(response.url()).pathname === '/api/auth/logout' && response.request().method() === 'POST'),
        palette.locator('[role="listbox"] [role="option"]').first().click(),
      ])
      record('ui_logout', { status: logout.status() })
      expect(logout.status()).toBe(200)
      record('signed_out_redirect', {})
      await page.waitForURL(url => url.pathname === '/login')
      expect(await page.evaluate(async () => (await fetch('/api/auth/me')).status)).toBe(401)
    })

    await scenario('BR-OWNER-SCOPE', 'An account owner signs in through the SPA and cannot access administrative server APIs', async ({ page, panel, record }) => {
      await page.goto(`${panel.baseUrl}/login?lang=ar`)
      expect((await login(page, 'browserowner', panel.ownerPassword, record)).status()).toBe(200)
      await page.waitForURL(url => url.pathname === '/home')
      record('owner_workspace_loaded', { path: new URL(page.url()).pathname })
      const owner = await panel.store.getAccountByUsername('browserowner')
      expect(owner, 'The authenticated owner account is persisted').not.toBeNull()
      await expect(page.locator('#main-content')).toBeVisible()
      await expect(page.locator('#main-content').getByText(owner.primaryDomain).first()).toBeVisible()
      const adminStatus = await page.evaluate(async () => (await fetch('/api/server/overview')).status)
      record('owner_admin_api_denied', { status: adminStatus })
      expect([403, 404]).toContain(adminStatus)
      await accessibility(page, record)
    })

    await scenario('BR-ASSETS-AND-SURFACES', 'Built SPA assets serve with strict MIME/nosniff headers, reject traversal, and enforce API auth guards', async ({ page, panel, record }) => {
      const indexRes = await page.request.get(`${panel.baseUrl}/`)
      expect(indexRes.status()).toBe(200)
      expect(indexRes.headers()['content-type']).toContain('text/html')
      expect(indexRes.headers()['content-security-policy']).toContain("script-src 'self'")
      const html = await indexRes.text()
      const jsMatch = /src="(\/assets\/[^"]+\.js)"/.exec(html)
      expect(jsMatch, 'Built SPA HTML must reference a bundled /assets/*.js entrypoint').not.toBeNull()
      const bundleRes = await page.request.get(`${panel.baseUrl}${jsMatch[1]}`)
      record('static_assets_served', {
        status: bundleRes.status(),
        ct: bundleRes.headers()['content-type'],
        nosniff: bundleRes.headers()['x-content-type-options'],
      })
      expect(bundleRes.status()).toBe(200)
      expect(bundleRes.headers()['content-type']).toContain('javascript')
      expect(bundleRes.headers()['x-content-type-options']).toBe('nosniff')
      expect((await bundleRes.text()).length).toBeGreaterThan(64)

      const missingAsset = await page.request.get(`${panel.baseUrl}/assets/nonexistent-bundle.js`)
      const baseParsed = new URL(panel.baseUrl)
      const traversalStatus = await new Promise((resolveStatus, rejectStatus) => {
        const req = httpRequest(
          { hostname: baseParsed.hostname, port: baseParsed.port, path: '/assets/%2e%2e/package.json', method: 'GET' },
          res => {
            res.resume()
            resolveStatus(res.statusCode ?? 0)
          },
        )
        req.on('error', rejectStatus)
        req.end()
      })
      const unauthMe = await page.request.get(`${panel.baseUrl}/api/auth/me`)
      record('static_asset_denials', { missing_status: missingAsset.status(), traversal_status: traversalStatus, unauth_me: unauthMe.status() })
      expect(missingAsset.status()).toBe(404)
      expect([400, 403, 404]).toContain(traversalStatus)
      expect(unauthMe.status()).toBe(401)
    })

    await scenario('BR-RTL-BILINGUAL-UX', 'Arabic RTL surfaces enforce zero horizontal overflow at 1440x900 and 360x800, ASCII 0-9 digits, LTR technical isolation, and keyboard focus', async ({ page, panel, record }) => {
      await page.setViewportSize({ width: 1440, height: 900 })
      await page.goto(`${panel.baseUrl}/login?lang=ar`)
      expect((await login(page, 'browserowner', panel.ownerPassword, record)).status()).toBe(200)
      await page.waitForURL(url => url.pathname === '/home')
      await page.locator('#main-content').waitFor({ state: 'visible' })

      for (const vp of [{ width: 1440, height: 900, label: 'desktop_1440' }, { width: 360, height: 800, label: 'mobile_360' }]) {
        await page.setViewportSize({ width: vp.width, height: vp.height })
        const metrics = await page.evaluate(() => {
          const html = document.documentElement
          const easternDigits = /[\u0660-\u0669\u06f0-\u06f9]/.test(document.body.innerText)
          const ltrNodes = [...document.querySelectorAll('bdi[dir="ltr"], [dir="ltr"], code')].slice(0, 10)
          const allLtrComputed = ltrNodes.every(el => getComputedStyle(el).direction === 'ltr')
          return {
            dir: html.getAttribute('dir'),
            lang: html.getAttribute('lang'),
            innerWidth: window.innerWidth,
            scrollWidth: html.scrollWidth,
            easternDigits,
            ltrNodeCount: ltrNodes.length,
            allLtrComputed,
          }
        })
        record(`rtl_geometry_${vp.label}`, metrics)
        expect(metrics.dir).toBe('rtl')
        expect(metrics.lang).toBe('ar')
        expect(metrics.scrollWidth).toBeLessThanOrEqual(metrics.innerWidth + 1)
        expect(metrics.easternDigits).toBe(false)
        expect(metrics.allLtrComputed).toBe(true)
      }

      await page.keyboard.press('Tab')
      const focusedTag = await page.evaluate(() => document.activeElement?.tagName ?? 'NONE')
      record('keyboard_tab_focus', { focused_tag: focusedTag })
      expect(focusedTag).not.toBe('BODY')
      expect(focusedTag).not.toBe('NONE')
      await accessibility(page, record)
    })
  } finally {
    await browser.close()
  }
  return {
    browser: { name: 'chromium', version: browser.version() },
    environment: 'real Chromium + built SPA (apps/ui/dist) + compiled Rust xpanel-api & xpanel-agent',
    limitations: [
      'No Linux workload, host service, TLS transport, storage quota or production isolation proof.',
      'Automated axe checks are not a complete accessibility certification.',
    ],
    outcomes,
  }
}
