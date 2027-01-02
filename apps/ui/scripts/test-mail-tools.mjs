// The mail pages and panels with the real hooks, tables and styles over synthetic replies. No server, no mail.
// SHOTS=<folder> also writes a picture of each at 1280 and 390 px, in light and dark, in English and Arabic.
import assert from 'node:assert/strict'
import { mkdirSync } from 'node:fs'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'
import tailwindcss from '@tailwindcss/vite'
import { build } from 'vite'

const root = fileURLToPath(new URL('../', import.meta.url))
const entry = join(root, 'src/mail-tools-fixture.tsx')
process.env.PLAYWRIGHT_BROWSERS_PATH ??= join(root, '../../.tools/playwright-browsers')
const { chromium } = await import('@playwright/test')
const shots = process.env.SHOTS
if (shots) mkdirSync(shots, { recursive: true })
const fixture = `
  import { createRoot } from 'react-dom/client'
  import { BrowserRouter } from 'react-router'
  import { I18nProvider, loadCatalog, resolveInitialLocale } from './lib/i18n.tsx'
  import { ToastProvider } from './components/Toast.tsx'
  import { AuthProvider } from './lib/auth-context.tsx'
  import { AppPasswords } from './surfaces/AppPasswords.tsx'
  import { MailImport } from './surfaces/MailImport.tsx'
  import { MailSharing } from './surfaces/xpanel/email/MailSharing.tsx'
  import { DeliverabilityPage } from './surfaces/xpanel/email/DeliverabilityPage.tsx'
  import { ZoneEditorPage } from './surfaces/xpanel/domains/ZoneEditorPage.tsx'
  import DnsZonesPage from './surfaces/xwhm/mail/DnsZonesPage.tsx'
  import { SecureDelivery } from './surfaces/xwhm/mail/SecureDelivery.tsx'
  import './tokens/tokens.css'

  await loadCatalog(resolveInitialLocale())
  const at = (id, section) => ({ surface: 'xpanel', page: { id, name: id }, section: { id: section, name: section } })
  const close = () => {}
  const shown = {
    mail: <DeliverabilityPage {...at('deliverability', 'email')} />,
    zone: <ZoneEditorPage {...at('zone-editor', 'domains')} />,
    zones: <AuthProvider><DnsZonesPage {...at('dns-zones', 'dns')} surface="xwhm" /></AuthProvider>,
    passwords: <AppPasswords userId="u1" />,
    sharing: <MailSharing userId="u1" mailbox="sales@harbor.example" onClose={close} />,
    importing: <MailImport userId="u1" mailbox="sales@harbor.example" onClose={close} />,
    delivery: <SecureDelivery />,
  }[new URLSearchParams(location.search).get('show')]
  createRoot(document.querySelector('main')).render(<I18nProvider><ToastProvider><BrowserRouter>{shown}</BrowserRouter></ToastProvider></I18nProvider>)
`
const [bundle] = await build({
  root, configFile: false, publicDir: false, logLevel: 'error', define: { 'process.env.NODE_ENV': '"production"' },
  plugins: [tailwindcss(), { name: 'mail-tools-fixture', resolveId: id => id === entry ? id : null, load: id => id === entry ? fixture : null }],
  build: { write: false, lib: { entry, formats: ['es'] }, rolldownOptions: { output: { codeSplitting: false } } },
})
const script = bundle.output.find(asset => asset.type === 'chunk').code
const styles = bundle.output.find(asset => asset.fileName.endsWith('.css')).source
const origin = 'https://mail-tools.invalid'

