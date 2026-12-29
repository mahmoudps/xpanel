// Exercise the file manager with a synthetic account and no server: the folder field of its copy and move dialogs, and a
// folder too large for one answer.
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { injectTestScript } from '../browser/csp-violations.mjs'

const root = resolve(import.meta.dirname, '../..')
const dist = resolve(root, 'apps/ui/dist')
const origin = 'https://xpanel.invalid:2083'
const home = '/files/manager'
const files = '/api/accounts/demo/files'
const shots = process.argv.find(arg => arg.startsWith('--shots='))?.slice(8)
const axe = readFileSync(new URL(import.meta.resolve('axe-core/axe.min.js')), 'utf8')
process.env.PLAYWRIGHT_BROWSERS_PATH ??= resolve(root, '.tools/playwright-browsers')
const { chromium, expect } = await import('@playwright/test')

async function check(browser, language, theme, width) {
  const ar = language === 'ar'
  const text = (en, arabic) => (ar ? arabic : en)
  const context = await browser.newContext({
    offline: true, serviceWorkers: 'block', colorScheme: theme, viewport: { width, height: 900 },
  })
  const auth = { surface: 'xpanel', entryPoint: 'xpanel', mfaMode: 'disabled' }
  const responses = {
    '/api/auth/context': {
      ...auth, defaultLocale: language, externalProviders: [], offlineMode: false,
      branding: { productName: 'xPanel', defaultTheme: theme, defaultDensity: 'comfortable' },
    },
    '/api/auth/me': {
      ...auth, home: '/home', disabledFeatures: [],
      principal: { kind: 'user', id: 'demo', accountId: 'demo', username: 'demo', login: 'demo' },
      preferences: { language, theme, density: 'comfortable' },
    },
    '/api/auth/ui-preferences': { state: 'default', uiTheme: 'tools-grid', stylesheet: null, revision: 'offline' },
  }
  const kinds = new Map([
    ['mail', 'directory'], ['logs', 'directory'], ['public_html', 'directory'], ['public_html2', 'directory'], ['new', 'directory'], ['notes.txt', 'file'],
    ['public_html/assets', 'directory'], ['public_html/assets/images', 'directory'], ['public_html/index.html', 'file'],
    ['logs/index.html', 'file'],
  ])
  const parent = path => path.slice(0, Math.max(0, path.lastIndexOf('/')))
  const item = path => ({
    name: path.split('/').at(-1), path, kind: kinds.get(path), sizeBytes: 12, mode: 0o640, mtime: '2026-01-01T10:00:00Z',
  })
  const messages = Array.from({ length: 30_340 }, (_, i) => `1766${100_000 + i}.M${i}P12.server.example,S=9120,W=9300`)
  const changes = []
  const unexpected = []
  const refuse = (route, status, code, message) =>
    route.fulfill({ status, contentType: 'application/problem+json', json: { code, status, message, title: code, detail: message } })
  try {
    await context.routeWebSocket('**/*', () => {})
    await context.route('**/*', async route => {
      const request = route.request()
      const url = new URL(request.url())
      const path = url.pathname
      if (url.origin === origin && request.method() === 'GET') {
        if (path === home) return route.fulfill({ path: resolve(dist, 'index.html') })
        if (/^\/(assets|fonts\/plex)\/[\w.-]+\.(js|css|woff2|svg|png)$/.test(path)) {
          return route.fulfill({ path: resolve(dist, path.slice(1)) })
        }
        if (Object.hasOwn(responses, path)) return route.fulfill({ json: responses[path] })
        if (path.startsWith('/api/')) return refuse(route, 403, 'FORBIDDEN', 'not part of this check')
      }
      if (url.origin === origin && request.method() === 'POST' && path === files) {
        const body = request.postDataJSON()
        if (body.op === 'list' || body.op === 'browse') {
          if (body.path && kinds.get(body.path) !== 'directory') return refuse(route, 404, 'NOT_FOUND', 'no such folder')
          if (body.path === 'new') {
            const found = messages.filter(name => name.toLowerCase().includes(body.search.toLowerCase()))
            const start = (body.page - 1) * body.pageSize
            const entries = found.slice(start, start + body.pageSize).map(name => ({ ...item(`new/${name}`), kind: 'file' }))
            return route.fulfill({ json: { entries, total: found.length, paged: true, unlisted: 0 } })
          }
          const entries = [...kinds.keys()].filter(key => parent(key) === body.path && key).map(item)
          return route.fulfill({ json: body.op === 'list' ? { entries } : { entries, total: entries.length, paged: false, unlisted: 0 } })
        }
        changes.push(body)
        if (body.op === 'mkdir') kinds.set(body.path, 'directory')
        else if (body.op === 'copy') kinds.set(body.destination, kinds.get(body.path))
        else if (body.op === 'move') { kinds.set(body.destination, kinds.get(body.path)); kinds.delete(body.path) }
        else return refuse(route, 400, 'VALIDATION', 'unsupported')
        return route.fulfill({ json: item(body.destination ?? body.path) })
      }
      unexpected.push(request.method() + ' ' + path)
      return route.abort()
    })
    const page = await context.newPage()
    page.setDefaultTimeout(8000)
    page.on('pageerror', e => unexpected.push(e.message))
    await page.goto(origin + home)
    const main = page.getByRole('main')
    const open = async label => {
      await main.locator('tbody tr').filter({ hasText: 'index.html' }).locator('button[aria-haspopup=menu]').click()
      await page.getByRole('menuitem', { name: label, exact: true }).click()
    }
    await main.locator('tbody').getByText('public_html', { exact: true }).first().click()
    await expect(main.locator('tbody').getByText('index.html', { exact: true })).toBeVisible()

    const dialog = page.getByRole('dialog')
    const input = dialog.getByRole('combobox')
    const status = dialog.getByRole('status')
    const apply = dialog.getByRole('button', { name: text('Apply', 'تطبيق'), exact: true })
    const option = name => dialog.getByRole('option', { name, exact: true })
    await open(text('Copy to...', 'نسخ إلى...'))

    // The file is already in the folder the dialog starts from.
    await expect(input).toBeFocused()
    await expect(input).toHaveValue('public_html')
    await expect(status).toHaveText(text('Already in this folder: index.html', 'موجود في هذا المجلد: index.html'))
    await expect(apply).toBeDisabled()
    await expect(option('public_html/assets')).toBeVisible()
    if (shots) await page.screenshot({ path: `${shots}/folder-${language}-${theme}-${width}-start.png` })

    // Typing narrows the folders, and the keyboard completes the path.
    await input.fill('public_html/as')
    await expect(status).toHaveText(text('This folder does not exist', 'هذا المجلد غير موجود'))
    await expect(apply).toBeDisabled()
    await input.press('Tab')
    await expect(input).toHaveValue('public_html/assets')
    await expect(status).toHaveText(text('This folder exists', 'هذا المجلد موجود'))
    await expect(apply).toBeEnabled()
    await expect(option('public_html/assets/images')).toBeVisible()
    await injectTestScript(page, axe)
    const issues = await page.evaluate(async () => {
      const { violations } = await window.axe.run(document, { runOnly: ['wcag2a', 'wcag2aa', 'wcag21aa', 'wcag22aa'] })
      return violations.map(v => `${v.id} ${v.nodes[0]?.html.slice(0, 160)}`)
    })
    assert.deepEqual(issues, [])
    assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth))
    assert.ok(await dialog.evaluate(node => node.scrollWidth <= node.clientWidth))
    if (shots) await page.screenshot({ path: `${shots}/folder-${language}-${theme}-${width}-typed.png` })

    // Picking with the pointer walks up and down; a file and a pasted absolute path are understood.
    await option(text('Parent folder', 'المجلد الأعلى')).click()
    await expect(input).toHaveValue('public_html')
    await option(text('Parent folder', 'المجلد الأعلى')).click()
    await expect(input).toHaveValue('')
    await expect(status).toHaveText(text('Account home folder', 'المجلد الرئيسي للحساب'))
    await input.fill('notes.txt')
    await expect(status).toHaveText(text('This is a file, not a folder', 'هذا ملف وليس مجلداً'))
    await expect(apply).toBeDisabled()
    await input.fill('../etc')
    await expect(status).toHaveText(text('Enter a path inside the account, without . or ..', 'أدخل مساراً داخل الحساب من دون . أو ..'))
    await expect(apply).toBeDisabled()
    await input.fill('/home/demo/mail')
    await expect(input).toHaveValue('mail')
    await expect(status).toHaveText(text('This folder exists', 'هذا المجلد موجود'))

    // A missing folder can be created in place, then takes the copy.
    await input.fill('mail/archive')
    await dialog.getByRole('button', { name: text('Create folder', 'إنشاء المجلد') }).click()
    await expect(status).toHaveText(text('This folder exists', 'هذا المجلد موجود'))
    await apply.click()
    await expect(dialog).toHaveCount(0)

    // Escape closes the folder list before the dialog.
    await open(text('Move to...', 'نقل إلى...'))
    await expect(input).toHaveAttribute('aria-expanded', 'true')
    await page.keyboard.press('Escape')
    await expect(input).toHaveAttribute('aria-expanded', 'false')
    await expect(dialog).toBeVisible()
    await input.press('ArrowDown')
    await input.fill('logs')
    await expect(status).toHaveText(text('Already in this folder: index.html', 'موجود في هذا المجلد: index.html'))
    await input.fill('mail')
    await expect(apply).toBeEnabled()
    await apply.click()
    await expect(dialog).toHaveCount(0)
    await expect(main.locator('tbody').getByText('index.html', { exact: true })).toHaveCount(0)
    assert.deepEqual(changes, [
      { op: 'mkdir', path: 'mail/archive', mode: 0o750 },
      { op: 'copy', path: 'public_html/index.html', destination: 'mail/archive/index.html' },
      { op: 'move', path: 'public_html/index.html', destination: 'mail/index.html' },
    ])

    // A folder too large for one answer opens by page, and the search covers all of it.
    await page.goto(origin + home)
    await main.locator('tbody').getByText('new', { exact: true }).click()
    const count = value => main.getByText(value, { exact: true })
    await expect(count(text('30,340 items', '30,340 عنصرًا'))).toBeVisible()
    await expect(main.locator('tbody tr')).toHaveCount(25)
    if (shots) await page.screenshot({ path: `${shots}/large-${language}-${theme}-${width}.png`, fullPage: true })
    await main.getByRole('button', { name: text('Next page', 'الصفحة التالية') }).click()
    await expect(main.locator('tbody')).toContainText(messages[25])
    await main.getByRole('searchbox').fill('m30339p')
    await expect(count(text('1 item', 'عنصر واحد'))).toBeVisible()
    await expect(main.locator('tbody')).toContainText(messages.at(-1))
    await expect(main.getByRole('searchbox')).toBeFocused()
    await main.getByRole('searchbox').fill('')
    await expect(count(text('30,340 items', '30,340 عنصرًا'))).toBeVisible()
    assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth))
    assert.deepEqual(unexpected, [])
    console.log(language, theme, width, 'ok')
  } finally {
    await context.close()
  }
}

const browser = await chromium.launch()
try {
  for (const language of ['ar', 'en']) for (const theme of ['light', 'dark']) {
    for (const width of [320, 390, 1280]) await check(browser, language, theme, width)
  }
} finally {
  await browser.close()
}
