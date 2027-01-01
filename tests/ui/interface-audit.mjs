// Exercise registered routes in a disposable local Rust fixture. No external URL, stored session,
// or pre-existing server is accepted. Report only public route names, layout metrics and rule IDs.
import { setTimeout as sleep } from 'node:timers/promises'
import { readdirSync, readFileSync, mkdirSync, writeFileSync } from 'node:fs'
import { hostname, networkInterfaces } from 'node:os'
import { resolve } from 'node:path'
import { createBrowserFixture } from '../browser/fixture.mjs'
import { injectTestScript } from '../browser/csp-violations.mjs'
import { completeReply } from './fixtures/reply-data.mjs'
import { HOST_READINGS, pluginIcon, records } from './fixtures/reply-records.mjs'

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
const shownText = { catalogHeads, renderFailed: ['en.json', 'ar.json'].map(path => readCatalog(path).states.renderFailedTitle) }
const args = process.argv.slice(2)
const option = (name, fallback) => args.find(a => a.startsWith('--' + name + '='))?.slice(name.length + 3) ?? fallback
const out = resolve(option('out', 'test-results/interface'))
const select = new Set(option('routes', '').split(',').filter(Boolean))
const layouts = option('layouts', 'tools-grid,standard').split(',')
const widths = option('widths', '320,390,1280,1440').split(',').map(Number)
const colors = option('colors', 'light,dark').split(',')
const languages = option('languages', 'en,ar').split(',')
const surfaces = option('surfaces', 'xpanel,xwhm,xmail').split(',')
const data = option('data', 'server').split(',')
const screenshots = args.includes('--screenshots') || option('screenshots', '') !== ''
const shotWidths = option('screenshots', '390,1280').split(',').map(Number)
const everyTab = args.includes('--tabs')
const rules = !args.includes('--geometry')
const jobs = Number(option('jobs', 2))
if (![1, 2, 3, 4].includes(jobs)) throw new Error('Use 1 to 4 browser contexts')
const results = []
const publicPages = ['/login', '/login/open', '/login/team-password', '/team-password']
const requested = paths => paths.filter(route => !select.size || select.has(route))
for (const [options, valid] of [
  [surfaces, ['xpanel', 'xwhm', 'xmail']], [layouts, ['standard', 'tools-grid']],
  [languages, ['en', 'ar']], [colors, ['light', 'dark']], [data, ['server', 'long', 'short', 'empty']],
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
  const extra = ['/account/password', '/missing-page']
  if (surface === 'xwhm') extra.push('/whm/monitoring/health/ops-assistant')
  if (ui === 'tools-grid') {
    if (surface === 'xmail') extra.push('/mail')
    else extra.push(surface === 'xpanel' ? '/home?view=overview' : '/whm?view=overview')
  }
  return requested([...pages.map(page => page.route), ...extra])
}

function urlFor(base, route, { lang, theme, ui }) {
  const url = new URL(route, base)
  for (const [key, value] of Object.entries({ lang, theme, ui })) url.searchParams.set(key, value)
  return url.href
}

// The pages list and read an account's files with a POST.
function readsFiles(req, url) {
  return req.method() === 'POST' && /^\/api\/accounts\/[^/]+\/files$/.test(url.pathname)
    && ['list', 'browse', 'list-trash', 'read', 'get-bytes'].includes(req.postDataJSON()?.op)
}

async function localContext(browser, base, settings, storageState) {
  const ctx = await browser.newContext({
    storageState, serviceWorkers: 'block', reducedMotion: 'reduce', locale: settings.lang, colorScheme: settings.theme,
  })
  await ctx.route('**/*', route => {
    const req = route.request()
    const url = new URL(req.url())
    if (url.origin !== base) return route.abort()
    if (['GET', 'HEAD'].includes(req.method()) || readsFiles(req, url) ||
        (req.method() === 'POST' && url.pathname === '/api/auth/login') ||
        (req.method() === 'PUT' && url.pathname === '/api/auth/ui-preferences')) return route.continue()
    return route.fulfill({ status: 403, json: { code: 'FORBIDDEN', message: 'Fixture is read-only' } })
  })
  await ctx.routeWebSocket('**/*', () => {})
  return ctx
}

// The local server is nearly empty. A data mode completes what it answers, so a page is measured full, short or
// empty. Sign-in state and the running jobs stay the server's own. Without a data mode only the readings of the
// machine are replaced.
const now = new Date().setUTCHours(8, 0, 0, 0)
const reads = new Map()
// A picture shows a neutral server: a reply that names this machine or its public addresses fails the run.
const revealing = new Set()
const THIS_MACHINE = [hostname(), ...Object.values(networkInterfaces()).flat().filter(item => !item.internal && !/^(?:10\.|172\.|192\.168\.|fe80|fd)/.test(item.address)).map(item => item.address)]
const PICTURE = '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><circle cx="8" cy="8" r="7" fill="#1a51c2"/></svg>'
async function completeReads(ctx, base, surface, mode) {
  await ctx.route(url => url.origin === base && (mode === 'server' ? HOST_READINGS.test(url.pathname) : url.pathname.startsWith('/api/')), async route => {
    const url = new URL(route.request().url())
    if (route.request().method() === 'POST') {
      const reply = records('POST', url.pathname, route.request().postDataJSON(), { mode, now })
      return reply ? route.fulfill({ json: reply }) : route.fallback()
    }
    if (route.request().method() !== 'GET' || url.pathname.startsWith('/api/auth/') || url.searchParams.get('status') === 'running') {
      return route.fallback()
    }
    // The generated records have no files on the server: their pictures and icons are one plain picture.
    if (route.request().resourceType() === 'image') return route.fulfill({ contentType: 'image/svg+xml', body: pluginIcon(url.pathname) ?? PICTURE })
    const call = url.pathname + url.search
    const key = `${surface} ${route.request().headers()['accept-language']} ${call}`
    try {
      if (!reads.has(key)) {
        reads.set(key, route.fetch({ maxRetries: 3 }).then(async response => {
          const json = response.headers()['content-type']?.includes('application/json')
          return response.ok() ? { json, body: json ? await response.json() : undefined } : {}
        }))
      }
      const { json, body } = await reads.get(key)
      const reply = json === false || (mode === 'server' && !body) ? undefined
        : mode === 'server' ? { ...body, ...records('GET', url.pathname, body, { mode, now }) } : completeReply(surface, call, body, { mode, now })
      const text = JSON.stringify(reply ?? body ?? '')
      if (THIS_MACHINE.some(name => text.includes(name))) revealing.add(call)
      // `null` is a reply too: the server sends it as JSON.
      await (reply === undefined ? route.fallback() : route.fulfill({ contentType: 'application/json', body: JSON.stringify(reply) }))
    } catch (error) {
      // The page went on to another route, or the server closed the connection: the next read asks again.
      reads.delete(key)
      await route.abort().catch(() => {})
      if (error instanceof TypeError) console.error(key, error)
    }
  })
}

// A script that never ends leaves its page without an answer, and the run would wait for ever.
const answered = (page, reading) => Promise.race([reading, sleep(120_000, null, { ref: false }).then(() => { throw new Error(`${page.url()} stopped answering`) })])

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
    return await answered(page, ctx.storageState())
  } finally { await ctx.close() }
}

