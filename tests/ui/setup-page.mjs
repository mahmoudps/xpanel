// The setup page of a new server, compiled, against a stand-in for its service (rust/crates/xpanel-setup).
import assert from 'node:assert/strict'
import { createServer } from 'node:http'
import { existsSync, readFileSync } from 'node:fs'
import { extname, join, resolve } from 'node:path'

const root = resolve(import.meta.dirname, '../..')
const dist = resolve(process.env.XPANEL_UI_DIST || join(root, 'apps/ui/dist'))
process.env.PLAYWRIGHT_BROWSERS_PATH ??= resolve(root, '.tools/playwright-browsers')
const { chromium, expect } = await import('@playwright/test')
const axe = readFileSync(new URL(import.meta.resolve('axe-core/axe.min.js')), 'utf8')

const words = Object.fromEntries(['en', 'ar'].map(tag => [tag, JSON.parse(readFileSync(join(root, `apps/ui/src/lib/locales/setup/${tag}.json`), 'utf8'))]))
const suggested = {
  hostname: 'panel.example.com', certificate: true, addresses: ['203.0.113.10'], email: 'admin@example.com', acceptTerms: false, php: '8.3',
  mail: true, dns: false, dnsAddress: '203.0.113.10', ftp: true, mariadb: true, modsecurity: false,
}
const survey = {
  release: '0.1.300', system: 'Ubuntu 26.04 LTS', processors: 4, memoryBytes: 8 * 1024 ** 3, diskFreeBytes: 100 * 1024 ** 3, addresses: ['203.0.113.10'],
  suggested, hostnameSource: 'server', phpVersions: ['8.3', '8.5'], unavailable: ['modsecurity'],
  checks: [
    { id: 'system', state: 'ok', reason: 'supported', facts: { system: 'Ubuntu 26.04 LTS' } }, { id: 'panel', state: 'ok', reason: 'clean', facts: {} },
    { id: 'memory', state: 'warn', reason: 'small', facts: { totalBytes: 1024 ** 3 } }, { id: 'ports', state: 'warn', reason: 'known', facts: { ports: '80, 443', name: 'nginx' } },
  ],
}
const STAGES = ['prepare', 'packages', 'programs', 'services', 'certificate']
const runOf = (kind, over = {}) => ({
  id: { plan: 1, install: 2, certificate: 3 }[kind], kind, state: 'running', startedAt: 0, seconds: 20, percent: 47, packages: { done: 100, total: 210 }, error: null, certificateMissing: false,
  stages: STAGES.map((id, at) => ({ id, state: at === 0 ? 'done' : at === 1 ? 'running' : 'waiting', seconds: at === 0 ? 4 : null })), ...over,
})
const ended = STAGES.map(id => ({ id, state: 'done', seconds: 5 }))

/** Answers as the service does; `state` is what a test changes, `asked` what the page sent. */
async function service() {
  const state = { paired: false, names: 'here', refusal: null, overview: { survey, choices: null, run: null }, asked: [], streams: new Set() }
  const types = { '.js': 'text/javascript', '.css': 'text/css', '.html': 'text/html', '.woff2': 'font/woff2' }
  const server = createServer(async (request, response) => {
    let text = ''
    for await (const part of request) text += part
    const body = text ? JSON.parse(text) : undefined
    const { pathname } = new URL(request.url, 'http://setup.invalid')
    const json = (status, value) => { response.writeHead(status, { 'content-type': 'application/json' }); response.end(JSON.stringify(value)) }
    if (body) state.asked.push({ path: pathname, body })
    if (pathname === '/api/pair') return body.code === '7K4M-92QX' ? json(200, { ok: (state.paired = true) }) : json(403, { code: 'code_wrong', message: '' })
    if (pathname.startsWith('/api/') && !state.paired) return json(401, { code: 'unpaired', message: '' })
    if (pathname === '/api/overview') return json(200, state.overview)
    if (pathname === '/api/names') return json(200, { names: ['', 'whm.', 'mail.'].map(prefix => ({ name: prefix + body.hostname, state: state.names, addresses: state.names === 'elsewhere' ? ['198.51.100.7'] : [] })) })
    if (pathname === '/api/review' && state.refusal) return json(422, { code: state.refusal })
    if (pathname === '/api/review') return json(200, { command: 'curl -fsSL https://example.invalid/xpanel-install.sh | sudo bash' })
    if (pathname === '/api/runs') return json(200, runOf(body.kind))
    if (pathname === '/api/password') return json(200, { password: 'first-one' })
    if (pathname === '/api/events') {
      response.writeHead(200, { 'content-type': 'text/event-stream' })
      response.write(':\n\n')
      state.streams.add(response)
      return request.on('close', () => state.streams.delete(response))
    }
    const file = join(dist, pathname === '/' ? 'setup.html' : pathname)
    if (!existsSync(file)) return json(404, {})
    response.writeHead(200, { 'content-type': types[extname(file)] ?? 'application/octet-stream' })
    response.end(readFileSync(file))
  })
  await new Promise(done => server.listen(0, '127.0.0.1', done))
  return {
    state,
    address: `http://127.0.0.1:${server.address().port}`,
    say: async (event, data) => {
      await expect.poll(() => state.streams.size).toBeGreaterThan(0)
      state.streams.forEach(stream => stream.write(`event: ${event}\ndata: ${JSON.stringify(data)}\n\n`))
    },
    last: path => state.asked.filter(call => call.path === path).at(-1)?.body,
    close: () => { state.streams.forEach(stream => stream.end()); server.close() },
  }
}

