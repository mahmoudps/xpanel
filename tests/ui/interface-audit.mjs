// Exercise registered routes in a disposable local Rust fixture. No external URL, stored session,
// or pre-existing server is accepted. Report only public route names, layout metrics and rule IDs.
import { readdirSync, readFileSync, mkdirSync, writeFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { createBrowserFixture } from '../browser/fixture.mjs'
import { injectTestScript } from '../browser/csp-violations.mjs'

const root = resolve(import.meta.dirname, '../..')
const manifest = JSON.parse(readFileSync(resolve(root, 'rust/crates/xpanel-core/src/catalog_manifest.json'), 'utf8'))
// The first two segments of every catalog key (`common.save`, `xwhmServer.tuning`), from the shell catalog and
// each namespace. A key on screen is a message that never reached its page.
const locales = resolve(root, 'apps/ui/src/lib/locales')
const readCatalog = path => JSON.parse(readFileSync(resolve(locales, path), 'utf8'))
const catalogHeads = [
  ...Object.entries(readCatalog('en.json')).flatMap(([group, tree]) => Object.keys(tree).map(key => `${group}.${key}`)),
  ...readdirSync(locales, { withFileTypes: true }).filter(entry => entry.isDirectory())
    .flatMap(({ name }) => Object.keys(readCatalog(`${name}/en.json`)).map(key => `${name}.${key}`)),
]
const args = process.argv.slice(2)
const option = (name, fallback) => args.find(a => a.startsWith('--' + name + '='))?.slice(name.length + 3) ?? fallback
const out = resolve(option('out', 'test-results/interface'))
const select = new Set(option('routes', '').split(',').filter(Boolean))
const layouts = option('layouts', 'tools-grid,standard').split(',')
const widths = option('widths', '320,390,1280,1440').split(',').map(Number)
const colors = option('colors', 'light,dark').split(',')
const languages = option('languages', 'en,ar').split(',')
const surfaces = option('surfaces', 'xpanel,xwhm,xmail').split(',')
const screenshots = args.includes('--screenshots')
const jobs = Number(option('jobs', 2))
if (![1, 2, 3, 4].includes(jobs)) throw new Error('Use 1 to 4 browser contexts')
const results = []
const publicPages = ['/login', '/login/handoff', '/login/team-password', '/team-password']
const requested = paths => paths.filter(route => !select.size || select.has(route))
for (const [options, valid] of [
  [surfaces, ['xpanel', 'xwhm', 'xmail']], [layouts, ['standard', 'tools-grid']],
  [languages, ['en', 'ar']], [colors, ['light', 'dark']],
]) {
  if (options.some(value => !valid.includes(value))) throw new Error('Unsupported audit option')
}
if (widths.some(width => !Number.isInteger(width) || width < 280 || width > 4096)) throw new Error('Invalid width')
const axe = readFileSync(new URL(import.meta.resolve('axe-core/axe.min.js')), 'utf8')
process.env.PLAYWRIGHT_BROWSERS_PATH ??= resolve(root, '.tools/playwright-browsers')
process.env.XPANEL_OPS_ASSISTANT = '1'
delete process.env.XPANEL_OPS_ACTIONS
const { chromium } = await import('@playwright/test')
mkdirSync(out, { recursive: true, mode: 0o700 })

function inventory(surface, ui = 'tools-grid') {
  const pages = manifest.navigation.find(s => s.surface === surface).sections.flatMap(section => section.pages)
  const canonical = pages.map(page => page.route)
  const aliases = manifest.aliases.filter(a => canonical.includes(a.parentRoute)).map(a => a.route)
  const extra = ['/account/password', '/missing-page']
  if (surface === 'xwhm') extra.push('/whm/monitoring/health/ops-assistant')
  if (ui === 'tools-grid') {
    if (surface === 'xmail') extra.push('/mail')
    else extra.push(surface === 'xpanel' ? '/home?view=overview' : '/whm?view=overview')
  }
  return requested([...canonical, ...aliases, ...extra])
}

function urlFor(base, route, { lang, theme, ui }) {
  const url = new URL(route, base)
  for (const [key, value] of Object.entries({ lang, theme, ui })) url.searchParams.set(key, value)
  return url.href
}

async function localContext(browser, base, settings, storageState) {
  const ctx = await browser.newContext({
    storageState, serviceWorkers: 'block', reducedMotion: 'reduce', locale: settings.lang, colorScheme: settings.theme,
  })
  await ctx.route('**/*', route => {
    const req = route.request()
    const url = new URL(req.url())
    if (url.origin !== base) return route.abort()
    if (['GET', 'HEAD'].includes(req.method()) ||
        (req.method() === 'POST' && url.pathname === '/api/auth/login') ||
        (req.method() === 'PUT' && url.pathname === '/api/auth/ui-preferences')) return route.continue()
    return route.fulfill({ status: 403, json: { code: 'FORBIDDEN', message: 'Fixture is read-only' } })
  })
  await ctx.routeWebSocket('**/*', () => {})
  return ctx
}

async function signIn(browser, base, username, password) {
  const ctx = await localContext(browser, base, { lang: 'en', theme: 'light' })
  try {
    const page = await ctx.newPage()
    await page.goto(base + '/login')
    await page.locator('#login-username').fill(username)
    await page.locator('#login-password').fill(password)
    const result = page.waitForResponse(r => r.url() === base + '/api/auth/login')
    await page.locator('[data-login-form] button[type="submit"]').first().click()
    if ((await result).status() !== 200) throw new Error('Local sign-in failed')
    await page.waitForURL(u => u.pathname !== '/login')
    return await ctx.storageState()
  } finally { await ctx.close() }
}

function inspectViewport(catalogHeads) {
  const doc = document.documentElement
  const area = document.querySelector('main') ?? document.body
  const isVisible = el => {
    const r = el.getBoundingClientRect()
    return r.width > 0 && r.height > 0 && !el.closest('[inert],[hidden]') && getComputedStyle(el).visibility !== 'hidden'
  }
  const visible = selector => [...area.querySelectorAll(selector)].filter(isVisible)
  // Measure adjacent rendered boxes. Hidden panels, portaled controls, and a
  // page header with its own spacing are not siblings in these groups.
  const spaces = { label: [], fields: [], groups: [], sections: [], padding: [] }
  for (const [selector, name] of [
    ['.ds-field', 'label'], ['.ds-form', 'fields'], ['.space-y-6', 'groups'], ['.space-y-8', 'sections'],
  ]) {
    for (const container of visible(selector)) {
      const children = [...container.children].filter(isVisible)
      for (let i = 1; i < children.length; i++) {
        const previous = children[i - 1]
        const current = children[i]
        if (previous.matches('.ds-page-head') || current.matches('.ds-page-head')) continue
        if (name === 'label' && !previous.matches('label')) continue
        if (name === 'fields' && !(previous.matches('.ds-field') && current.matches('.ds-field'))) continue
        const rect = previous.getBoundingClientRect()
        const next = current.getBoundingClientRect()
        spaces[name].push(Math.round(next.top - rect.bottom))
      }
    }
  }
  for (const panel of visible('.ds-card:not(.ds-card--flush)')) {
    const box = panel.getBoundingClientRect()
    const style = getComputedStyle(panel)
    const children = [...panel.children].filter(isVisible).filter(child => {
      const childStyle = getComputedStyle(child)
      return !['absolute', 'fixed'].includes(childStyle.position) && childStyle.width !== '1px'
    })
    if (!children.length) continue
    const rectangles = children.map(child => child.getBoundingClientRect())
    const edge = doc.dir === 'rtl'
      ? box.right - Math.max(...rectangles.map(r => r.right))
      : Math.min(...rectangles.map(r => r.left)) - box.left
    spaces.padding.push(Math.round(edge - parseFloat(style.borderInlineStartWidth)))
  }
  const controls = visible('button, a[href], [role="button"], input:not([type="hidden"]), select, textarea')
  const compact = controls.filter(el => {
    const box = (el.labels?.[0] ?? el).getBoundingClientRect()
    return box.height < 24 || box.width < 24
  })
  const outside = doc.scrollWidth - doc.clientWidth > 1
    ? visible('*').filter(el => {
        const rect = el.getBoundingClientRect()
        return rect.left < -1 || rect.right > doc.clientWidth + 1
      }).map(el => el.tagName + '.' + el.classList[0]).slice(-6)
    : []
  // Columns of cards end together: a column that stops far above its neighbour leaves dead space
  // that a card below the grid should fill. Measured on wide screens, per grid or flex row of cards.
  const deadSpace = []
  if (innerWidth >= 1024) {
    for (const grid of visible('*')) {
      const style = getComputedStyle(grid)
      const items = [...grid.children].filter(isVisible)
      let tracks
      if (style.display === 'grid') {
        tracks = style.gridTemplateColumns.split(' ').map(parseFloat).filter(n => n > 0)
      } else if (style.display === 'flex' && style.flexDirection === 'row' && style.flexWrap === 'nowrap') {
        // Packed columns: each child is a column of cards.
        tracks = items.map(child => child.getBoundingClientRect().width)
      } else continue
      if (tracks.length < 2) continue
      // A card of either theme: the standard one, a tools-grid panel or a tool group.
      const card = '.ds-card, .tg-panel, .tg-group'
      if (!items.some(child => child.matches(card) || child.querySelector(`:scope > :is(${card})`))) continue
      const box = grid.getBoundingClientRect()
      const gap = parseFloat(style.columnGap) || 0
      let start = doc.dir === 'rtl' ? box.right : box.left
      const bottoms = tracks.map(width => {
        const [left, right] = doc.dir === 'rtl' ? [start - width, start] : [start, start + width]
        start = doc.dir === 'rtl' ? left - gap : right + gap
        let bottom = null
        for (const child of items) {
          const r = child.getBoundingClientRect()
          if (Math.min(r.right, right) - Math.max(r.left, left) < width / 2) continue
          // A wrapper stretched to the row ends where its last box ends.
          const end = child.matches(card) ? r.bottom
            : Math.max(...[...child.children].filter(isVisible).map(c => c.getBoundingClientRect().bottom), r.top)
          bottom = Math.max(bottom ?? end, end)
        }
        return bottom
      }).filter(bottom => bottom !== null)
      if (bottoms.length < 2) continue
      const space = Math.round(Math.max(...bottoms) - Math.min(...bottoms))
      if (space > 120) deadSpace.push(space)
    }
  }
  const headings = visible('h1')
  const row = visible('thead th')[0]
  const first = visible('tbody tr')[0]
  const dashboard = area.querySelector('[data-ds-dashboard], [data-ds-wizard]') ??
    area.querySelector('[data-ds-template="dashboard"] [data-ds-kpi-strip]')
  const primaryTop = dashboard ? Math.round(dashboard.getBoundingClientRect().top + scrollY) : null
  const heads = catalogHeads.map(head => head.replaceAll('.', '\\.')).join('|')
  const keyPattern = new RegExp(`(?<![\\w./-])(?:${heads})(?![\\w-])`)
  const shown = [document.body.innerText, ...[...document.querySelectorAll('[aria-label],[title],[placeholder]')]
    .flatMap(el => ['aria-label', 'title', 'placeholder'].map(name => el.getAttribute(name) ?? ''))]
  return {
    height: doc.scrollHeight, overflow: Math.max(0, doc.scrollWidth - doc.clientWidth),
    outside, headings: headings.length, content: Boolean(area.innerText.trim()),
    busy: visible('[aria-busy="true"]').length, notices: visible('[role="alert"]').length,
    controls: controls.length, compact: compact.length,
    spaces, deadSpace, primaryTop, tableTop: row ? Math.round(row.getBoundingClientRect().top + scrollY) : null,
    rowTop: first ? Math.round(first.getBoundingClientRect().top + scrollY) : null,
    lang: doc.lang, dir: doc.dir, theme: doc.dataset.theme, ui: doc.dataset.uiTheme ?? 'standard',
    rawKeys: shown.filter(text => keyPattern.test(text)).length,
  }
}

async function exercise(browser, base, storage, surface, settings, paths) {
  const ctx = await localContext(browser, base, settings, storage)
  if (settings.offline) {
    await ctx.route(base + '/api/auth/context', async route => {
      const response = await route.fetch()
      await route.fulfill({ response, json: { ...await response.json(), offlineMode: true } })
    })
  }
  try {
    const page = await ctx.newPage()
    const errors = []
    const codes = new Set()
    const requests = new Set()
    page.setDefaultTimeout(7500)
    page.on('pageerror', e => errors.push(e.name))
    page.on('response', r => {
      if (r.status() >= 400 && new URL(r.url()).pathname.startsWith('/api/')) codes.add(r.status())
    })
    page.on('request', r => {
      if (['script', 'fetch', 'xhr'].includes(r.resourceType())) requests.add(r)
    })
    for (const event of ['requestfailed', 'requestfinished']) page.on(event, r => requests.delete(r))
    for (const [i, route] of paths.entries()) {
      errors.length = 0
      codes.clear()
      const url = urlFor(base, route, settings)
      if (!i || !storage) {
        await page.goto(url, { waitUntil: 'domcontentloaded' })
        await injectTestScript(page, axe)
      } else {
        await page.evaluate(href => {
          window.previousHeading = document.querySelector('main h1')
          history.pushState({ idx: (history.state?.idx ?? 0) + 1 }, '', href)
          dispatchEvent(new PopStateEvent('popstate', { state: history.state }))
          scrollTo(0, 0)
        }, url)
      }
      // A history event changes the URL before React commits the new workspace. Wait until
      // the previous route's heading has detached and the next page has finished loading.
      let settled = false
      const limit = Date.now() + 8000
      do {
        const ready = await page.evaluate(async () => {
          await new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(() => resolve())))
          const main = document.querySelector('main')
          return !window.previousHeading?.isConnected && main?.querySelector('h1')?.getClientRects().length &&
            main.innerText.trim() && !main.querySelector('[aria-busy="true"],.ds-skeleton')
        })
        if (ready && !requests.size) { settled = true; break }
        await page.waitForTimeout(35)
      } while (Date.now() < limit)
      await page.evaluate(() => document.fonts.ready)
      for (const width of widths) {
        await page.setViewportSize({ width, height: width < 600 ? 844 : 900 })
        await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(() => resolve()))))
        let metrics = await page.evaluate(inspectViewport, catalogHeads)
        if (metrics.busy && !metrics.headings) {
          await page.locator('main h1').first().waitFor({ state: 'visible', timeout: 5000 }).catch(() => {})
          await page.evaluate(() => document.fonts.ready)
          metrics = await page.evaluate(inspectViewport, catalogHeads)
        }
        const failures = []
        if (!metrics.content) failures.push('blank')
        if (width >= 1200 && (metrics.primaryTop
          ? metrics.primaryTop > 260
          : metrics.tableTop > 290 || metrics.rowTop > 340)) failures.push('first-screen')
        if (!settled) failures.push('loading')
        if (metrics.headings !== 1) failures.push('heading')
        if (new URL(page.url()).pathname !== new URL(url).pathname) failures.push('redirect')
        if (metrics.overflow > 1) failures.push('overflow')
        if (metrics.deadSpace.length) failures.push('dead-space')
        if (metrics.lang !== settings.lang || metrics.dir !== (settings.lang === 'ar' ? 'rtl' : 'ltr')) failures.push('locale')
        if (metrics.theme !== settings.theme || metrics.ui !== settings.ui) failures.push('theme')
        if (errors.length) failures.push('pageerror')
        if (metrics.rawKeys) failures.push('raw-key')
        const violations = width === widths[0] || (width === 1280 && settings.theme === 'light')
          ? await page.evaluate(async () => {
            const report = await window.axe.run(document, {
              runOnly: { type: 'tag', values: ['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa', 'wcag22aa'] },
              resultTypes: ['violations'],
            })
            return report.violations.map(v => ({ id: v.id, count: v.nodes.length, impact: v.impact,
              elements: [...new Set(v.nodes.map(n => n.html.match(/^<([a-z0-9-]+)/i)?.[1]))] }))
          }) : null
        if (violations?.some(v => ['serious', 'critical'].includes(v.impact))) failures.push('accessibility')
        const result = { surface, route, expectedTheme: settings.theme, expectedLayout: settings.ui, expectedLanguage: settings.lang, offline: Boolean(settings.offline), width, ...metrics, failures, violations, httpErrors: [...codes], inFlight: requests.size }
        results.push(result)
        if (screenshots && (width === 390 || width === 1280) && settings.lang === 'ar' && settings.theme === 'light') {
          const slug = route.replace(/[^a-z0-9-]/gi, '_') + (settings.offline ? '-offline' : '')
          await page.screenshot({ path: resolve(out, [surface, settings.ui, slug, width].join('-') + '.png') })
        }
      }
    }
  } finally { await ctx.close() }
}

