// A page opens at its start with its entry in view in the navigation. Runs offline on the built interface.
import assert from 'node:assert/strict'
import { resolve } from 'node:path'
import { headerAlertReplies } from './fixtures/header-alerts.mjs'

const root = resolve(import.meta.dirname, '../..')
const dist = resolve(root, 'apps/ui/dist')
process.env.PLAYWRIGHT_BROWSERS_PATH ??= resolve(root, '.tools/playwright-browsers')
const { chromium, expect } = await import('@playwright/test')
const origin = 'https://whm.invalid:2087'
const auth = { entryPoint: 'xwhm', surface: 'xwhm', mfaMode: 'disabled' }

async function check(browser, uiTheme, language, width) {
  const name = `${uiTheme} ${language} ${width}`
  const replies = {
    ...headerAlertReplies,
    '/api/auth/context': {
      ...auth, defaultLocale: language, externalProviders: [], offlineMode: false,
      branding: { productName: 'xWHM', defaultTheme: 'light', defaultDensity: 'comfortable' },
    },
    '/api/auth/me': {
      ...auth, home: '/whm', principal: { kind: 'root', id: 'demo', accountId: 'demo', username: 'demo', login: 'demo' },
      mailbox: null, personalPreferences: { locale: language }, adminPreferences: { language, theme: 'light', density: 'comfortable' },
    },
    '/api/auth/ui-preferences': { state: 'saved', uiTheme, stylesheet: null, revision: 'offline' },
    '/api/account/plugins': { items: [] },
    '/api/admin/favorites': { routes: [] },
  }
  const context = await browser.newContext({ offline: true, serviceWorkers: 'block', viewport: { width, height: 720 } })
  try {
    await context.routeWebSocket('**/*', () => {})
    await context.route('**/*', route => {
      const url = new URL(route.request().url())
      if (route.request().method() !== 'GET' || url.origin !== origin) return route.abort()
      if (Object.hasOwn(replies, url.pathname)) return route.fulfill({ json: replies[url.pathname] })
      if (url.pathname.startsWith('/api/')) return route.abort()
      if (/^\/(assets|fonts)\//.test(url.pathname)) return route.fulfill({ path: resolve(dist, url.pathname.slice(1)) })
      return route.fulfill({ path: resolve(dist, 'index.html') })
    })
    const page = await context.newPage()
    await page.goto(`${origin}/whm/databases`)
    await expect(page.locator('#main-content h1')).toBeVisible()
    // Without the server's data every page is short, and a short page has no place to stay at.
    await page.addStyleTag({ content: '#main-content { min-height: 4000px }' })
    const scroller = page.locator(uiTheme === 'standard' ? '#panel-sections' : '.tg-nav__view')
    const top = () => page.evaluate(() => Math.round(scrollY))
    const drawer = async () => {
      if (width < 960) await page.locator('[aria-controls="panel-navigation"], [aria-controls="tg-nav"]').first().click()
    }
    const inView = async () => {
      await drawer()
      const place = await scroller.evaluate((el) => {
        const view = el.getBoundingClientRect()
        const entry = el.querySelector('[aria-current]').getBoundingClientRect()
        const section = el.querySelector('[aria-current]').closest('[data-nav-section]').getBoundingClientRect()
        const end = el.scrollTop + el.clientHeight >= el.scrollHeight - 1
        return { seen: entry.top >= view.top - 1 && entry.bottom <= Math.min(view.bottom, innerHeight) + 1, start: end || section.top - view.top < 1 }
      })
      if (width < 960) await page.keyboard.press('Escape')
      return place
    }
    const open = async (route) => {
      await page.evaluate(() => scrollTo(0, document.body.scrollHeight))
      assert.ok(await top() > 1000, `${name}: the page before ${route} must be scrolled`)
      await drawer()
      await scroller.locator(`a[href="${route}"]`).evaluate(link => link.click())
      await expect(page).toHaveURL(origin + route)
      await expect(scroller.locator(`a[href="${route}"]`)).toHaveAttribute('aria-current', 'page')
      assert.equal(await top(), 0, `${name}: ${route} must open at its start`)
      assert.deepEqual(await inView(), { seen: true, start: true }, `${name}: the navigation must show ${route}`)
    }
    assert.deepEqual(await inView(), { seen: true, start: true }, `${name}: the first page`)
    await open('/whm/software/modules')
    await open('/whm/server/cron')
    await open('/whm/accounts')
    await page.evaluate(() => scrollTo(0, 1500))
    const kept = await top()
    if (width >= 960) {
      // The end of the navigation keeps the wheel to itself.
      await scroller.evaluate((el) => { el.scrollTop = el.scrollHeight })
      const box = await scroller.boundingBox()
      await page.mouse.move(box.x + box.width / 2, box.y + box.height / 2)
      await page.mouse.wheel(0, 600)
      await page.waitForTimeout(200)
      assert.equal(await top(), kept, `${name}: the navigation must not scroll the page`)
    }
    await open('/whm/databases')
    // Back returns to the place the reader left.
    await page.goBack()
    await expect(page).toHaveURL(`${origin}/whm/accounts`)
    await expect.poll(top).toBeGreaterThan(1000)
    console.log(name, 'ok')
  } finally {
    await context.close()
  }
}

const browser = await chromium.launch()
try {
  await Promise.all([
    check(browser, 'tools-grid', 'en', 1280),
    check(browser, 'tools-grid', 'ar', 1280),
    check(browser, 'tools-grid', 'en', 390),
    check(browser, 'standard', 'en', 1280),
    check(browser, 'standard', 'ar', 390),
  ])
} finally {
  await browser.close()
}