function inspectViewport({ catalogHeads, renderFailed }) {
  const doc = document.documentElement
  const area = document.querySelector('main') ?? document.body
  const isVisible = el => {
    const r = el.getBoundingClientRect()
    // What stands in a closed <details> has a box too: the browser itself says that it is not drawn.
    return r.width > 0 && r.height > 0 && el.checkVisibility() && !el.closest('[inert],[hidden]') && getComputedStyle(el).visibility !== 'hidden'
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
  // A column its neighbours left no room for: the words of its cells break letter by letter.
  const squeezed = new Set()
  const lines = el => {
    const text = document.createRange()
    text.selectNodeContents(el)
    return new Set([...text.getClientRects()].map(rect => Math.round(rect.top))).size
  }
  for (const cell of doc.clientWidth > 640 ? visible('.ds-table tbody td') : []) {
    if (cell.clientWidth < 128 && lines(cell) > 5) squeezed.add(cell.closest('table').rows[0].cells[cell.cellIndex]?.innerText ?? '')
  }
  // A button of a row that its table scrolled out of sight, and a name in the top bar that takes a second line.
  const hidden = doc.clientWidth > 640 ? [
    ...visible('.ds-row-actions .ds-btn').filter(el => {
      const box = el.closest('.ds-table-wrap').getBoundingClientRect(), rect = el.getBoundingClientRect()
      return rect.left < box.left - 1 || rect.right > box.right + 1
    }),
    ...[...document.querySelectorAll('header button bdi')].filter(name => lines(name) > 1),
  ].map(el => el.innerText || el.getAttribute('aria-label')).slice(0, 3) : []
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
    controls: controls.length, compact: compact.length, squeezed: [...squeezed], hidden,
    spaces, primaryTop, tableTop: row ? Math.round(row.getBoundingClientRect().top + scrollY) : null,
    rowTop: first ? Math.round(first.getBoundingClientRect().top + scrollY) : null,
    lang: doc.lang, dir: doc.dir, theme: doc.dataset.theme, ui: doc.dataset.uiTheme ?? 'standard',
    broken: renderFailed.some(title => area.innerText.includes(title)),
    rawKeys: shown.filter(text => keyPattern.test(text)).length,
  }
}

