import type { ReactNode } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { MemoryRouter } from 'react-router'
import { beforeAll, beforeEach, describe, expect, it, vi } from 'vitest'
import { DataTable } from '../components/DataTable.tsx'
import { ToastProvider } from '../components/Toast.tsx'
import { apiGet } from '../lib/api-client.ts'
import { I18nProvider, loadNamespace } from '../lib/i18n.tsx'
import type { JobView } from '../lib/jobs.ts'
import { findRouteMatch } from '../surfaces/manifests.ts'
import MoveServerPage from '../surfaces/xwhm/server/MoveServerPage.tsx'
import { MoveOptionsCard, MoveRunningCard } from '../surfaces/xwhm/server/MoveServerOptions.tsx'
import { webServerSettings, type CpanelSettingItem } from '../surfaces/xwhm/server/MoveServerSettings.tsx'
import { MovingLine, TransferLog } from '../surfaces/xwhm/server/TransferLog.tsx'
import { DEFAULT_OPTIONS, type MoveRecord, type MoveReview, type SourceAccount, type SourceFacts } from '../surfaces/xwhm/server/move-server.ts'
import { renderLoaded } from './live-loaders.ts'

vi.mock('../lib/live-resource.ts', async original =>
  (await import('./live-loaders.ts')).withRecordedLoaders(await original()))
vi.mock('../lib/api-client.ts', async original => ({
  ...await original<typeof import('../lib/api-client.ts')>(),
  apiGet: vi.fn(),
}))
vi.mock('../lib/auth-context.tsx', () => ({ useAuth: () => ({ surface: 'xwhm', principal: { kind: 'root' } }) }))

const record = (cpanelUser: string, state: MoveRecord['state'], more: Partial<MoveRecord> = {}): MoveRecord => ({
  id: cpanelUser, state, running: false, error: null, createdAt: '2026-12-27T10:00:00Z',
  ssh: { host: 'source.example.test', port: 2222, hostKeyFingerprint: 'verified-pin', cpanelUser }, ...more,
})
const job = (id: string): JobView => ({
  id, referenceCode: null, kind: 'restore.cpanel-import.fetch', status: 'running', progress: 0, summary: 'Fetch bob', summaryValues: [], accountId: null,
  actor: 'root', createdAt: '2026-12-27T10:00:00Z', startedAt: null, finishedAt: null, updatedAt: '2026-12-27T10:00:00Z', steps: [], error: null,
  failureClass: null, cancelRequested: false, cancellable: true, verification: null, logBytes: 0, result: null, failure: null,
  meter: { steps: [], phase: 'files', percent: 43, etaSeconds: 310, startedAt: '2026-12-27T10:00:00Z', updatedAt: '2026-12-27T10:01:00Z' },
})
const text = (html: string) => html.replace(/<[^>]+>/g, ' ').replace(/\s+/g, ' ')
const render = (node: ReactNode) => renderToStaticMarkup(<MemoryRouter><I18nProvider><ToastProvider>{node}</ToastProvider></I18nProvider></MemoryRouter>)

function serve(cpanelImports: readonly MoveRecord[], { cpanelImport = true, fails = '' } = {}) {
  vi.mocked(apiGet).mockImplementation(async (path: string) => {
    if (fails && path.startsWith(fails)) throw new Error('the service does not answer')
    if (path === '/api/transfers/sessions') return { sessions: [], cpanelImports, capabilities: { cpanelImport } }
    if (path === '/api/transfers/ssh-key') return { publicKey: 'ssh-ed25519 AAAAexample xpanel-transfer', fingerprint: 'SHA256:own', addCommand: "mkdir -p -m 700 /root/.ssh && (echo; echo 'ssh-ed25519 AAAAexample xpanel-transfer') >> /root/.ssh/authorized_keys" }
    return { plans: [], jobs: [] }
  })
}
const page = () => {
  const match = findRouteMatch('xwhm', '/whm/move-server')!
  return render(<MoveServerPage surface="xwhm" section={match.section} page={match.page} />)
}

beforeAll(() => loadNamespace('xwhmServer'))
beforeEach(() => vi.clearAllMocks())

