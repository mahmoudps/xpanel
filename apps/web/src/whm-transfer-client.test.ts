// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { renderWhmTransferWorkspace } from './board-port/whm-transfer-workspace.ts'
import { renderV2TransferPage } from './themes/v2/pages/xwhm/lifecycle/transfers.ts'
import { WHM_TRANSFER_CLIENT_BINDING } from './whm-transfer-client.ts'
import { ASCII_BYTES_BINDING, formatIsolatedBytes } from './display-format.ts'

const id = (value: number) => 'aaaaaaaa-aaaa-4aaa-8aaa-' + String(value).padStart(12, '0')
const entry = (state = 'created', inventory: unknown = null, review: { accounts: { source: string; target: string; plan: string; domains: string[]; mailboxes: number }[] } | null = null, digest: string | null = null) => ({ session: { id: id(1), actor: 'synthetic-root', createdAt: '2026-10-26T12:00:00.000Z', updatedAt: '2026-10-26T12:00:00.000Z', state,
  auth: { kind: 'ssh-key', host: 'source.example.test', port: 22, user: 'root', keyId: id(2), hostKeyFingerprint: 'SHA256:' + 'A'.repeat(43) }, source: inventory ? { hostname: 'source.example.test', version: '1.4.2' } : null,
  inventory, local: null, selection: { accounts: [] as string[], plans: [] as string[] }, conflicts: [], resolutions: {}, reviewDigest: null, progress: {} as Record<string, unknown>, log: [], error: null }, revision: '1'.repeat(64), review, digest })