// Dead space, from the rendered boxes: a blank under the last content of a card, columns that end apart above another
// band, a card alone on its row, a short scroll area on a phone and an unused window.
function measureSpace() {
  const doc = document.documentElement
  const area = document.querySelector('main') ?? document.body
  const card = '.ds-card, .ds-table-card, .tg-panel, .tg-group'
  const round = Math.round
  const shown = el => el.checkVisibility({ visibilityProperty: true }) && !el.closest('[inert]')
  const name = el => {
    const heading = el.querySelector('h2, h3, legend, th, dt, p')?.textContent.trim().replace(/\s+/g, ' ').slice(0, 40)
    return [el.tagName.toLowerCase(), ...[...el.classList].slice(0, 3)].join('.') + (heading ? ` "${heading}"` : '')
  }
  // A card, or a bordered box inside one.
  const boxed = el => {
    if (el.matches(card)) return true
    if (el.matches('button, a, input, select, textarea')) return false
    const style = getComputedStyle(el)
    return parseFloat(style.borderTopWidth) > 0 && parseFloat(style.borderBottomWidth) > 0 && parseFloat(style.borderInlineStartWidth) > 0
      && parseFloat(style.borderTopLeftRadius) >= 8 && el.getBoundingClientRect().height >= 48
  }
  // What a reader sees: text, controls, pictures, bars and the edge of a box, each cut to the scroll areas around it.
  const ink = []
  const boxes = []
  const add = (el, rect, clip) => {
    const top = Math.max(rect.top, clip.top)
    const bottom = Math.min(rect.bottom, clip.bottom)
    if (bottom - top > 2 && rect.right - rect.left > 2) ink.push({ el, top, bottom, left: rect.left, right: rect.right })
  }
  const walk = (el, clip) => {
    const style = getComputedStyle(el)
    const rect = el.getBoundingClientRect()
    // An element without a box of its own is not hidden: its children are on the page.
    const box = style.display !== 'contents'
    if (box && !shown(el)) return
    if (box && (style.overflowX !== 'visible' || style.overflowY !== 'visible')) {
      clip = { top: Math.max(rect.top, clip.top), bottom: Math.min(rect.bottom, clip.bottom) }
      if (rect.width <= 2 || rect.height <= 2) return
      // The end of a list that scrolls is content, wherever the cut falls between two records.
      if (['auto', 'scroll'].includes(style.overflowY) && el.scrollHeight - el.clientHeight > 1) add(el, { ...rect.toJSON(), top: rect.bottom - 4 }, clip)
    }
    if (el.matches('svg, img, canvas, video, iframe, input, select, textarea, button, progress, meter, .ds-btn')) return add(el, rect, clip)
    if (box && boxed(el)) {
      // A box cut off by the scroll area around it has its end out of sight.
      if (rect.top >= clip.top - 1 && rect.bottom <= clip.bottom + 1) boxes.push(el)
      add(el, { ...rect.toJSON(), top: rect.bottom - 4 }, clip)
    }
    let empty = true
    for (const node of el.childNodes) {
      if (node.nodeType === Node.TEXT_NODE && node.data.trim()) {
        empty = false
        const range = document.createRange()
        range.selectNodeContents(node)
        add(node, range.getBoundingClientRect(), clip)
      } else if (node.nodeType === Node.ELEMENT_NODE) {
        empty = false
        walk(node, clip)
      }
    }
    // A painted bar, or the chip around an icon. A larger painted area is a background, not content.
    if (box && (empty || rect.height <= 64) && style.backgroundColor !== 'rgba(0, 0, 0, 0)') add(el, rect, clip)
  }
  walk(area, { top: -Infinity, bottom: Infinity })
  if (!ink.length) throw new Error('No content to measure')
  const inkIn = el => ink.filter(mark => mark.el !== el && el.contains(mark.el))

  // Cards with one role, such as the items of one list, and the tiles of a grid inside a card.
  const inGrid = el => getComputedStyle(el.parentElement).display === 'grid'
  const peers = el => el.parentElement.matches('[data-peers], [data-ds-kpi-strip]') || (el.matches(card) ? el.parentElement.matches('li') && inGrid(el.parentElement) : inGrid(el))
  const inner = []
  for (const el of boxes) {
    const rect = el.getBoundingClientRect()
    const style = getComputedStyle(el)
    const start = rect.top + parseFloat(style.paddingTop) + parseFloat(style.borderTopWidth)
    const stop = rect.bottom - parseFloat(style.paddingBottom) - parseFloat(style.borderBottomWidth)
    let reached = start
    let hole = 0
    for (const mark of inkIn(el).sort((x, y) => x.top - y.top)) {
      hole = Math.max(hole, mark.top - reached)
      reached = Math.max(reached, mark.bottom)
    }
    const space = round(stop - reached)
    if (reached > start && (space > 0 || hole > 24)) inner.push({ space, hole: round(hole), height: round(rect.height), peer: peers(el), at: name(el) })
  }

  // Boxes that share a line: rows by their top and bottom, columns by their sides.
  const lines = (items, start, stop) => {
    const out = []
    for (const item of [...items].sort((x, y) => x.rect[start] - y.rect[start])) {
      const last = out.at(-1)
      if (last && item.rect[start] < last.stop - 1) {
        last.items.push(item)
        last.stop = Math.max(last.stop, item.rect[stop])
      } else out.push({ items: [item], stop: item.rect[stop] })
    }
    return out.map(line => line.items)
  }
  const end = el => Math.max(...(boxed(el) ? [el.getBoundingClientRect().bottom] : []), ...inkIn(el).map(mark => mark.bottom))
  const pageEnd = Math.max(...ink.map(mark => mark.bottom))
  const childrenOf = el => [...el.children].flatMap(child => (getComputedStyle(child).display === 'contents' ? childrenOf(child) : [child]))
  const wizard = el => el.parentElement.matches('[data-ds-wizard]')
  const outer = []
  const orphans = []
  const uneven = []
  for (const el of area.querySelectorAll('*')) {
    if (el.closest('table, svg, nav, [role="toolbar"]')) continue
    const style = getComputedStyle(el)
    const grid = style.display.endsWith('grid')
    const side = grid || (style.display === 'flex' && style.flexDirection.startsWith('row')) || style.columnWidth !== 'auto' || style.columnCount !== 'auto'
    if (!side || !shown(el)) continue
    const width = el.getBoundingClientRect().width
    const children = childrenOf(el).filter(child => shown(child) && !['absolute', 'fixed'].includes(getComputedStyle(child).position))
      .map(child => ({ child, rect: child.getBoundingClientRect() })).filter(({ rect }) => rect.width > 2 && rect.height > 2)
    if (!children.length || width < 280) continue
    const rows = lines(children, 'top', 'bottom')
    for (const row of rows) {
      const sides = lines(row, 'left', 'right').filter(items => Math.max(...items.map(({ rect }) => rect.width)) >= Math.max(160, width * 0.15))
      const ends = sides.map(items => Math.max(...items.map(({ child }) => end(child)))).filter(Number.isFinite)
      if (ends.length < 2) continue
      const space = round(Math.max(...ends.slice(1).map((value, i) => Math.abs(value - ends[i]))))
      // The space beside the last content of the page is the end of the page, not a gap in it.
      const last = Math.max(...ends) >= pageEnd - 1
      // The summary beside a wizard's step is as tall as its content, and follows the reader down a long step.
      if (space > 8 && !wizard(el)) outer.push({ space, last, at: name(el) })
    }
    // Cards that stand side by side: peers are equal, and other neighbours are not equal by a few pixels less. A step
    // beside its summary and a form beside its code preview are not cards of one kind.
    for (const row of wizard(el) ? [] : rows) {
      if (row.some(({ child }) => child.matches('[data-code-block]'))) continue
      const cards = row.map(({ child, rect }) => ({ child, rect: boxed(child) ? child.getBoundingClientRect() : null, own: rect })).filter(({ rect }) => rect)
      if (cards.length < 2 || cards.length !== row.length || lines(row, 'left', 'right').length !== row.length) continue
      const differ = side => Math.max(...cards.map(({ rect }) => rect[side])) - Math.min(...cards.map(({ rect }) => rect[side]))
      const height = differ('height')
      if (el.matches('[data-peers], [data-ds-kpi-strip]') ? height > 1 || differ('width') > 1 : height > 1 && height <= 48) {
        uneven.push({ height: round(height), width: round(differ('width')), at: name(el) })
      }
    }
    // Cards side by side: none alone on the last row. The tiles inside a card are as many as the server has.
    const isCard = el => el.matches(`${card}, .ds-held`) || el.parentElement.matches('[data-ds-kpi-strip]')
    if (!children.every(({ child }) => isCard(child) || (child.children.length === 1 && isCard(child.firstElementChild))) || children.some(({ rect }) => rect.width < 120)) continue
    const most = Math.max(...rows.map(row => row.length), grid ? style.gridTemplateColumns.split(' ').filter(track => parseFloat(track) > 0).length : 1)
    const last = rows.at(-1)
    const alone = last.length === 1 && last[0].rect.width < width * 0.7
    if (most > 1 && alone) orphans.push({ cards: children.length, columns: most, last: last.length, at: name(el) })
  }

  // Cards that touch: less than 8 pixels between two of them.
  const crowded = []
  const cards = [...area.querySelectorAll(card)].filter(el => shown(el) && !el.parentElement.closest(card)).map(el => ({ el, rect: el.getBoundingClientRect() }))
  for (const [i, { el, rect }] of cards.entries()) {
    for (const { rect: other } of cards.slice(i + 1)) {
      const apart = { x: Math.max(other.left - rect.right, rect.left - other.right), y: Math.max(other.top - rect.bottom, rect.top - other.bottom) }
      const space = round(Math.max(apart.x, apart.y))
      if (space < 8) crowded.push({ space, at: name(el) })
    }
  }

  // A word that a badge, a cell or a button breaks across two lines. Addresses, paths and codes may break.
  // Text for screen readers only is clipped to a pixel, but a range over it has its full width and its lines.
  const spoken = el => Boolean(el.closest('.sr-only')) || Math.min(el.getBoundingClientRect().width, el.getBoundingClientRect().height) <= 1
  const broken = []
  for (const el of area.querySelectorAll('.ds-badge, .ds-btn, button, td, th')) {
    if (!shown(el)) continue
    const nodes = document.createTreeWalker(el, NodeFilter.SHOW_TEXT)
    for (let node = nodes.nextNode(); node && broken.length < 20; node = nodes.nextNode()) {
      if (spoken(node.parentElement) || !shown(node.parentElement)) continue
      for (const { 0: word, index } of node.data.matchAll(/(?<=^|\s)\p{L}{3,24}(?=$|[\s.,:;!?…])/gu)) {
        const range = document.createRange()
        range.setStart(node, index)
        range.setEnd(node, index + word.length)
        const lines = [...range.getClientRects()].filter(rect => rect.width > 0)
        if (lines.length > 1 && Math.abs(lines.at(-1).top - lines[0].top) > 4) broken.push({ word, at: name(el) })
      }
    }
  }

  // A column's header and its cells share one edge: the start, the end or the middle of what they show, within 2 pixels.
  const edges = []
  for (const table of area.querySelectorAll('table')) {
    const heads = [...table.querySelectorAll('thead tr:last-child > *')]
    const rows = [...table.querySelectorAll('tbody tr')].filter(row => row.children.length === heads.length)
    if (!shown(table) || !rows.length) continue
    for (const [i, head] of heads.entries()) {
      const extent = (el, parts) => {
        const rects = parts(el).map(part => part.getBoundingClientRect()).filter(rect => rect.width > 2 && rect.height > 2)
        return rects.length ? [Math.min(...rects.map(rect => rect.left)), Math.max(...rects.map(rect => rect.right))] : null
      }
      const texts = el => {
        const out = []
        const nodes = document.createTreeWalker(el, NodeFilter.SHOW_TEXT)
        for (let node = nodes.nextNode(); node; node = nodes.nextNode()) {
          if (!node.data.trim() || spoken(node.parentElement) || !node.parentElement.checkVisibility({ visibilityProperty: true })) continue
          const range = document.createRange()
          range.selectNodeContents(node)
          out.push(range)
        }
        return out
      }
      const painted = el => getComputedStyle(el).backgroundColor !== 'rgba(0, 0, 0, 0)'
      // A place of the row's actions is painted to cover what scrolls under it; it is a cell, not a control.
      const controls = el => [...el.querySelectorAll('*')].filter(part => shown(part) && !part.matches('.ds-row-actions > *')
        && (part.matches('.ds-btn, .ds-badge, button, input, select, svg, img, meter, progress, [role="switch"]') || painted(part)))
      const title = extent(head, texts)
      const cells = rows.map(row => extent(row.children[i], el => [...texts(el), ...controls(el)])).filter(Boolean)
      if (!title || !cells.length) continue
      // A row can leave a place of its actions empty, so the places of all rows count; `jumping` compares the rows.
      if (rows[0].children[i].matches('.ds-row-actions')) cells.splice(0, cells.length, [Math.min(...cells.map(cell => cell[0])), Math.max(...cells.map(cell => cell[1]))])
      const off = [([start]) => start, ([, stop]) => stop, ([start, stop]) => (start + stop) / 2]
        .map(edge => cells.map(cell => Math.abs(edge(cell) - edge(title))).sort((x, y) => x - y)[Math.floor(cells.length * 0.9)])
      if (Math.min(...off) > 2) edges.push({ column: head.textContent.trim().slice(0, 40), start: round(off[0]), end: round(off[1]), at: name(table) })
    }
  }

  // The same action starts at the same edge in every row of a table. An icon button is known by its icon.
  const jumping = []
  for (const table of innerWidth > 640 ? area.querySelectorAll('table') : []) {
    if (!shown(table)) continue
    const starts = new Map()
    for (const button of table.querySelectorAll('tbody td .ds-btn')) {
      const action = button.textContent.trim() || [...(button.querySelector('svg')?.classList ?? [])].find(name => /^lucide-/.test(name))
      const rect = button.getBoundingClientRect()
      if (action && shown(button)) starts.set(action, [...(starts.get(action) ?? []), doc.dir === 'rtl' ? -rect.right : rect.left])
    }
    for (const [action, at] of starts) {
      const apart = round(Math.max(...at) - Math.min(...at))
      if (apart > 2) jumping.push({ action: action.slice(0, 40), apart, at: name(table) })
    }
  }

  const scrolls = innerWidth < 600 ? [...area.querySelectorAll('*')].filter(el => !el.matches('textarea')
    && ['auto', 'scroll'].includes(getComputedStyle(el).overflowY) && shown(el) && el.scrollHeight - el.clientHeight > 1)
    .map(el => ({ content: el.scrollHeight, view: el.clientHeight, at: name(el) })) : []

  // The components in reading order, each with its band, its place and the height of its content.
  const parts = [...area.querySelectorAll(`${card}, [data-ds-kpi-strip]`)].filter(el => shown(el) && !el.parentElement.closest(`${card}, [data-ds-kpi-strip]`))
    .map(el => ({ el, rect: el.getBoundingClientRect() })).filter(({ rect }) => rect.height > 2)
  const bands = lines(parts, 'top', 'bottom').map(band => band.map(({ el, rect }) => ({
    at: name(el), width: round(rect.width), height: round(rect.height),
    natural: round(rect.height - Math.max(0, inner.find(item => item.at === name(el) && item.height === round(rect.height))?.space ?? 0)),
  })))

  const box = area.getBoundingClientRect()
  const around = area.parentElement.getBoundingClientRect()
  const navigation = innerWidth >= 960 ? document.querySelector('.tg-nav, .ds-sidebar') : null
  return {
    inner, outer, orphans, uneven, crowded, edges, jumping, scrolls, bands, broken,
    content: { width: round(box.width), available: round(around.width), offCentre: round(Math.abs((box.left - around.left) - (around.right - box.right))) },
    navigationShort: navigation ? round(Math.max(0, doc.scrollHeight - scrollY - navigation.getBoundingClientRect().bottom)) : 0,
  }
}