describe('the page that moves a server', () => {
  it('offers a source that was used before, beside the form for another one', async () => {
    serve([record('bob', 'imported'), record('dave', 'failed')])
    const html = text(await renderLoaded(page))
    expect(html.match(/source\.example\.test:2222/g)).toHaveLength(1)
    expect(html).toContain('Read its accounts')
    expect(html).toContain('Another server')
    expect(html).toContain('Transfer log')
  })

  it('asks for the server at once when none was used', async () => {
    serve([])
    const html = text(await renderLoaded(page))
    expect(html).toContain('Server address')
    expect(html).not.toContain('Used before')
  })

  it('says why no account can be moved, and offers no way to start', async () => {
    serve([], { cpanelImport: false })
    const html = await renderLoaded(page)
    expect(text(html)).toContain('the service that receives them does not answer')
    expect(html).toMatch(/<button[^>]*disabled[^>]*>(?:<[^>]+>)*Connect/)
  })

  it('shows a failed reading as an error, not as an empty page', async () => {
    serve([], { fails: '/api/transfers/sessions' })
    const html = text(await renderLoaded(page))
    expect(html).toContain('the service does not answer')
    expect(html).not.toContain('Server address')
  })
})

const facts: SourceFacts = { panel: 'cpanel', os: null, freeBytes: null, stagingFreeBytes: 4096, memoryFreeBytes: 2048, importLimit: 1024, tools: [], databasesRead: true }
const account = (user: string, diskBytes: number | null): SourceAccount => ({ user, domains: [], diskBytes, standing: null })
const review = (more: Partial<MoveReview>): MoveReview => ({
  source: { importLimit: 1024 }, accounts: [{ user: 'bob' }], skipped: [], digest: 'd', parallelism: 1, stagingRequiredBytes: 8192, blocking: [], warnings: [], ...more,
})
const options = (more: Partial<Parameters<typeof MoveOptionsCard>[0]> = {}) => render(
  <MoveOptionsCard
    source={facts} plans={[]} options={DEFAULT_OPTIONS} onOptions={() => {}} chosen={2} renaming={false} accounts={[account('bob', 1024), account('dave', null)]}
    left={2} onChooseLeft={() => {}} review={null} error={null} busy={false} enabled onStart={() => {}} {...more}
  />,
)

describe('the options of a move', () => {
  it('names the action with its count, and counts a size nobody knows', () => {
    const html = text(options())
    expect(html).toContain('Move 2 accounts')
    expect(html).toContain('and 1 of unknown size')
    expect(text(options({ options: { ...DEFAULT_OPTIONS, importNow: false } }))).toContain('Fetch 2 accounts')
    expect(text(options({ chosen: 0, accounts: [] }))).toContain('Choose all 2 not moved yet')
  })

  it('says in words what holds a move back, with the room it needs', () => {
    const html = options({ review: review({ blocking: ['stagingSpace'], skipped: [{ user: 'eve', state: 'taken', reason: null }] }) })
    expect(html).toMatch(/role="alert"[^>]*>Insufficient or unknown archive space here/)
    expect(text(html)).toContain('Space needed here')
    expect(text(html)).toContain('1 account was left out')
    expect(text(html)).toContain('Name cannot be used here')
  })

  it('names every account that stayed behind with its reason, and opens the list when none went', () => {
    const skipped = [{ user: 'eve', state: 'refused', reason: 'It is larger than the import limit.' }, { user: 'dave', state: 'refused', reason: null }] as const
    const some = options({ review: review({ skipped }) })
    expect(text(some)).toContain('2 accounts were left out')
    expect(text(some)).toContain('eve It is larger than the import limit.')
    expect(text(some)).toContain('dave Cannot come as it is')
    expect(some).not.toContain('role="alert"')
    expect(some).not.toContain('<details open')
    expect(options({ review: review({ accounts: [], skipped }) })).toContain('<details open')
  })

  it('does not start with a name this server refuses, nor past the limit of one request', () => {
    const start = (more: Parameters<typeof options>[0]) => /<button[^>]*ds-btn--primary[^>]*>/.exec(options(more))![0]
    expect(start({})).not.toContain('disabled')
    expect(start({ chosen: 1, accounts: [account('bob', 1)], options: { ...DEFAULT_OPTIONS, target: 'Bad Name' } })).toContain('disabled')
    expect(start({ chosen: 501, accounts: Array.from({ length: 501 }, (_, i) => account(`user${i}`, 1)) })).toContain('disabled')
  })
})

describe('an account whose name is in use here', () => {
  it('needs another name before it moves', () => {
    const button = (html: string) => /<button[^>]*ds-btn--primary[^>]*>/.exec(html)![0]
    const nameless = options({ chosen: 1, renaming: true, accounts: [] })
    expect(text(nameless)).toContain('Another username here')
    expect(text(nameless)).not.toContain('(optional)')
    expect(text(nameless)).toContain('Move 1 account')
    expect(button(nameless)).toContain('disabled')
    expect(button(options({ chosen: 1, renaming: true, accounts: [account('dave', 1)], options: { ...DEFAULT_OPTIONS, target: 'dave2' } }))).not.toContain('disabled')
  })
})