const browser = await chromium.launch()
const problems = []
async function visit(options, journey) {
  const setup = await service()
  const context = await browser.newContext({ viewport: { width: options.width, height: 900 }, colorScheme: options.theme, reducedMotion: 'reduce' })
  const page = await context.newPage()
  page.on('pageerror', error => problems.push(error.message))
  const name = key => key.split('.').reduce((node, part) => node[part], words[options.lang])
  /** Nothing wider than the screen, no accessibility violation. */
  const sound = async label => {
    assert.equal(await page.evaluate(() => document.documentElement.scrollWidth > innerWidth), false, `${label} is wider than ${options.width}px (${options.lang})`)
    await page.evaluate(axe)
    const found = await page.evaluate(async () => (await window.axe.run(document, { runOnly: { type: 'tag', values: ['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa', 'wcag22aa'] } })).violations.map(v => `${v.id}: ${v.nodes[0].html.slice(0, 160)}`))
    assert.deepEqual(found, [], `${label} ${options.lang} ${options.width} ${options.theme}`)
  }
  try {
    await journey({ page, setup, name, sound, open: (hash = '') => page.goto(`${setup.address}/?lang=${options.lang}${hash}`) })
  } finally {
    await context.close()
    setup.close()
  }
}
const next = (page, name) => page.getByRole('button', { name: { ar: 'التالي', en: 'Next' }[name], exact: true }).click()