const checked = (ok, servers) => ({ ok, record: 'ok', file: 'ok', servers, checkedAt: '2026-12-31T09:12:00Z' })
const row = (domain, rest) => ({
  domain, mailboxes: 12, mail: 'here', zone: domain, servers: [`mail.${domain}`], mode: 'none', maxAge: 604800, ends: null, reports: false,
  reportAddress: `reports@${domain}`, footer: { enabled: false, text: '' }, records: [], certificate: true, check: null, ...rest,
})
const domains = [
  row('harbor.example', { mode: 'enforce', reports: true, footer: { enabled: true, text: 'Harbor Trading, 12 Port Street' }, check: checked(true, [{ name: 'mail.harbor.example', named: true, greeting: 'trusted' }]) }),
  row('olive-press.example', { mode: 'testing', mailboxes: 4, reports: true, check: checked(false, [{ name: 'mail.olive-press.example', named: true, greeting: 'untrusted' }]) }),
  row('studio-nine.example', {
    zone: null, mailboxes: 2, mode: 'testing', reports: true,
    records: [
      { name: '_mta-sts.studio-nine.example', type: 'TXT', value: 'v=STSv1; id=20261231091200' },
      { name: '_smtp._tls.studio-nine.example', type: 'TXT', value: 'v=TLSRPTv1; rua=mailto:reports@studio-nine.example' },
    ],
  }),
  row('old-shop.example', { mail: 'elsewhere', mailboxes: 0 }),
]
const source = (address, name, here, passed, failed, held = 0, refused = 0) => ({ address, name, here, messages: passed + failed, passed, failed, held, refused })
const held = (domain, mode, mx) => ({ domain, mode, mx, fetchedAt: '2026-12-31T08:00:00Z', endsAt: '2027-01-07T08:00:00Z', valid: true })
const record = (id, name, type, content, priority = null) => ({ id, zone: 'harbor.example', name, type, ttl: 3600, content, priority })
const set = (name, type, content, { priority = null, ...rest } = {}) => ({ name, type, records: [{ priority, content }], state: 'missing', when: 'now', published: [], ...rest })
const replies = {
  'GET /api/account/mailx/domains': {
    context: { username: 'harbor' }, revision: 'r1', limits: { minAge: 86400, maxAge: 31557600, footer: 4000 }, domains,
  },
  'POST /api/account/mailx/domains/reports': {
    readAt: '2026-12-31T06:00:00Z', unreadable: 1, messages: 1840, passed: 1772, failed: 68, held: 21, refused: 9, senders: 4,
    sources: [
      source('192.0.2.10', 'mail.harbor.example', true, 1610, 0), source('198.51.100.24', 'news.sender.example', false, 162, 4),
      source('203.0.113.77', null, false, 0, 41, 21, 9), source('2001:db8::25', 'relay.example', false, 0, 23),
    ],
    perDay: Array.from({ length: 7 }, (_, i) => ({ day: `2026-12-${25 + i}`, passed: 240 + i * 4, failed: i * 3 })),
    reporters: ['google.com', 'outlook.com'], tls: { encrypted: 1602, failed: 3, reasons: [{ reason: 'certificate-expired', sessions: 3 }] },
  },
  'GET /api/account/mailx/deliverability': { domains: [], maxCheck: 2 },
  'GET /api/service-users/u1/app-passwords': {
    mailbox: 'sales@harbor.example', appPasswordsOnly: false, limit: 25,
    passwords: [
      { id: 'p1', label: 'Phone', createdAt: '2026-12-28T08:30:00Z' }, { id: 'p2', label: 'حاسوب المكتب', createdAt: '2026-12-30T13:05:00Z' },
    ],
  },
  'GET /api/service-users/u1/shares': {
    mailbox: 'sales@harbor.example', limit: 50, mailboxes: ['lina@harbor.example', 'support@harbor.example'], folders: ['INBOX', 'Sent', 'Orders'],
    shares: [{ id: 's1', with: 'lina@harbor.example', folder: null, rights: 'write', sendAs: true }, { id: 's2', with: 'support@harbor.example', folder: 'Orders', rights: 'read', sendAs: false }],
    received: [{ owner: 'support@harbor.example', shownAs: 'shared/support', folder: null, rights: 'read', sendAs: false }],
  },
  'GET /api/service-users/u1/import-mail': { job: null },
  'POST /api/service-users/u1/import-mail/check': { folders: [{ folder: 'INBOX', messages: 1240 }, { folder: 'Sent', messages: 512 }, { folder: 'Invoices 2025', messages: 88 }] },
  'GET /api/dns/zones': { zones: [{ name: 'harbor.example', serial: 7, revision: 'z1', records: [record('a', '@', 'A', '192.0.2.10'), record('m', '@', 'MX', 'mail.harbor.example', 10)] }] },
  'GET /api/auth/context': { branding: {} },
  'GET /api/auth/me': { principal: { kind: 'reseller', username: 'harbor' } },
  'GET /api/accounts': { accounts: [{ id: 'a1', username: 'harbor' }] },
  'GET /api/domains': { domains: [{ name: 'harbor.example' }] },
  'GET /api/dns/zones/harbor.example/provider-records': {
    zone: 'harbor.example', providerZone: 'harbor.example', nameServers: ['ada.ns.cloudflare.com', 'bob.ns.cloudflare.com'], elsewhere: true, connected: false,
    records: [
      set('harbor.example', 'A', '192.0.2.10', { state: 'proxied', when: null, published: ['104.21.5.5', '172.67.8.9'] }),
      set('mail.harbor.example', 'A', '192.0.2.10'),
      set('key202701._domainkey.harbor.example', 'TXT', `v=DKIM1; k=rsa; p=${'MIGfMA0GCSq'.repeat(32)}`),
      set('www.harbor.example', 'CNAME', 'harbor.example', { state: 'same', when: null }),
      set('harbor.example', 'MX', 'mail.harbor.example', { priority: 10, state: 'differs', when: 'move', published: ['5 mx1.old-host.example', '10 mx2.old-host.example'] }),
      set('harbor.example', 'TXT', 'v=spf1 ip4:192.0.2.10 ~all', { state: 'differs', when: 'move', published: ['v=spf1 include:_spf.old-host.example ~all'] }),
      set('_imaps._tcp.harbor.example', 'SRV', '1 993 mail.harbor.example', { priority: 0, when: 'move' }),
    ],
  },
  'POST /api/dns/zones/harbor.example/mail-provider': {
    zone: 'harbor.example', domain: 'harbor.example', revision: 'z1', routing: { before: 'local', after: 'remote' },
    changes: [
      { change: 'replace', name: '@', type: 'MX', before: ['10 mail.harbor.example'], after: '1 smtp.google.com.' },
      { change: 'replace', name: '@', type: 'TXT', before: ['v=spf1 a mx ~all'], after: 'v=spf1 a mx include:_spf.google.com ~all' },
      { change: 'add', name: 'google._domainkey', type: 'TXT', before: [], after: `v=DKIM1; k=rsa; p=${'MIGfMA0GCSq'.repeat(12)}` },
    ],
  },
  'GET /api/server/mailx/delivery': { section: 'delivery', saved: true, revision: 'd1', policy: { mtaSts: true }, defaults: { mtaSts: false }, state: 'applied', host: {} },
  'GET /api/server/mail-tls-policies': { listening: true, total: 2, policies: [held('gmail.example', 'enforce', ['mx1.gmail.example', '*.mx.gmail.example']), held('post.example', 'testing', ['mx.post.example'])] },
}
const press = (page, name) => page.getByRole('button', { name, exact: true }).first().click()
const words = { en: { settings: 'Settings', provider: 'Mail provider', records: 'Show the records', editor: 'Record editor', compare: 'Compare records', check: 'Check and show folders', share: 'Share with a colleague' },
  ar: { settings: 'الإعدادات', provider: 'مزود البريد', records: 'عرض السجلات', editor: 'محرر السجلات', compare: 'مقارنة السجلات', check: 'فحص وعرض المجلدات', share: 'مشاركة مع زميل' } }