const LIMITS = { inner: 24, hole: 120, outer: 120, end: 240, content: 1680 }
// Gaps that a page keeps on purpose, each with the largest size it was measured at: a larger one, or another signal on
// the same page, still fails. The run names every one it meets.
const KEPT = [
  { route: '/files/manager', signal: 'outer-gap', size: 385, reason: 'the folder tree is as tall as the folders it shows' },
  { route: '/files/web-disk', signal: 'outer-gap', size: 372, reason: 'the cards keep their order, and the scripts are the last and shortest' },
  { route: '/files/web-disk', signal: 'uneven-peers', size: 38, reason: 'the cards keep their order, and the scripts are the last and shortest' },
  { route: '/files/backup', signal: 'outer-gap', size: 246, reason: 'the list grows with the number of snapshots' },
  { route: '/server-information', signal: 'outer-gap', size: 300, reason: 'the cards keep their order, and three service tiles need more than half of a tablet' },
  { route: '/software/php', signal: 'first-screen', size: 1297, reason: 'the version and the settings stand above the slow pages' },
  { route: '/software/packages', signal: 'first-screen', size: 652, reason: 'the number tiles and the package search stand above the table' },
  { route: '/whm/security/firewall', signal: 'outer-gap', size: 302, reason: 'a long list of blocked addresses scrolls beside the test of one address' },
  { route: '/whm/software/composer', signal: 'first-screen', size: 614, reason: 'the site is chosen above the packages it holds' },
  { route: '/whm/software/php', signal: 'outer-gap', size: 247, reason: 'the preview of php.ini holds only the upload sizes and the values that were changed' },
  { route: '/mail/inbox', signal: 'outer-gap', size: 167, reason: 'folders and messages share one frame, and a mailbox with two messages is shorter than its folders' },
  { route: '/mail/calendar', signal: 'inner-gap', size: 74, reason: 'the last week of a month can be empty' },
  { route: '/mail/settings/calendars', signal: 'outer-gap', size: 479, reason: 'the list of groups is the page, and the facts of the address book stand beside it' },
  { route: '/mail/settings/calendars', signal: 'uneven-peers', size: 47, reason: 'the list of groups is the page, and the facts of the address book stand beside it' },
  { route: '/mail/settings/forwarders', signal: 'first-screen', size: 332, reason: 'a notice of the account owner stands above the table' },
  { route: '/mail/overview', signal: 'uneven-peers', size: 27, reason: 'on a tablet the folder tiles are taller than the four facts beside them' },
  { route: '/databases/phppgadmin', signal: 'uneven-peers', size: 37, reason: 'on a tablet two facts take a second line' },
  { route: '/mail/folders', signal: 'header-edge', size: 16, reason: 'a folder inside another one stands one step further in' },
  { route: '/whm?view=overview', signal: 'outer-gap', size: 273, reason: 'the audit log of a new server has only a few records' },
  { route: '/whm/monitoring/health/ops-assistant', signal: 'uneven-peers', size: 40, reason: 'equal cards leave 218 pixels blank as soon as the agent is on' },
  { route: '/whm/panel/branding', signal: 'outer-gap', size: 305, reason: 'an installed theme and an uploaded logo: a list held to its neighbour shows one theme only' },
  { route: '/whm/support', signal: 'uneven-peers', size: 44, reason: 'a support contact nobody has set yet is shorter than the list beside it' },
  { route: '/whm/move-server', signal: 'uneven-peers', size: 34, reason: 'one card grows with the servers used before' },
  { route: '/whm/transfers', signal: 'uneven-peers', size: 48, reason: 'one card grows with the number of saved credentials' },
  { route: '/whm/server/nodes', signal: 'outer-gap', size: 182, reason: 'only a server with a single member' },
  { route: '/whm/server/nodes', signal: 'uneven-peers', size: 30, reason: 'only a server with a single member' },
  { route: '/whm/server/trusted-proxies', signal: 'outer-gap', size: 303, reason: 'no active range to list' },
  { route: '/whm/server/terminal', signal: 'inner-gap', size: 397, reason: 'the console is empty before sign-in' },
  { route: '/whm/server/upgrade', signal: 'first-screen', size: 562, reason: 'the state of the upgrade stands above the list of releases' },
  { route: '/whm/server/upgrade', signal: 'inner-gap', size: 143, reason: 'on a phone the count of missing packages stands beside the longer record of the last upgrade' },
  { route: '/whm/services/certificates', signal: 'first-screen', size: 357, reason: 'a notice of a closed service stands above the table' },
]
const sizeOf = {
  'inner-gap': ({ inner }) => Math.max(0, ...inner.flatMap(({ space, hole, height, peer }) => [space > (peer ? height / 2 : LIMITS.inner) ? space : 0, hole > LIMITS.hole ? hole : 0])),
  'outer-gap': ({ outer }) => Math.max(0, ...outer.filter(({ space, last }) => space > (last ? LIMITS.end : LIMITS.outer)).map(({ space }) => space)),
  'uneven-peers': ({ uneven }) => Math.max(0, ...uneven.map(({ height, width }) => Math.max(height, width > 1 && height <= 1 ? width : 0))),
  'header-edge': ({ edges }) => Math.max(0, ...edges.map(({ start, end }) => Math.min(start, end))),
  'first-screen': (_space, { tableTop }) => tableTop,
}
const keptGap = (result, failure) => KEPT.find(({ route, signal, size }) => route === result.route && signal === failure && sizeOf[signal](result.space, result) <= size)
function spaceFailures({ inner, outer, orphans, uneven, crowded, edges, jumping, scrolls, broken, content, navigationShort }) {
  return [
    // Peers and tiles take the height of their row: only one that is half empty is a finding.
    inner.some(({ space, hole, height, peer }) => space > (peer ? height / 2 : LIMITS.inner) || hole > LIMITS.hole) && 'inner-gap',
    outer.some(({ space, last }) => space > (last ? LIMITS.end : LIMITS.outer)) && 'outer-gap',
    orphans.length && 'orphan-card',
    uneven.length && 'uneven-peers',
    crowded.length && 'crowding',
    edges.length && 'header-edge',
    jumping.length && 'action-edge',
    broken.length && 'broken-word',
    scrolls.length && 'nested-scroll',
    (Math.abs(content.width - Math.min(content.available, LIMITS.content)) > 1 || content.offCentre > 1) && 'content-width',
    navigationShort > 1 && 'navigation-height',
  ].filter(Boolean)
}