const clone = <T>(value: T): T => JSON.parse(JSON.stringify(value))
const tick = async () => { await new Promise(resolve => setTimeout(resolve, 0)); await new Promise(resolve => setTimeout(resolve, 0)) }
const button = (name: string) => document.querySelector<HTMLButtonElement>('[data-transfer-' + name + ']')!
const status = () => document.querySelector<HTMLElement>('[data-transfer-status]')!
const field = (name: string) => document.querySelector<HTMLInputElement>('[data-transfer-field="' + name + '"]')!
const runWhmTransferBinding = new Function('return ' + WHM_TRANSFER_CLIENT_BINDING)() as (ask?: (options: Record<string, unknown>) => Promise<unknown>) => void
const standaloneAsciiBytes = new Function('return ' + ASCII_BYTES_BINDING)() as (bytes: number) => string
const transferWorkspaceTemplates = new Map<string, HTMLTemplateElement>()
const mountTransferWorkspace = (lang: 'en' | 'ar') => {
  let tpl = transferWorkspaceTemplates.get(lang)
  if (!tpl) {
    tpl = document.createElement('template')
    tpl.innerHTML = renderWhmTransferWorkspace({ lang, canManage: true, credentials: [{ id: id(2), label: 'Stored source key', kind: 'ssh-key' }] })
    transferWorkspaceTemplates.set(lang, tpl)
  }
  document.body.replaceChildren(tpl.content.cloneNode(true))
}
let listeners: EventListener[]
beforeEach(() => {
  listeners = []
  const add = window.addEventListener.bind(window)
  vi.spyOn(window, 'addEventListener').mockImplementation((name, callback, options) => { if (name === 'beforeunload') listeners.push(callback as EventListener); add(name, callback, options) })
  mountTransferWorkspace('en')
  delete (window as Window & { xpanelSessionRequest?: unknown }).xpanelSessionRequest
})
afterEach(() => { for (const listener of listeners) window.removeEventListener('beforeunload', listener); document.body.replaceChildren(); vi.restoreAllMocks(); document.documentElement.lang = 'en'; document.documentElement.dir = 'ltr' })
/** Approved detail sections share the actual routed page owner with the workspace. */
const appendApprovedSections = (html: string): void => {
  const page = document.createElement('main'); page.dataset.whmDetailRoute = '/whm/transfers'
  page.append(...document.body.childNodes); document.body.append(page)
  page.insertAdjacentHTML('beforeend', html)
}
const model = (initial = entry(), execute = false) => {
  let current = clone(initial), mode = 'normal'
  const imports: Record<string, unknown>[] = []
  const send = vi.fn(async (method: string, path: string, body?: unknown) => {
    if (method === 'GET' && path === '/api/plans') return { plans: [{ id: id(9), name: 'gold' }] }
    if (method === 'GET' && path === '/api/transfers/ssh-key') return { publicKey: 'ssh-ed25519 AAAA xpanel-transfer', fingerprint: 'SHA256:key' }
    if (method === 'GET') return { sessions: [clone(current)], cpanelImports: clone(imports), capabilities: { discover: false, execute, cpanelImport: true, cpanelUploadMaxBytes: 524288 } }
    if (mode === 'unknown') throw { status: 503, details: { unknownOutcome: true } }
    if (mode === 'stale') throw { status: 409, details: { stateChanged: false } }
    const input = body as Record<string, unknown>
    if (path === '/api/transfers/cpanel-imports') { const record = { id: id(4), filename: input.filename, origin: 'upload', state: 'uploading', bytes: input.bytes, revision: '4'.repeat(64), conflicts: [], unmapped: [] }; imports.push(record); return { cpanelImport: clone(record), chunkBytes: 2 } }
    if (path === '/api/transfers/cpanel-imports/' + id(4) && method === 'PUT') { const record = imports[0]!; if ((input.offset as number) + 2 >= (record.bytes as number)) record.state = 'inspecting'; return { received: (input.offset as number) + 2 } }
    if (path.startsWith('/api/transfers/cpanel-imports/') && method === 'PATCH') { imports[0]!.state = input.action === 'import' ? 'importing' : 'failed'; return { cpanelImport: clone(imports[0]) } }
    if (method === 'POST') current = { ...entry(), session: { ...entry().session, id: id(3), auth: input.auth as ReturnType<typeof entry>['session']['auth'] }, revision: '3'.repeat(64) }
    else current = { ...current, session: { ...current.session, state: input.action === 'cancel' ? 'cancelled' : input.action === 'run' ? 'applying' : current.session.state }, revision: '2'.repeat(64) }
    return clone(current)
  })
  const ask = vi.fn(async () => true)
  const boot = () => { (window as Window & { xpanelSessionRequest?: unknown }).xpanelSessionRequest = send; runWhmTransferBinding(ask) }
  return { send, ask, boot, setMode: (value: string) => { mode = value }, setCurrent: (value: ReturnType<typeof entry>) => { current = clone(value) }, setImports: (value: Record<string, unknown>[]) => { imports.splice(0, imports.length, ...clone(value)) }, writes: () => send.mock.calls.filter(call => call[0] !== 'GET') }
}

