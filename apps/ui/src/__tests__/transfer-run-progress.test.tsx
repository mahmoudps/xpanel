import type { ReactNode } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { expect, it, vi } from 'vitest'
import { ToastProvider } from '../components/Toast.tsx'
import { I18nProvider } from '../lib/i18n.tsx'
import type { JobView } from '../lib/jobs.ts'
import { TransferRunPanel } from '../surfaces/xwhm/server/TransferRunPanel.tsx'
import type { TransferSessionEntry } from '../surfaces/xwhm/server/TransferSessionWizard.tsx'

const JOB = '6f1f5c3e-8f7a-4a43-9a52-2f7f0c7b6a12'
const read: { job: JobView | null; id: string | null } = { job: null, id: null }

vi.mock('../lib/auth-context.tsx', () => ({ useAuth: () => ({ surface: 'xwhm', principal: { kind: 'root' } }) }))
vi.mock('../lib/jobs.ts', async (original) => ({
  ...(await original<typeof import('../lib/jobs.ts')>()),
  useJob: (id: string | null) => {
    read.id = id
    return { data: read.job, loading: false, error: null, stale: false, reload: async () => {} }
  },
}))

const render = (node: ReactNode) =>
  renderToStaticMarkup(<I18nProvider><ToastProvider>{node}</ToastProvider></I18nProvider>)

const job = (over: Partial<JobView> = {}): JobView => ({
  id: JOB,
  referenceCode: null,
  kind: 'transfer.run',
  status: 'running',
  progress: 50,
  summary: 'Server transfer from https://old.example.net:2087',
  summaryValues: [],
  accountId: null,
  actor: 'root',
  createdAt: '2026-12-22T10:00:00Z',
  startedAt: '2026-12-22T10:00:00Z',
  finishedAt: null,
  updatedAt: '2026-12-22T10:05:00Z',
  steps: [],
  error: null,
  failureClass: null,
  cancelRequested: false,
  cancellable: true,
  verification: null,
  logBytes: 0,
  meter: {
    steps: [{ id: 'exporting', state: 'done' }, { id: 'copying', state: 'running' }, { id: 'importing', state: 'pending' }],
    phase: 'copying',
    item: 'carol',
    done: 1,
    total: 2,
    unit: 'accounts',
    bytes: 1024,
    bytesTotal: 2048,
    percent: 50,
    startedAt: '2026-12-22T10:00:00Z',
    updatedAt: '2026-12-22T10:05:00Z',
  },
  result: null,
  failure: null,
  ...over,
})

const entry = (state: string): TransferSessionEntry => ({
  session: {
    id: '00000000-0000-4000-8000-000000000001',
    state,
    createdAt: '2026-12-22T09:00:00Z',
    error: state === 'failed' ? '1 of 2 accounts were not moved; each one names why' : null,
    source: { hostname: 'old.example.net', version: '0.1' },
    inventory: null,
    selection: { accounts: ['carol', 'dave'], plans: [] },
    conflicts: [],
    resolutions: {},
    progress: {
      carol: { targetUsername: 'carol', phase: state === 'failed' ? 'failed' : 'copying', error: null, bytes: 2048 },
      dave: { targetUsername: 'dave', phase: 'done', error: null },
    },
    job: JOB,
  },
  revision: 'r1',
  digest: 'd1',
  review: null,
  summary: { source: 'https://old.example.net:2087', state, foundCount: 2, selectedCount: 2, conflictCount: 0, unresolvedConflictCount: 0, readyCount: 2 },
})

it('follows the run through its job: one meter with its stop above each account row', () => {
  read.job = job()
  const html = render(<TransferRunPanel entry={entry('applying')} locale="en" onChanged={async () => {}} />)
  expect(read.id).toBe(JOB)
  expect(html).toMatch(/<section[^>]*aria-label="Server transfer"/)
  expect(html).toContain('value="50"')
  expect(html).toContain('Copying to this server')
  expect(html).toContain('carol')
  expect(html).toContain('Stop')
  // The job's stop replaces the panel's own; no meter per account is drawn beside it.
  expect(html).not.toContain('Stop after the current account')
  expect(html.match(/<progress/g)).toHaveLength(1)
  expect(html).toContain('dave')
})

it('shows how a finished run ended once, from its job, with no stop', () => {
  read.job = job({ status: 'failed', error: '1 of 2 accounts were not moved; each one names why', cancellable: false })
  const html = render(<TransferRunPanel entry={entry('failed')} locale="en" onChanged={async () => {}} />)
  expect(html).toContain('Failed')
  expect(html.split('1 of 2 accounts were not moved').length - 1).toBe(1)
  expect(html).not.toMatch(/>Stop</)
})