describe('a move that runs', () => {
  const counts = { all: 9, moved: 2, moving: 3, failed: 1, left: 3, taken: 0, removed: 0 }

  it('counts its accounts and shows the job of each one at work', () => {
    const html = text(render(<MoveRunningCard counts={counts} atWork={1} jobs={[{ job: job('j1'), account: 'bob.example.test' }]} stopping={false} onStop={() => {}} />))
    expect(html).toContain('2 of 6 moved')
    expect(html).toContain('Failed: 1')
    expect(html).toContain('bob.example.test')
    expect(html).toContain('5m 10s')
    expect(html).toContain('Stop after the current accounts')
  })

  it('offers no stop when nobody waits', () => {
    expect(render(<MoveRunningCard counts={{ ...counts, moving: 1 }} atWork={1} jobs={[]} stopping={false} onStop={() => {}} />)).not.toContain('Stop after')
  })

  it('follows the last job of an account, not one of an earlier try', () => {
    const line = (jobs: readonly JobView[], rec: MoveRecord) => text(render(<MovingLine record={rec} jobs={jobs} label="bob" />))
    const running = record('bob', 'fetching', { running: true, jobIds: ['old', 'now'] })
    expect(line([job('now')], running)).toContain('43%')
    expect(line([job('old')], running)).not.toContain('43%')
    expect(line([], record('bob', 'queued', { running: true, jobIds: ['old'] }))).toContain('Waits for its turn')
  })
})

describe('the transfer log on the page', () => {
  it('names the reason of a failed account and offers its details', () => {
    const html = text(render(<TransferLog records={[record('bob', 'failed', { error: 'The disk is full.', seconds: 75 })]} jobs={[]} />))
    expect(html).toContain('The disk is full.')
    expect(html).toContain('1m 15s')
    expect(html).toContain('Details')
    expect(html).toContain('Download the log')
  })

  it('invites nothing to search or download before the first move', () => {
    const html = text(render(<TransferLog records={[]} jobs={[]} />))
    expect(html).toContain('No account was moved yet')
    expect(html).not.toContain('Download the log')
  })
})

describe('the settings of the web server', () => {
  it('takes only the PHP settings that change something here', () => {
    const item = (id: string, group: CpanelSettingItem['group'], state: CpanelSettingItem['state']) =>
      ({ id, group, state, source: [], sourceValue: 1, here: 0, value: 1, reason: null }) as CpanelSettingItem
    expect(webServerSettings([item('a', 'php', 'change'), item('b', 'php', 'same'), item('c', 'server', 'change')]).map(({ id }) => id)).toEqual(['a'])
  })
})

describe('a selection the page keeps', () => {
  it('counts what a filter hides', () => {
    const html = text(render(
      <DataTable
        rows={[{ id: 'bob' }]} getRowId={row => row.id} columns={[{ id: 'id', header: 'Account', cell: row => row.id }]}
        selectable selection={{ ids: new Set(['bob', 'dave', 'eve']), onChange: () => {} }}
      />,
    ))
    expect(html).toContain('3 selected')
  })

  it('offers a row with all the others, by itself, or not at all', () => {
    const offers = { bob: 'all', gail: 'alone', dave: 'never', erin: 'never' } as const
    const table = (ids: readonly string[]) => render(
      <DataTable
        rows={(Object.keys(offers) as (keyof typeof offers)[]).map(id => ({ id }))} getRowId={row => row.id} columns={[{ id: 'id', header: 'Account', cell: row => row.id }]}
        selectable selection={{ ids: new Set(ids), onChange: () => {}, offer: row => offers[row.id] }} matchingSelection={{ scope: '', label: 'Select all that match' }}
      />,
    )
    const boxes = (html: string) => [...html.matchAll(/<input[^>]*data-row-select[^>]*>/g)].map(([box]) => box!.includes(' disabled=""'))
    expect(boxes(table([]))).toEqual([false, false, true, true])
    // One that was picked before it moved can still be let go.
    expect(boxes(table(['erin']))).toEqual([false, false, true, false])
    expect(text(table(['gail']))).toContain('Select all that match ( 1 )')
    // Everything that goes with the others is picked, so the box above them is ticked.
    expect(table(['bob'])).toMatch(/<input[^>]*aria-label="Select all[^>]* checked=/)
  })
})
