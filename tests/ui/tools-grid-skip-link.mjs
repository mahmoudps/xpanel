// Exercise the packaged shell and stylesheet entirely offline.
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { injectTestScript } from '../browser/csp-violations.mjs'
import { headerAlertReplies } from './fixtures/header-alerts.mjs'

const root = resolve(import.meta.dirname, '../..')
const dist = resolve(root, 'apps/ui/dist')
const { navigation } = JSON.parse(readFileSync(resolve(root, 'rust/crates/xpanel-core/src/catalog_manifest.json'), 'utf8'))
const axe = readFileSync(new URL(import.meta.resolve('axe-core/axe.min.js')), 'utf8')
process.env.PLAYWRIGHT_BROWSERS_PATH ??= resolve(root, '.tools/playwright-browsers')
const { chromium, expect } = await import('@playwright/test')

async function checkNavigation(browser, surface, language, theme) {
  const canonical = navigation.find(item => item.surface === surface).sections
    .flatMap(section => section.pages.map(page => page.route)).sort()
  const admin = surface === 'xwhm'
  const mail = surface === 'xmail'
  const home = admin ? '/whm' : mail ? '/mail' : '/home'
  const origin = admin ? 'https://whm.invalid:2087' : mail ? 'https://mail.invalid:2096' : 'https://panel.invalid:2083'
  const auth = { entryPoint: surface, surface, mfaMode: 'disabled' }
  const responses = {
    ...headerAlertReplies,
    '/api/auth/context': {
      ...auth, defaultLocale: language, externalProviders: [], offlineMode: false,
      branding: { productName: admin ? 'xWHM' : mail ? 'xMail' : 'xPanel', defaultTheme: theme, defaultDensity: 'comfortable' },
    },
    '/api/auth/me': {
      ...auth, home, principal: { kind: admin ? 'root' : 'user', id: 'demo', accountId: 'demo', username: 'demo', login: 'demo' },
      mailbox: mail ? 'demo@example.test' : null, personalPreferences: { locale: language },
      adminPreferences: { language, theme, density: 'comfortable' },
    },
    '/api/auth/ui-preferences': { state: 'default', uiTheme: 'tools-grid', stylesheet: null, revision: 'offline' },
    '/api/account/plugins': { items: [] },
    '/api/admin/favorites': { routes: [] },
    '/api/account/home': {
      account: { username: 'demo', primaryDomain: 'example.test', ipv4: '192.0.2.1', home: '/home/demo' },
      plan: {
        name: 'Example', caps: { addonDomains: 5, subdomains: 'unlimited', aliases: 'unlimited', mailboxes: 20, ftpAccounts: 'unlimited', databases: 10 },
        resources: { diskMb: 2048, memoryMb: 1024, maxProcesses: 50, bandwidthMbMonth: 'unlimited' },
      },
      lastSignInAt: '2026-01-01T00:00:00Z', announcements: [], domains: [], serviceUsers: [], databases: [],
      usage: { diskBytes: 734003200, memoryBytes: 104857600, processCount: 3, bandwidthMonth: null },
    },
  }
  const context = await browser.newContext({ offline: true, serviceWorkers: 'block', colorScheme: theme })
  // The account's data comes after the tools are on screen, as it does over a slow connection.
  let sendAccount
  let accountDue
  try {
    await context.addInitScript(() => {
      window.layoutShift = 0
      new PerformanceObserver(list => {
        for (const entry of list.getEntries()) if (!entry.hadRecentInput) window.layoutShift += entry.value
      }).observe({ type: 'layout-shift', buffered: true })
    })
    await context.routeWebSocket('**/*', () => {})
    await context.route('**/*', async route => {
      const request = route.request()
      const url = new URL(request.url())
      const path = url.pathname
      if (request.method() !== 'GET' || url.origin !== origin) return route.abort()
      if (path === home || path === '/account/password') return route.fulfill({ path: resolve(dist, 'index.html') })
      if (/^\/((assets|fonts\/plex)\/[\w.-]+\.(js|css|woff2|svg|png)|start\.js)$/.test(path)) {
        return route.fulfill({ path: resolve(dist, path.slice(1)) })
      }
      if (path === '/api/account/home') await accountDue
      if (Object.hasOwn(responses, path)) return route.fulfill({ json: responses[path] })
      return route.abort()
    })
    const page = await context.newPage()
    const errors = []
    page.on('pageerror', error => errors.push(error.name))
    page.on('console', message => {
      if (message.type() === 'error') errors.push(message.text())
    })
    const painted = () => page.evaluate(() => new Promise(done => requestAnimationFrame(() => requestAnimationFrame(done))))
    for (const viewport of [{ width: 390, height: 844 }, { width: 1280, height: 720 }]) {
      accountDue = new Promise(done => { sendAccount = done })
      await page.setViewportSize(viewport)
      await page.goto(origin + home)
      await page.locator('.tg-home__head').waitFor({ state: 'attached', timeout: 5000 })
      await page.evaluate(() => document.fonts.ready)
      await painted()
      sendAccount()
      if (surface === 'xpanel') await expect(page.locator('.tg-fact bdi').first()).toBeVisible()
      await painted()
      const shift = await page.evaluate(() => window.layoutShift)
      console.log(surface, language, theme, viewport.width, 'layout shift', shift.toFixed(3))
      assert.ok(shift < 0.05, `${surface} ${language}: the tools home moved by ${shift.toFixed(3)} at ${viewport.width} pixels while it loaded`)
    }
    await expect(page.locator('html')).toHaveAttribute('dir', language === 'ar' ? 'rtl' : 'ltr')
    await expect(page.locator('html')).toHaveAttribute('data-theme', theme)
    await expect(page.locator('.tg-brand')).toHaveAccessibleName(responses['/api/auth/context'].branding.productName)
    await injectTestScript(page, axe)
    await page.keyboard.press('Tab')
    await expect(page.locator('.tg-skip-link')).toBeFocused()
    for (const width of [320, 390, 959, 960, 1280, 1440]) {
      await page.setViewportSize({ width, height: width < 960 ? 844 : 900 })
      const clear = await page.evaluate(isAdmin => {
        const skip = document.activeElement.getBoundingClientRect()
        const header = document.querySelector('.tg-header').getBoundingClientRect()
        const nav = document.querySelector('.tg-nav')
        const rail = nav.getBoundingClientRect()
        return skip.width >= 24 && skip.height >= 24 && skip.top >= header.bottom && skip.bottom <= innerHeight
          && skip.left >= 0 && skip.right <= innerWidth
          && (isAdmin || getComputedStyle(nav).visibility === 'hidden' || skip.left >= rail.right || skip.right <= rail.left)
      }, admin)
      assert.ok(clear, `${surface} ${language} ${width}px: skip link must clear the header and navigation`)
      if (width === 1440) {
        const targets = await page.evaluate(async () => {
          const audit = await window.axe.run(document, { runOnly: { type: 'rule', values: ['target-size'] } })
          return audit.violations.flatMap(v => v.nodes.map(n => n.target))
        })
        assert.deepEqual(targets, [])
      }
    }
    await page.keyboard.press('Enter')
    await expect(page.locator('#main-content')).toBeFocused()
    const heading = page.locator('.tg-group__toggle')
    const allTools = page.locator('.tg-home .tg-tool')
    // Compare the rendered destinations with the Rust catalog independently of the React manifest.
    // The panel home and server information live in the information column. Mail has duplicate shortcuts.
    const directory = page.locator(surface === 'xpanel' ? '.tg-home .tg-tool, .tg-home .tg-panel__links a' : '.tg-home .tg-tool')
    const expected = surface === 'xpanel' ? [...canonical, '/account/password'].sort() : canonical
    await expect(directory).toHaveCount(expected.length)
    const destinations = links => links.evaluateAll(nodes => nodes.map(node => node.pathname).sort())
    assert.deepEqual(await destinations(directory), expected)
    const initialTotal = await allTools.count()
    assert.ok(initialTotal > 0)
    const expanded = page.locator('.tg-group__toggle[aria-expanded="true"]')
    const sectionCount = await heading.count()
    const trigger = page.locator('.tg-header__menu')
    const search = page.locator('.tg-home .tg-search__input')
    for (const width of [1280, 390, 320]) {
      await page.setViewportSize({ width, height: 900 })
      await expect(expanded).toHaveCount(width < 960 && sectionCount > 4 ? 1 : sectionCount)
      const stillVisible = await page.locator('.tg-group__tools[hidden]').evaluateAll(nodes =>
        nodes.filter(node => node.getClientRects().length > 0).length)
      assert.equal(stillVisible, 0, 'Collapsed links must leave the page immediately, including during resize')
      await page.evaluate(() => document.fonts.ready)
      const metrics = await page.evaluate(async () => {
        const { violations } = await window.axe.run(document, {
          runOnly: { type: 'tag', values: ['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa', 'wcag22aa'] },
        })
        return {
          height: document.body.scrollHeight,
          overflow: document.documentElement.scrollWidth > innerWidth,
          violations: violations.map(v => [v.id, v.nodes.map(n => n.target)]),
        }
      })
      assert.deepEqual(metrics.violations, [], `${surface} ${language} ${theme} ${width} ${JSON.stringify(metrics.violations)}`)
      assert.equal(metrics.overflow, false)
      console.log(`${surface} ${language} ${theme} ${width} height ${metrics.height}`)
    }
    await trigger.click()
    const drawer = page.getByRole('dialog')
    await expect(drawer).toBeVisible()
    await expect(drawer.locator('button').first()).toBeFocused()
    await page.keyboard.press('Shift+Tab')
    assert.ok(await drawer.evaluate(el => el.contains(document.activeElement)))
    await page.keyboard.press('Control+k')
    await expect(page.getByRole('dialog')).toHaveCount(1)
    await page.keyboard.press('Escape')
    await expect(trigger).toBeFocused()
    if (sectionCount > 4) {
      await page.locator('.tg-home__sections').click()
      await expect(expanded).toHaveCount(sectionCount)
      await expect(page.locator('.tg-home .tg-tool:visible')).toHaveCount(initialTotal)
      await page.locator('.tg-home__sections').click()
      await expect(expanded).toHaveCount(0)
      await expect(page.locator('.tg-home .tg-tool:visible')).toHaveCount(0)
    }
    const last = allTools.last()
    const label = (await last.locator('.tg-tool__label').textContent()).trim()
    await search.fill('no-such-tool-xyz')
    await expect(allTools).toHaveCount(0)
    await search.press('Escape')
    await expect(search).toHaveValue('')
    await search.fill(label)
    const first = page.locator('.tg-home .tg-tool:visible').first()
    await expect(first).toBeVisible()
    await search.press('ArrowDown')
    await expect(first).toBeFocused()
    await page.keyboard.press('/')
    await expect(search).toBeFocused()
    await page.locator('.tg-search__clear').click()
    await expect(search).toBeFocused()
    await expect(allTools).toHaveCount(initialTotal)
    if (sectionCount > 4) await expect(expanded).toHaveCount(0)
    await page.setViewportSize({ width: 1280, height: 900 })
    await expect(expanded).toHaveCount(sectionCount)
    const paletteButton = page.locator('.tg-header__search')
    await paletteButton.click()
    const box = page.getByRole('combobox')
    await expect(box).toBeFocused()
    await page.keyboard.press('Escape')
    await expect(paletteButton).toBeFocused()
    assert.deepEqual(errors, [])
    if (!mail) {
      await page.keyboard.press('Control+k')
      await box.fill(home)
      await page.keyboard.press('Enter')
      await expect(page).toHaveURL(origin + home + '?view=overview')
    }
    // The overview's data belongs to the backend smoke journey. Start a new document for the other shell.
    responses['/api/auth/ui-preferences'] = { state: 'saved', uiTheme: 'standard', stylesheet: null, revision: 'offline' }
    responses['/api/auth/context'].offeredLocales = [{ tag: language, dir: language === 'ar' ? 'rtl' : 'ltr' }]
    await page.setViewportSize({ width: 320, height: 640 })
    await page.goto(origin + '/account/password')
    const menu = page.locator('[aria-controls="panel-navigation"]')
    await expect(menu).toBeVisible()
    await expect(page.locator('[data-lang-toggle]')).toHaveCount(0)
    const current = page.locator('input[name="currentPassword"]')
    if (mail) {
      await expect(page.getByText('403', { exact: true })).toBeVisible()
      await expect(current).toHaveCount(0)
    } else await expect(current).toBeVisible()
    assert.equal(await page.evaluate(() => document.documentElement.scrollWidth > innerWidth), false)
    await menu.click()
    await expect(drawer).toBeVisible()
    await expect(drawer.locator('a').first()).toHaveAccessibleName(responses['/api/auth/context'].branding.productName)
    await page.keyboard.press('Escape')
    await expect(menu).toBeFocused()
    await page.setViewportSize({ width: 390, height: 844 })
    await menu.click()
    await expect(drawer).toBeVisible()
    await page.setViewportSize({ width: 1280, height: 900 })
    await expect(drawer).toHaveCount(0)
    await expect(page.locator('#panel-navigation')).toBeVisible()
    const standardLinks = page.locator('#panel-navigation nav a')
    await expect(standardLinks).toHaveCount(canonical.length)
    assert.deepEqual(await destinations(standardLinks), canonical)
    console.log(`${surface} ${language} ${theme} ${canonical.length} catalog routes in both shells`)
    await expect(menu).toBeHidden()
    const previous = mail ? page.locator('[aria-keyshortcuts~="Control+K"]') : current
    await previous.focus()
    await page.keyboard.press('Control+k')
    await expect(box).toBeFocused()
    if (mail) {
      await box.fill('/mail/settings/security')
      await expect(page.getByRole('option')).toHaveCount(1)
      await box.fill('/account/password')
      await expect(page.getByRole('option')).toHaveCount(0)
    }
    await page.keyboard.press('Escape')
    await expect(previous).toBeFocused()
    for (const width of [959, 960]) {
      await page.setViewportSize({ width, height: 900 })
      await expect(menu).toHaveCount(width === 959 ? 1 : 0)
    }
    if (surface === 'xpanel') {
      const me = responses['/api/auth/me']
      for (const kind of ['team', 'user']) {
        me.principal.kind = kind
        me.impersonation = kind === 'user' ? { issuer: 'admin', target: 'demo' } : null
        await page.reload()
        await expect(page.getByText('403', { exact: true })).toBeVisible()
        await expect(current).toHaveCount(0)
        await page.keyboard.press('Control+k')
        await box.fill('/account/password')
        await expect(page.getByRole('option')).toHaveCount(0)
        await page.keyboard.press('Escape')
      }
    }
    assert.deepEqual(errors, [])
    console.log(`${surface} ${language} ${theme} navigation passed`)
  } finally {
    await context.close()
  }
}

const browser = await chromium.launch({ headless: true, executablePath: chromium.executablePath() })
try {
  for (const surface of ['xpanel', 'xwhm', 'xmail']) {
    for (const language of ['en', 'ar']) {
      for (const theme of ['light', 'dark']) await checkNavigation(browser, surface, language, theme)
    }
  }
} finally {
  await browser.close()
}