// The measurement is checked on a page with known gaps before every run: one that sees nothing would pass every page.
async function checkMeasurement(browser) {
  const page = await browser.newPage({ viewport: { width: 1000, height: 800 } })
  try {
    const card = (name, height) => `<div class="ds-card"><h2>${name}</h2><p style="block-size:${height}px;background:#eee"></p></div>`
    const band = (align, first, second) => `<div style="display:grid;grid-template-columns:1fr 1fr;align-items:${align}">${first}${second}</div>`
    await page.setContent(`<style>* { margin: 0; box-sizing: border-box } .ds-card { padding: 24px }</style><div><main><div style="display:contents">
      ${band('stretch', card('Tall', 400), card('Stretched', 100))}${band('start', card('Long', 400), card('Short', 100))}
      ${band('start', card('Near', 130), card('Nearly', 100))}
      <table style="inline-size:900px"><thead><tr><th style="text-align:start">Name</th><th style="text-align:start">Hits</th><th style="text-align:start">Actions</th></tr></thead>
        <tbody><tr><td>nginx</td><td style="text-align:end">4,204</td><td><b class="ds-btn">Logs</b></td></tr>
        <tr><td>cron</td><td style="text-align:end">12</td><td><b class="ds-btn">Start</b> <b class="ds-btn">Logs</b></td></tr></tbody></table>
      ${card('Close', 40)}${band('start', card('End', 400), card('Beside', 100))}</div></main></div>`)
    const gaps = ({ inner, outer, uneven }) => [inner.map(gap => gap.space), outer.map(gap => [gap.space, gap.last]), uneven.map(row => row.height)]
    const space = await page.evaluate(measureSpace)
    const found = JSON.stringify([...gaps(space), space.crowded.length, space.edges.map(edge => edge.column), space.jumping.map(item => item.action)])
    if (found !== '[[300],[[300,false],[30,false],[300,true]],[30],12,["Hits"],["Logs"]]') throw new Error(`The measurement is wrong: ${found}`)
    // A form beside its code preview, and two wizards' steps beside their summaries, the second at the end of the page. In the tables an
    // action that one row does not have and a switch with a hidden label; only the header of the second actions is off.
    const actions = (head, start) => `<table style="inline-size:900px"><thead><tr><th style="text-align:end">${head} on</th><th style="text-align:start;padding-inline-start:${start}px">${head}</th></tr></thead><tbody>
      ${['visible', 'hidden'].map(first => `<tr><td style="text-align:end"><span class="sr-only" style="position:absolute;inline-size:1px;overflow:hidden;white-space:nowrap">Use this rule for every account</span><button style="inline-size:44px"></button></td>
        <td class="ds-row-actions"><b class="ds-btn" style="visibility:${first}">Acknowledge</b> <b class="ds-btn">Delete</b></td></tr>`).join('')}</tbody></table>`
    await page.setContent(`<style>* { margin: 0; box-sizing: border-box } .ds-card { padding: 24px } td, th { padding: 0 }</style><div><main>
      ${actions('Right', 0)}${actions('Wrong', 40)}
      ${band('start', card('Form', 130), card('Preview', 100).replace('class', 'data-code-block class'))}
      ${`<div data-ds-wizard>${band('start', card('Step', 400), card('Summary', 100))}</div>`.repeat(2)}</main></div>`)
    const forms = await page.evaluate(measureSpace)
    const approved = JSON.stringify([...gaps(forms), forms.edges.map(edge => edge.column)])
    if (approved !== '[[],[[30,false]],[],["Wrong"]]') throw new Error(`An approved form is reported: ${approved}`)
    // Two buttons of a row stand outside their table: the one in a closed <details> is not on the page.
    await page.setContent(`<main><div class="ds-table-wrap" style="inline-size:200px;overflow:hidden"><div class="ds-row-actions" style="inline-size:600px;padding-inline-start:300px">
      <button class="ds-btn">Out of sight</button><details><summary>More</summary><button class="ds-btn">Folded</button></details></div></div></main>`)
    const { hidden } = await page.evaluate(inspectViewport, shownText)
    if (hidden.join() !== 'Out of sight') throw new Error(`A button out of sight is not told from a folded one: ${hidden}`)
    const [{ route, signal, size }] = KEPT
    const kept = space => Boolean(keptGap({ route, space: { outer: [{ space, last: true }] } }, signal))
    if (!kept(size) || kept(size + 1)) throw new Error('A kept gap is not held to its size')
  } finally { await page.close() }
}