try {
  // The whole way, on each width, language and theme.
  for (const [width, lang, theme] of [[1280, 'en', 'light'], [1280, 'ar', 'dark'], [390, 'ar', 'light'], [320, 'en', 'dark']]) {
    await visit({ width, lang, theme }, async ({ page, setup, name, sound, open }) => {
      await open()
      const code = page.locator('form input')
      await code.fill('aaaa-aaaa')
      await code.press('Enter')
      await expect(page.getByText(name('pair.wrong'))).toBeVisible()
      await expect(code).toHaveValue('AAAA-AAAA')
      await sound('pairing')
      await code.fill('7k4m-92qx')
      await code.press('Enter')
      await expect(page.getByRole('heading', { name: name('server.warned') })).toBeVisible()
      await sound('server')
      await next(page, lang)

      await expect(page.locator('main input').first()).toHaveValue('panel.example.com')
      await expect(page.locator('input[type=email]')).toHaveValue('admin@example.com')
      await expect(page.getByText(name('name.states.here'))).toHaveCount(3)
      await sound('name')
      // Only the person accepts the authority's terms.
      await expect(page.locator('#setup-terms')).not.toBeChecked()
      await next(page, lang)
      await expect(page.getByRole('alert')).toContainText(name('name.termsMissing'))
      await page.locator('#setup-terms').check()
      await next(page, lang)

      await expect(page.getByRole('switch', { name: name('services.mail.name'), exact: true })).toBeChecked()
      await expect(page.getByRole('switch', { name: name('services.modsecurity.name') })).toBeDisabled()
      await sound('services')
      // A refusal of the service reads in the page's language, whatever it is.
      setup.state.refusal = 'address'
      await next(page, lang)
      await expect(page.getByRole('alert')).toHaveText(name('refusals.address'))
      setup.state.refusal = null
      await page.getByRole('button', { name: { ar: 'السابق', en: 'Back' }[lang], exact: true }).click()
      await next(page, lang)

      await expect(page.getByRole('heading', { name: name('review.title') })).toBeVisible()
      await sound('review')
      assert.equal(setup.last('/api/runs'), undefined, 'nothing runs before the review')
      await page.getByRole('button', { name: name('review.try') }).click()
      await expect.poll(() => setup.last('/api/runs')?.kind).toBe('plan')
      await setup.say('run', runOf('plan', { state: 'succeeded', percent: 100, stages: ended }))
      await expect(page.getByText(name('review.trial.succeeded'))).toBeVisible()
      await sound('trial')
      await page.getByRole('button', { name: name('review.install') }).click()
      await expect.poll(() => setup.last('/api/runs')).toEqual({ kind: 'install', choices: { ...suggested, acceptTerms: true } })

      await expect(page.getByRole('heading', { name: name('stages.packages.now') })).toBeVisible()
      await setup.say('lines', [{ n: 1, text: '[2/6] Installing packages' }, { n: 2, text: 'Unpacking nginx' }])
      await setup.say('lines', [{ n: 2, text: 'Unpacking nginx' }, { n: 3, text: 'WARNING: a long line that a narrow screen has to wrap instead of cutting it off at the end' }])
      await expect(page.getByRole('log')).toContainText('WARNING')
      await expect(page.getByText('Unpacking nginx')).toHaveCount(1)
      await sound('install')
      await setup.say('run', runOf('install', { state: 'succeeded', percent: 100, stages: ended }))
      await expect(page.getByRole('heading', { name: name('install.finished') })).toBeVisible()
      await sound('finish')
      await expect(page.getByRole('link', { name: name('finish.openButton') })).toHaveAttribute('href', 'https://whm.panel.example.com:2087/login')
      // The first password is on the page only once it is asked for.
      await expect(page.getByText('first-one')).toHaveCount(0)
      await page.getByRole('button', { name: name('finish.show') }).click()
      await expect(page.getByText('first-one')).toBeVisible()
      await sound('password')
    })
  }

  // The address in the terminal carries the code: it opens the page and leaves the address bar.
  await visit({ width: 1280, lang: 'en', theme: 'light' }, async ({ page, setup, name, open }) => {
    setup.state.names = 'elsewhere'
    await open('#code=7K4M-92QX')
    await expect(page.getByRole('heading', { name: name('server.warned') })).toBeVisible()
    assert.equal(new URL(page.url()).hash, '')
    // Names that point elsewhere stop the certificate, not the install.
    await next(page, 'en')
    await expect(page.getByText('Points to 198.51.100.7')).toHaveCount(3)
    await page.locator('#setup-terms').check()
    await next(page, 'en')
    await page.getByRole('alert').getByRole('button', { name: name('name.later') }).click()
    await next(page, 'en')
    await expect(page.getByRole('heading', { name: name('services.title') })).toBeVisible()
  })

  // A page opened again shows the install where it is, and a failure leaves a way on.
  await visit({ width: 1280, lang: 'en', theme: 'light' }, async ({ page, setup, name, sound, open }) => {
    setup.state.paired = true
    setup.state.overview = { survey, choices: { ...suggested, acceptTerms: true }, run: runOf('install') }
    await open()
    await expect(page.getByText('100 of 210 packages handled.')).toBeVisible()
    await setup.say('run', runOf('install', { state: 'failed', error: 'E: Failed to fetch', stages: STAGES.map((id, at) => ({ id, state: at ? at === 1 ? 'failed' : 'waiting' : 'done', seconds: at > 1 ? null : 5 })) }))
    await expect(page.getByText('E: Failed to fetch')).toBeVisible()
    await sound('failure')
    await page.getByRole('button', { name: name('install.again') }).click()
    await expect.poll(() => setup.last('/api/runs')?.kind).toBe('install')
    await setup.say('run', runOf('install', { state: 'failed', certificateMissing: true, percent: 95, error: 'DNS problem: NXDOMAIN', stages: STAGES.map((id, at) => ({ id, state: at === 4 ? 'failed' : 'done', seconds: 5 })) }))
    await expect(page.getByRole('heading', { name: name('install.certificate') })).toBeVisible()
    await sound('missing certificate')
    await page.getByRole('button', { name: name('finish.certificateButton') }).click()
    await expect.poll(() => setup.last('/api/runs')?.kind).toBe('certificate')
  })
  assert.deepEqual(problems, [])
  console.log('setup page: 4 full journeys, the coded address, a failure and a missing certificate')
} finally {
  await browser.close()
}