const known = new Set([...publicPages, ...surfaces.flatMap(surface => layouts.flatMap(ui => inventory(surface, ui)))])
if ([...select].some(path => !known.has(path))) throw new Error('Unknown route for selected surfaces')

const browser = await chromium.launch({ headless: true })
try {
  const fixture = await createBrowserFixture({ rootForcePasswordChange: false })
  try {
    const accounts = {
      xpanel: [fixture.baseUrl, 'browserowner', fixture.ownerPassword],
      xwhm: [fixture.whmBaseUrl, 'root', fixture.rootPassword],
      xmail: [fixture.mailBaseUrl, 'owner@browserowner.test', fixture.ownerPassword],
    }
    for (const surface of surfaces) {
      const paths = layouts.flatMap(ui => inventory(surface, ui))
      const auth = requested(publicPages)
      if (!paths.length && !auth.length) continue
      const [base, username, password] = accounts[surface]
      const storage = paths.length ? await signIn(browser, base, username, password) : undefined
      const modes = languages.flatMap(lang => colors.map(theme => ({ lang, theme })))
      const measure = async (ui, { lang, theme }, routes) => {
        const settings = { ui, lang, theme }
        if (auth.length) await exercise(browser, base, undefined, surface, settings, auth)
        if (auth.includes('/login')) await exercise(browser, base, undefined, surface, { ...settings, offline: true }, ['/login'])
        if (routes.length) await exercise(browser, base, storage, surface, settings, routes)
        console.log(surface, ui, lang, theme, routes.length + auth.length, 'routes', widths.length, 'widths')
      }
      for (const ui of layouts) {
        const routes = inventory(surface, ui)
        if (!routes.length && !auth.length) continue
        // Finish the fixture account's layout preference write before opening concurrent read views.
        if (routes.length && jobs > 1 && modes.length > 1) {
          const ctx = await localContext(browser, base, modes[0], storage)
          try {
            const page = await ctx.newPage()
            const read = page.waitForResponse(r => r.url() === base + '/api/auth/ui-preferences')
            await page.goto(urlFor(base, '/missing-page', { ...modes[0], ui }))
            const current = await (await read).json()
            const prefs = current.data ?? current
            if (prefs.state !== 'saved' || prefs.uiTheme !== ui) {
              await page.waitForFunction(async layout => {
                const res = await fetch('/api/auth/ui-preferences')
                if (!res.ok) return false
                const view = await res.json()
                const prefs = view.data ?? view
                return prefs.state === 'saved' && prefs.uiTheme === layout
              }, ui, { timeout: 8000, polling: 150 })
            }
          } finally { await ctx.close() }
        }
        for (let start = 0; start < modes.length; start += jobs) {
          const settled = await Promise.allSettled(modes.slice(start, start + jobs).map(mode => measure(ui, mode, routes)))
          for (const result of settled) if (result.status === 'rejected') throw result.reason
        }
      }
    }
  } finally { await fixture.close() }
} finally {
  await browser.close()
  results.sort((a, b) => [a.surface, a.ui, a.lang, a.theme, a.route, a.offline, a.width].join('|')
    .localeCompare([b.surface, b.ui, b.lang, b.theme, b.route, b.offline, b.width].join('|')))
  writeFileSync(resolve(out, 'measurements.json'), JSON.stringify(results), { mode: 0o600 })
}
const failed = results.filter(r => r.failures.length)
console.log(results.length, 'measurements', failed.length, 'failed')
if (!results.length || failed.length) process.exitCode = 1