describe('persisted transfer review browser contract', () => {
  it.each([[0, '\u20660\u00a0B\u2069'], [64, '\u206664\u00a0B\u2069'], [1500, '\u20661.46\u00a0KiB\u2069'], [2_100_000_000, '\u20661.96\u00a0GiB\u2069']] as const)('ships the canonical standalone byte formatter for observed %s bytes', (bytes, expected) => {
    document.documentElement.lang = 'ar'
    expect(standaloneAsciiBytes(bytes)).toBe(expected); expect(standaloneAsciiBytes(bytes)).toBe(formatIsolatedBytes(bytes))
    expect(standaloneAsciiBytes(bytes)).not.toMatch(/[\u0660-\u0669\u06f0-\u06f9]/)
  })

  it.each(['transfer-host', 'transfer-archive', 'transfer-cpanel-port'])('refuses a mistyped %s native input before reading saved sessions', async name => {
    field(name).type = name === 'transfer-host' ? 'checkbox' : 'text'
    const m = model(); m.boot(); await tick()
    expect(m.send).not.toHaveBeenCalled(); expect(status().dataset.state).toBe('unavailable')
    expect([...document.querySelectorAll<HTMLInputElement | HTMLSelectElement | HTMLButtonElement>('input,select,button')].every(control => control.disabled)).toBe(true)
  })

  it('constructs a self-contained binding and exposes actual available actions', () => {
    expect(() => new Function('return ' + WHM_TRANSFER_CLIENT_BINDING)()).not.toThrow()
    expect(WHM_TRANSFER_CLIENT_BINDING).not.toContain('innerHTML')
    expect(WHM_TRANSFER_CLIENT_BINDING).not.toContain('fetch(')
    for (const name of ['refresh', 'create', 'discover', 'select', 'resolve', 'review', 'run', 'stop', 'cancel', 'inspect', 'fetch', 'ssh-key', 'import-run', 'import-discard']) expect(button(name)).not.toBeNull()
  })
  it('locks all controls without an admitted transport', async () => {
    runWhmTransferBinding(undefined)
    expect(status().dataset.state).toBe('unavailable'); expect(button('create').disabled).toBe(true)
    document.querySelector<HTMLElement>('[data-transfer-workspace]')!.removeAttribute('data-transfer-bound')
    document.querySelector<HTMLElement>('[data-transfer-workspace]')!.dataset.transferManage = 'false'
    document.querySelector<HTMLElement>('[data-transfer-workspace]')!.dataset.transferCanRead = 'false'
    const f = model(); f.boot(); await tick(); expect(f.send).not.toHaveBeenCalled()
  })
  it('reads persisted state without exposing internal session or credential references as labels', async () => {
    const f = model(); f.boot(); await tick()
    expect(status().dataset.state).toBe('read')
    expect(document.querySelector('[data-transfer-session]')!.textContent).toContain('Unnumbered session')
    expect(document.querySelector('[data-transfer-session]')!.textContent).not.toContain(id(1))
    expect(document.querySelector('[data-transfer-credential]')!.textContent).toBe('Stored source key')
    expect(button('discover').disabled).toBe(true); expect(button('run').disabled).toBe(true)
    expect(document.querySelector('[data-transfer-execution-note]')!.textContent).toContain('unavailable')
  })
  it('keeps the review action label while placing populated and empty review content in its result container', async () => {
    const initial = entry('reviewed', { accounts: [{ username: 'alice', primaryDomain: 'alice.example.test', plan: 'gold' }], plans: [{ name: 'gold' }] })
    const reviewed = { ...initial, review: { accounts: [{ source: 'alice', target: 'alice_restored', plan: 'gold', domains: ['alice.example.test'], mailboxes: 2 }] }, digest: 'd'.repeat(64) }
    const f = model(reviewed); f.boot(); await tick()
    const result = document.querySelector<HTMLElement>('[data-transfer-review-results]')!
    expect(result.tagName).toBe('DIV')
    expect(result.querySelector('table tbody')?.textContent).toContain('alice_restored')
    expect(button('review').textContent).toBe('Build current review')
    expect(button('review').querySelector('table,p')).toBeNull()
    expect(button('run').disabled).toBe(true)
    f.setCurrent(entry()); button('refresh').click(); await tick(); await tick()
    expect(result.querySelector('tbody')?.textContent).not.toContain('alice_restored')
    expect(result.textContent).toContain('No reviewed records were returned.')
    expect(button('review').textContent).toBe('Build current review')
  })
  it('cancels confirmation without reading or writing and keeps the source draft', async () => {
    const f = model(); f.ask.mockResolvedValue(false); f.boot(); await tick()
    field('transfer-host').value = 'source.example.test'
    const calls = f.send.mock.calls.length
    button('cancel').click(); await tick()
    expect(f.send.mock.calls).toHaveLength(calls); expect(field('transfer-host').value).toBe('source.example.test')
  })
  it('cancels a pending session with the captured revision and verifies persisted readback', async () => {
    const f = model(); f.boot(); await tick(); button('cancel').click(); await tick(); await tick()
    expect(f.writes()).toHaveLength(1)
    expect(f.writes()[0]![2]).toEqual({ action: 'cancel', expectedRevision: '1'.repeat(64) })
    expect(status().dataset.state).toBe('saved'); expect(button('cancel').disabled).toBe(true)
    expect(document.querySelector('[data-transfer-state]')!.textContent).toBe('Cancelled')
  })
  it('creates a draft with a stored credential reference without invented events or source identity', async () => {
    const f = model(); f.boot(); await tick()
    field('transfer-host').value = 'source.example.test'; field('transfer-fingerprint').value = 'SHA256:' + 'A'.repeat(43)
    button('create').click(); await tick(); await tick()
    expect(f.writes()[0]![2]).toEqual({ auth: { kind: 'ssh-key', host: 'source.example.test', port: 22, user: 'root', keyId: id(2), hostKeyFingerprint: 'SHA256:' + 'A'.repeat(43) } })
    expect(status().dataset.state).toBe('saved')
  })
  it.each([['unknown', 'uncertain'], ['stale', 'stale']])('preserves a %s outcome and requires explicit saved-state inspection', async (mode, expected) => {
    const f = model(); f.boot(); await tick(); f.setMode(mode)
    button('cancel').click(); await tick(); await tick()
    expect(status().dataset.state).toBe(expected); expect(button('cancel').disabled).toBe(true); expect(f.writes()).toHaveLength(1)
    f.ask.mockResolvedValue(false); button('refresh').click(); await tick(); expect(status().dataset.state).toBe(expected)
    f.ask.mockResolvedValue(true); button('refresh').click(); await tick(); await tick(); expect(status().dataset.state).toBe('read'); expect(f.writes()).toHaveLength(1)
  })
  it('refuses an absent or oversized archive before dispatch', async () => {
    const f = model(); f.boot(); await tick(); button('inspect').click(); await tick()
    expect(status().dataset.state).toBe('failed'); expect(f.writes()).toHaveLength(0)
    Object.defineProperty(field('transfer-archive'), 'files', { configurable: true, value: [{ name: 'too-large.tar.gz', size: 524289 }] })
    button('inspect').click(); await tick(); expect(f.writes()).toHaveLength(0)
  })
  it('updates approved observed-data panels and clears facts when another session has none', async () => {
    const page = document.createElement('main'); page.dataset.whmDetailRoute = '/whm/transfers'
    page.append(...document.body.childNodes); document.body.append(page)
    page.insertAdjacentHTML('beforeend', '<section data-whm-detail-section="transfer-identities"><p data-transfer-identities-observation>Not read</p><table><thead><tr><th>Selected</th><th>Account</th><th>Domain</th><th>Plan</th><th>Disk</th><th>Databases</th><th>Mailboxes</th><th>Conflict</th><th>Resolution</th></tr></thead><tbody data-transfer-inventory-rows></tbody></table></section><section data-whm-detail-section="transfer-progress"><div data-transfer-progress-state="not-read">Not read</div><table><thead><tr><th>Account</th><th>Home</th><th>Databases</th><th>Mail</th><th>DNS</th><th>State</th></tr></thead><tbody data-transfer-progress-rows></tbody></table></section>')
    const initial = entry('applying', { accounts: [{ username: 'alice', primaryDomain: 'alice.example.test', plan: 'gold', diskBytes: 64, databases: [], mailboxes: 0 }], plans: [{ name: 'gold' }] })
    initial.session.selection.accounts = ['alice']; initial.session.progress = { alice: { phase: 'copying', bytes: 32, totalBytes: 64 } }
    const f = model(initial); f.boot(); await tick()
    expect(document.querySelector('[data-whm-detail-section="transfer-identities"] tbody')!.textContent).toContain('alice')
    expect(document.querySelector('[data-whm-detail-section="transfer-progress"] tbody')!.textContent).toContain('\u206632\u00a0B\u2069 / \u206664\u00a0B\u2069')
    expect(document.querySelector('[data-transfer-progress-state]')!.getAttribute('data-transfer-progress-state')).toBe('read')
    f.setCurrent(entry()); button('refresh').click(); await tick(); await tick()
    expect(document.querySelector('[data-whm-detail-section="transfer-progress"] tbody')!.textContent).not.toContain('\u206632\u00a0B\u2069 / \u206664\u00a0B\u2069')
    expect(document.querySelector('[data-transfer-progress-state]')!.getAttribute('data-transfer-progress-state')).toBe('not-read')
  })
  it('uploads the archive in checked pieces without discarding an unsaved source selection', async () => {
    const f = model(entry('inventoried', { accounts: [{ username: 'alice' }], plans: [{ name: 'gold' }] })); f.boot(); await tick()
    const checkbox = document.querySelector<HTMLInputElement>('[data-transfer-accounts] input')!; checkbox.checked = true; checkbox.dispatchEvent(new Event('change', { bubbles: true }))
    const bytes = new Uint8Array([1, 2, 3])
    Object.defineProperty(field('transfer-archive'), 'files', { configurable: true, value: [{ name: 'cpmove-bob.tar.gz', size: 3, slice: (start: number, end: number) => ({ arrayBuffer: async () => bytes.slice(start, end).buffer }) }] })
    button('inspect').click(); for (let i = 0; i < 6; i++) await tick()
    expect(f.writes().map(call => [call[0], call[1], call[2]])).toEqual([
      ['POST', '/api/transfers/cpanel-imports', { filename: 'cpmove-bob.tar.gz', bytes: 3 }],
      ['PUT', '/api/transfers/cpanel-imports/' + id(4), { offset: 0, data: 'AQI=' }],
      ['PUT', '/api/transfers/cpanel-imports/' + id(4), { offset: 2, data: 'Aw==' }]])
    expect(status().dataset.state).toBe('saved')
    expect(document.querySelector('[data-transfer-import]')!.textContent).toContain('cpmove-bob.tar.gz · Inspecting')
  })
  it('imports a reviewed archive onto the chosen plan and starts and stops a reviewed transfer', async () => {
    const reviewed = { ...entry('reviewed', { accounts: [{ username: 'alice' }], plans: [] }), review: { accounts: [] }, digest: 'd'.repeat(64) }
    const f = model(reviewed, true)
    f.setImports([{ id: id(4), filename: 'cpmove-bob.tar.gz', state: 'review', revision: '4'.repeat(64), plan: { account: { username: 'bob' } }, conflicts: [], unmapped: [] }])
    f.boot(); await tick(); await tick()
    expect(button('import-run').disabled).toBe(false)
    button('import-run').click(); for (let i = 0; i < 4; i++) await tick()
    expect(f.writes()[0]!.slice(0, 3)).toEqual(['PATCH', '/api/transfers/cpanel-imports/' + id(4), { action: 'import', expectedRevision: '4'.repeat(64), planId: id(9) }])
    expect(button('run').disabled).toBe(false)
    button('run').click(); for (let i = 0; i < 4; i++) await tick()
    expect(f.writes()[1]!.slice(0, 3)).toEqual(['PATCH', '/api/transfers/sessions/' + id(1), { digest: 'd'.repeat(64), action: 'run', expectedRevision: '1'.repeat(64) }])
    expect(status().dataset.state).toBe('saved')
    expect(button('stop').disabled).toBe(false)
    button('ssh-key').click(); for (let i = 0; i < 3; i++) await tick()
    expect(document.querySelector('[data-transfer-ssh-key-value]')!.textContent).toBe('ssh-ed25519 AAAA xpanel-transfer · SHA256:key')
  })
  it('fills actual parsed archive details, lists what is not imported and clears stale rows', async () => {
    const grid = '<table><thead><tr><th>Item</th><th>Source</th><th>Destination</th><th>Action</th></tr></thead><tbody></tbody></table>'
    appendApprovedSections('<section data-whm-detail-section="transfer-import"><p data-transfer-import-observation>Not read</p>' + ['domains', 'home', 'databases', 'mail', 'dns'].map(part => '<details data-transfer-import-part="' + part + '">' + grid + '</details>').join('') + grid.replace('<tbody>', '<tbody data-transfer-import-warnings>') + '</section>')
    const f = model()
    f.setImports([{ id: id(4), filename: 'cpmove-bob.tar.gz', state: 'review', revision: '4'.repeat(64), unmapped: [{ tag: 'paused', message: 'Review \u0662 source entries', path: 'homedir/example' }], plan: { account: { username: 'bob', primaryDomain: 'bob.example.test' }, domains: [{ name: 'bob.example.test', docRoot: 'public_html' }], home: { files: 2, bytes: 32 }, databases: [{ sourceName: 'bob_blog', name: 'target_blog' }], dbUsers: [{ sourceName: 'bob_writer', name: 'target_writer' }], mailboxes: [{ address: 'support@bob.example.test', maildir: 'mail/bob.example.test/support', hasMaildir: true }], dnsZones: [{ zone: 'bob.example.test', records: [{ name: 'www', type: 'A', content: '192.0.2.10' }] }], warnings: [] }, conflicts: [{ kind: 'username', value: 'bob' }] }])
    f.boot(); await tick()
    const section = document.querySelector('[data-whm-detail-section="transfer-import"]')!
    expect(section.textContent).toContain('public_html'); expect(section.textContent).toContain('target_blog'); expect(section.textContent).toContain('target_writer')
    expect(section.textContent).toContain('support@bob.example.test'); expect(section.textContent).toContain('192.0.2.10'); expect(section.textContent).toContain('Review 2 source entries')
    expect(section.textContent).toContain('Paused'); expect(button('import-run').disabled).toBe(true); expect(f.writes()).toHaveLength(0)
    f.setImports([]); button('refresh').click(); await tick(); await tick()
    expect(section.textContent).not.toContain('target_blog'); expect(section.textContent).not.toContain('192.0.2.10')
    expect(section.textContent).toContain('No parsed archive review was returned')
  })
  it('does not paint observed source facts into a section outside the routed workspace owner', async () => {
    document.body.insertAdjacentHTML('beforeend', '<section data-whm-detail-section="transfer-plans"><p data-transfer-plan-observation>Not read</p><table><tbody data-transfer-plan-rows></tbody></table></section>')
    const f = model(entry('inventoried', { accounts: [], plans: [{ name: 'source-gold' }] })); f.boot(); await tick()
    const section = document.querySelector('[data-whm-detail-section="transfer-plans"]')!
    expect(section.textContent).toBe('Not read'); expect(section.querySelector('tbody')!.childElementCount).toBe(0)
    expect(status().dataset.state).toBe('read'); expect(f.writes()).toHaveLength(0)
  })
  it('fills source plans from observed inventory and clears them on a session without inventory', async () => {
    appendApprovedSections('<section data-whm-detail-section="transfer-plans"><p data-transfer-plan-observation>Not read</p><table><thead><tr><th>Plan</th><th>Destination</th><th>Owner</th><th>Conflict</th></tr></thead><tbody data-transfer-plan-rows></tbody></table></section>')
    const f = model(entry('inventoried', { accounts: [], plans: [{ name: 'source-gold' }] })); f.boot(); await tick()
    const section = document.querySelector('[data-whm-detail-section="transfer-plans"]')!
    expect(section.textContent).toContain('source-gold'); expect(section.textContent).toContain('ownership has not been read')
    f.setCurrent(entry()); button('refresh').click(); await tick(); await tick()
    expect(section.textContent).not.toContain('source-gold'); expect(section.textContent).toContain('No authenticated source plans')
  })
})