const scenes = [
  ['protection', 'show=mail&view=protection'],
  ['protection-settings', 'show=mail&view=protection', page => page.locator('tbody tr').first().getByRole('button').last().click()],
  ['protection-outside', 'show=mail&view=protection', page => page.locator('tbody tr').filter({ hasText: 'studio-nine' }).getByRole('button').last().click()],
  ['reports', 'show=mail&view=reports'],
  ['passwords', 'show=passwords'],
  ['sharing', 'show=sharing'],
  ['sharing-new', 'show=sharing', (page, say) => press(page, say.share)],
  ['import', 'show=importing', async (page, say) => {
    const [host, user] = [page.locator('input[placeholder="imap.example.com"]'), page.locator('input[placeholder="name@example.com"]')]
    await host.fill('imap.old-host.example')
    await user.fill('sales@old-host.example')
    await page.locator('input[type="password"]').fill('synthetic')
    await press(page, say.check)
    await page.locator('input[type="checkbox"]').first().waitFor()
  }],
  ['zone-elsewhere', 'show=zone', (page, say) => page.getByRole('button', { name: say.records, exact: true }).waitFor()],
  ['zone-records', 'show=zone', async (page, say) => {
    await press(page, say.records)
    await page.locator('[role="dialog"] li').first().waitFor()
  }],
  ['zones-elsewhere', 'show=zones', async (page, say) => {
    await page.getByRole('tab', { name: say.editor }).click()
    await page.getByRole('button', { name: say.records, exact: true }).waitFor()
  }],
  ['provider', 'show=zone', async (page, say) => {
    const item = page.getByRole('menuitem', { name: say.provider, exact: true })
    const direct = page.getByRole('button', { name: say.provider, exact: true })
    if (!await direct.count()) await page.locator('[aria-haspopup="menu"]').first().click()
    await (await direct.count() ? direct : item).click()
    await press(page, say.compare)
    await page.locator('del').first().waitFor()
  }],
  ['delivery', 'show=delivery'],
]
const only = process.env.SCENES?.split(',')
const browser = await chromium.launch({ executablePath: chromium.executablePath() })
const problems = []
async function run(language) {
  const page = await browser.newPage({ offline: true, serviceWorkers: 'block', viewport: { width: 1280, height: 900 } })
  page.on('pageerror', err => problems.push(`${language}: ${err.message}`))
  page.setDefaultTimeout(15_000)
  await page.routeWebSocket('**/*', () => {})
  await page.route('**/*', route => {
    const { pathname, origin: host } = new URL(route.request().url())
    const key = `${route.request().method()} ${pathname}`
    if (host === origin && pathname === '/') return route.fulfill({ contentType: 'text/html', body: '<!doctype html><title>Mail</title><main class="p-4"></main>' })
    if (host === origin && /^\/fonts\/plex\/[\w.-]+\.woff2$/.test(pathname)) return route.fulfill({ path: join(root, 'public', pathname) })
    if (host === origin && Object.hasOwn(replies, key)) return route.fulfill({ json: replies[key] })
    problems.push(`${language}: unexpected ${key}`)
    return route.abort()
  })
  for (const [name, query, open] of scenes) {
    if (only && !only.includes(name)) continue
    await page.setViewportSize({ width: 1280, height: 900 })
    await page.goto(`${origin}/?lang=${language}&${query}`)
    await page.addStyleTag({ content: styles })
    await page.addScriptTag({ type: 'module', content: script })
    await page.addScriptTag({ path: fileURLToPath(import.meta.resolve('axe-core/axe.min.js')) })
    try {
      await page.locator('main button, [role="dialog"] button').first().waitFor()
      await open?.(page, words[language])
    } catch (cause) {
      problems.push(`${language} ${name}: ${cause.message.split('\n')[0]}`)
      if (shots) await page.screenshot({ path: join(shots, `${name}-${language}-stuck.png`) })
      continue
    }
    for (const theme of ['light', 'dark']) {
      await page.evaluate(value => { document.documentElement.dataset.theme = value }, theme)
      for (const width of [320, 390, 1280]) {
        await page.setViewportSize({ width, height: width < 960 ? 844 : 900 })
        const said = await page.evaluate(async () => {
          await document.fonts.ready
          await Promise.allSettled(document.getAnimations().map(animation => animation.finished))
          const { violations } = await window.axe.run(document.body, { runOnly: { type: 'tag', values: ['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa', 'wcag22aa'] } })
          const wide = [document.documentElement, ...document.querySelectorAll('tbody td, .ds-table-wrap, [role="dialog"], [role="dialog"] *')]
            .filter(el => el.scrollWidth > el.clientWidth + 1 && !/hidden|clip/.test(getComputedStyle(el).overflowX) && getComputedStyle(el).display !== 'inline' && el.clientWidth > 1)
          return {
            overflow: wide.map(el => `${el.tagName}.${String(el.className).slice(0, 60)}`),
            violations: violations.map(v => `${v.id} ${v.nodes.map(node => node.target).join(' ')}`),
          }
        })
        for (const text of [...said.overflow.map(el => `overflow ${el}`), ...said.violations]) problems.push(`${language} ${name} ${theme} ${width}: ${text}`)
        if (shots && width !== 320) await page.screenshot({ path: join(shots, `${name}-${language}-${theme}-${width}.png`), fullPage: true })
      }
    }
    console.log(language, name)
  }
}
try {
  await Promise.all([run('en'), run('ar')])
} finally {
  await browser.close()
}
assert.deepEqual([...new Set(problems)], [])