async function exercise(browser, base, storage, surface, settings, paths) {
  const ctx = await localContext(browser, base, settings, storage)
  await completeReads(ctx, base, surface, settings.data)
  if (settings.offline) {
    await ctx.route(base + '/api/auth/context', async route => {
      const response = await route.fetch()
      await route.fulfill({ response, json: { ...await response.json(), offlineMode: true } })
    })
  }
  try {
    const page = await ctx.newPage()
    const errors = []
    const thrown = []
    const codes = new Set()
    const requests = new Set()
    page.setDefaultTimeout(30_000)
    const ask = (...args) => answered(page, page.evaluate(...args))
    page.on('pageerror', e => errors.push(e.name))
    page.on('console', message => { if (/^\w*Error\b/.test(message.text())) thrown.push(message.text().slice(0, 300)) })
    page.on('response', r => {
      if (r.status() >= 400 && new URL(r.url()).pathname.startsWith('/api/')) codes.add(r.status())
    })
    page.on('request', r => {
      if (['script', 'fetch', 'xhr'].includes(r.resourceType())) requests.add(r)
    })
    for (const event of ['requestfailed', 'requestfinished']) page.on(event, r => requests.delete(r))
    for (const [i, route] of paths.entries()) {
      errors.length = 0
      thrown.length = 0
      codes.clear()
      const url = urlFor(base, route, settings)
      if (!i || !storage) {
        await page.goto(url, { waitUntil: 'domcontentloaded' })
        await answered(page, injectTestScript(page, axe))
      } else {
        await ask(href => {
          window.previousHeading = document.querySelector('main h1')
          history.pushState({ idx: (history.state?.idx ?? 0) + 1 }, '', href)
          dispatchEvent(new PopStateEvent('popstate', { state: history.state }))
          scrollTo(0, 0)
        }, url)
      }
      // A history event changes the URL before React commits the new workspace. Wait until
      // the previous route's heading has detached and the next page has finished loading.
      const settle = async () => {
        // Long enough for a busy machine; a page that is ready goes on at once.
        const limit = Date.now() + 30_000
        do {
          const ready = await ask(async () => {
            await new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(() => resolve())))
            const main = document.querySelector('main')
            return !window.previousHeading?.isConnected && main?.querySelector('h1')?.getClientRects().length &&
              main.innerText.trim() && !main.querySelector('[aria-busy="true"],.ds-skeleton')
          })
          if (ready && !requests.size) return true
          await page.waitForTimeout(35)
        } while (Date.now() < limit)
        return false
      }
      let settled = await settle()
      await ask(() => document.fonts.ready)
      const tabs = page.locator('main [role="tablist"]').first().locator('[role="tab"]:not([disabled])')
      const names = everyTab ? (await tabs.allTextContents()).slice(1) : []
      for (const [view, tab] of [null, ...names].entries()) {
        if (tab !== null) {
          await tabs.nth(view).click()
          // A row under the pointer is painted: it would count as what its cells show.
          await page.mouse.move(0, 0)
          settled = await settle()
        }
        for (const width of widths) {
          await page.setViewportSize({ width, height: width < 600 ? 844 : 900 })
          await ask(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(() => resolve()))))
          let metrics = await ask(inspectViewport, shownText)
          if (metrics.busy && !metrics.headings) {
            await page.locator('main h1').first().waitFor({ state: 'visible', timeout: 5000 }).catch(() => {})
            await ask(() => document.fonts.ready)
            metrics = await ask(inspectViewport, shownText)
          }
          const space = storage ? await ask(measureSpace) : null
          const failures = []
          if (!metrics.content) failures.push('blank')
          if (width >= 1200 && tab === null && (metrics.primaryTop
            ? metrics.primaryTop > 260
            : metrics.tableTop > 290 || metrics.rowTop > 340)) failures.push('first-screen')
          if (!settled) failures.push('loading')
          if (metrics.headings !== 1) failures.push('heading')
          if (new URL(page.url()).pathname !== new URL(url).pathname) failures.push('redirect')
          if (metrics.overflow > 1) failures.push('overflow')
          if (metrics.squeezed.length) failures.push('squeezed')
          if (metrics.hidden.length) failures.push('hidden-action')
          if (metrics.broken) failures.push('render')
          if (metrics.lang !== settings.lang || metrics.dir !== (settings.lang === 'ar' ? 'rtl' : 'ltr')) failures.push('locale')
          if (metrics.theme !== settings.theme || metrics.ui !== settings.ui) failures.push('theme')
          if (errors.length) failures.push('pageerror')
          if (metrics.rawKeys) failures.push('raw-key')
          if (space) failures.push(...spaceFailures(space))
          const violations = rules && (width === widths[0] || (width === 1280 && settings.theme === 'light'))
            ? await ask(async () => {
              const report = await window.axe.run(document, {
                runOnly: { type: 'tag', values: ['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa', 'wcag22aa'] },
                resultTypes: ['violations'],
              })
              return report.violations.map(v => ({ id: v.id, count: v.nodes.length, impact: v.impact,
                elements: [...new Set(v.nodes.map(n => n.html.match(/^<([a-z0-9-]+)/i)?.[1]))] }))
            }) : null
          if (violations?.some(v => ['serious', 'critical'].includes(v.impact))) failures.push('accessibility')
          results.push({
            surface, route, tab, data: settings.data, expectedTheme: settings.theme, expectedLayout: settings.ui, expectedLanguage: settings.lang,
            offline: Boolean(settings.offline), width, ...metrics, space, failures, violations, httpErrors: [...codes], thrown: [...thrown], inFlight: requests.size,
          })
          if (screenshots && shotWidths.includes(width) && settings.theme === colors[0]) {
            const slug = route.replace(/[^a-z0-9-]/gi, '_') + (tab === null ? '' : `-tab${view}`) + (settings.offline ? '-offline' : '')
            await page.screenshot({ fullPage: true, path: resolve(out, [surface, settings.ui, slug, settings.data, settings.lang, width].join('-') + '.png') })
          }
        }
      }
    }
  } finally { await ctx.close() }
}