describe('transfer human session dates preserve persisted option identity', () => {
  it.each(['en', 'ar'] as const)('shows precise UTC metadata in %s while the native option value stays the stored session id', async lang => {
    const initial = entry(), rawAt = '2026-10-27T14:00:00.123456+02:00'
    initial.session.createdAt = rawAt
    const original = JSON.stringify(initial), f = model(initial)
    mountTransferWorkspace(lang)
    ;(window as Window & { xpanelSessionRequest?: unknown }).xpanelSessionRequest = f.send
    document.documentElement.lang = lang; document.documentElement.dir = lang === 'ar' ? 'rtl' : 'ltr'
    runWhmTransferBinding(f.ask)
    await tick()
    expect(document.querySelector('[data-transfer-archive-limit]')!.textContent).toBe(lang === 'ar' ? 'الحد الأقصى لحجم الأرشيف: 524288 بايت' : 'Maximum archive size: 524288 bytes')
    const picker = document.querySelector<HTMLSelectElement>('[data-transfer-session]')!, option = picker.options[0]!
    expect(option.textContent).toContain('2026-10-27 12:00 UTC')
    expect(option.textContent).toMatch(lang === 'ar' ? /^جلسة غير مرقمة · .+ · \u20662026-10-27 12:00 UTC\u2069 · .+$/ : /^Unnumbered session · .+ · 2026-10-27 12:00 UTC · .+$/)
    expect(option.textContent).not.toContain(rawAt); expect(option.textContent).not.toContain(id(1))
    expect(option.value).toBe(id(1)); expect(picker.value).toBe(id(1))
    expect(f.send.mock.calls.map(call => call.slice(0, 2))).toEqual([['GET', '/api/transfers/sessions'], ['GET', '/api/plans']])
    expect(f.writes()).toHaveLength(0); expect(button('discover').disabled).toBe(true); expect(button('run').disabled).toBe(true)
    expect(JSON.stringify(initial)).toBe(original)
  })
})