const known = new Set([...publicPages, ...surfaces.flatMap(surface => layouts.flatMap(ui => inventory(surface, ui)))])
if ([...select].some(path => !known.has(path))) throw new Error('Unknown route for selected surfaces')

const browser = await chromium.launch({ headless: true })
try {
  await checkMeasurement(browser)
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
      const modes = data.flatMap(records => languages.flatMap(lang => colors.map(theme => ({ data: records, lang, theme }))))
      const measure = async (ui, mode, routes) => {
        const settings = { ui, ...mode }
        if (auth.length) await exercise(browser, base, undefined, surface, settings, auth)
        if (auth.includes('/login')) await exercise(browser, base, undefined, surface, { ...settings, offline: true }, ['/login'])
        if (routes.length) await exercise(browser, base, storage, surface, settings, routes)
        console.log(surface, ui, mode.data, mode.lang, mode.theme, routes.length + auth.length, 'routes', widths.length, 'widths')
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
  results.sort((a, b) => [a.surface, a.ui, a.data, a.lang, a.theme, a.route, a.tab, a.offline, a.width].join('|')
    .localeCompare([b.surface, b.ui, b.data, b.lang, b.theme, b.route, b.tab, b.offline, b.width].join('|')))
  writeFileSync(resolve(out, 'measurements.json'), JSON.stringify(results), { mode: 0o600 })
}
const failed = results.filter(r => r.failures.some(failure => !keptGap(r, failure)))
const kept = new Set(results.flatMap(r => r.failures.map(failure => keptGap(r, failure)).filter(Boolean)))
for (const { route, signal, size, reason } of kept) console.log('kept:', route, signal, `up to ${size} pixels,`, reason)
console.log(results.length, 'measurements', failed.length, 'failed')
if (revealing.size) console.log('These replies name this machine; give them neutral data in reply-records.mjs:', [...revealing].join(', '))
if (!results.length || failed.length || revealing.size) process.exitCode = 1