describe('v3 comparison transfer wizard conflict resolution navigation', () => {
  it('opens the hidden plans wizard step by numeric panel index when resolving a row conflict', async () => {
    document.body.innerHTML = renderV2TransferPage({ locale: 'en', canRead: true, canManage: true, credentials: [{ id: id(2), label: 'Stored source key', kind: 'ssh-key' }] })
    const initial = entry('selected', { accounts: [{ username: 'alice', primaryDomain: 'alice.example.test', uid: 1001, plan: 'gold', diskBytes: 64, databases: [], mailboxes: 0 }], plans: [{ name: 'gold' }] })
    initial.session.selection.accounts = ['alice']
    ;(initial.session as { conflicts: unknown[] }).conflicts = [{ id: 'c-alice', kind: 'username', subject: 'alice', choices: ['skip', 'rename'] }]
    const wiz = document.querySelector<HTMLElement>('[data-ds-wizard]')!
    const panels = [...wiz.querySelectorAll<HTMLElement>('[data-ds-wizard-step]')]
    const plansPanel = wiz.querySelector<HTMLElement>('[data-ds-wizard-step="plans"]')!
    expect(panels.indexOf(plansPanel)).toBe(2)
    expect(plansPanel.hidden).toBe(true)
    const events: number[] = []
    wiz.addEventListener('xpanel:wizard-step', event => events.push((event as CustomEvent<{ step: number }>).detail.step))
    const f = model(initial); f.boot(); await tick()
    const resolveBtn = document.querySelector<HTMLButtonElement>('[data-transfer-inventory-rows] [data-xp-action="resolve"]')!
    expect(resolveBtn.disabled).toBe(false)
    resolveBtn.click()
    expect(plansPanel.hidden).toBe(false)
    expect(panels.every(panel => panel.hidden === (panel !== plansPanel))).toBe(true)
    expect(wiz.dataset.activeStep).toBe('2')
    expect(events).toEqual([2])
    expect(document.querySelector<HTMLSelectElement>('[data-transfer-conflict]')!.value).toBe('c-alice')
    expect(document.querySelector<HTMLSelectElement>('[data-transfer-resolution]')!.disabled).toBe(false)
  })
})
