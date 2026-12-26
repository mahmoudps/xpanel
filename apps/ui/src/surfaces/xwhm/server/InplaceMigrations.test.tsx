import type { ReactNode } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { describe, expect, it, vi } from 'vitest'
import { I18nProvider } from '../../../lib/i18n.tsx'
import {
  InplaceConfirm,
  InplaceRunView,
  InplaceRunsTable,
  filterMapping,
  jobOutcome,
  phaseStatus,
  type InplaceRunDetail,
  type InplaceRunSummary,
  type InplaceRunViewProps,
} from './InplaceMigrations.tsx'

// Render the dialog's portal inline so the confirmation's text is in the markup.
vi.mock('@radix-ui/react-dialog', async original => ({
  ...await original<typeof import('@radix-ui/react-dialog')>(),
  Portal: ({ children }: { children: ReactNode }) => children,
}))

const render = (node: ReactNode) => renderToStaticMarkup(<I18nProvider>{node}</I18nProvider>)
const noop = () => {}

const run: InplaceRunSummary = {
  id: '0f5a8c2e-3b1d-4e7f-9a6b-2c4d8e1f0a37',
  panel: 'cpanel',
  panelVersion: '11.124.0.31',
  createdAt: '2026-12-21T08:00:00Z',
  updatedAt: '2026-12-21T08:40:00Z',
  phase: 'verify',
  state: 'verified',
  checks: { passed: 14, failed: 0, notProbed: 1 },
  accounts: 2,
}

const detail: InplaceRunDetail = {
  run,
  warnings: [{ code: 'server-setting-default', subject: 'nameservers', message: 'Plesk gave no nameservers: the run goes on with ns1.example.test and ns2.example.test' }],
  steps: [
    { seq: 1, phase: 'preflight', name: 'read the server', state: 'done', startedAt: run.createdAt, endedAt: run.createdAt, detail: null, error: null },
    { seq: 2, phase: 'cutover', name: 'stop cpsrvd', state: 'done', startedAt: run.createdAt, endedAt: run.updatedAt, detail: null, error: null },
  ],
  checks: [
    { pass: 'after', kind: 'site', subject: 'shop.example.test', state: 'passed', critical: true, before: '200', after: '200', detail: null },
    { pass: 'after', kind: 'imap', subject: 'mail.example.test', state: 'not-probed', critical: false, before: null, after: 'OK', detail: 'no answer before' },
  ],
  mapping: [
    { account: 'alice', kind: 'domain', subject: 'blog.example.test', source: 'subdomain of example.test', xpanel: 'subdomain of example.test', state: 'same', note: null },
    { account: 'alice', kind: 'database', subject: 'alice_wp', source: 'alice_wp', xpanel: 'ALICE_WP', state: 'converted', note: 'database names are uppercase here' },
    { account: 'bob', kind: 'mailbox', subject: 'info@bob.example.test', source: '2048 MB', xpanel: null, state: 'not-carried', note: 'the mailbox folder is missing' },
    { account: 'bob', kind: 'limit', subject: 'MAXADDON', source: '5', xpanel: '5', state: 'same', note: null },
  ],
  cleanup: { possible: true, reason: null },
  rollback: { possible: false, reason: 'the old panel was removed' },
}

const view = (props: Partial<InplaceRunViewProps> = {}) => render(
  <InplaceRunView
    locale="en"
    detail={detail}
    removals={null}
    running={null}
    busy={false}
    onVerify={noop}
    onRollback={noop}
    onReviewCleanup={noop}
    onCleanup={noop}
    onDismissRemovals={noop}
    {...props}
  />,
)

describe('In-place migrations', () => {
  it('lists each run with its old panel, start, phase, state and check counts', () => {
    const html = render(<InplaceRunsTable locale="en" runs={[run]} selectedId={null} onOpen={noop} />)
    expect(html).toContain('cPanel &amp; WHM')
    expect(html).toContain('11.124.0.31')
    expect(html).toContain('Verification')
    expect(html).toContain('Verified')
    expect(html).toContain('14 passed, 0 failed, 1 not probed')
    const arabic = render(<InplaceRunsTable locale="ar" runs={[run]} selectedId={null} onOpen={noop} />)
    expect(arabic).toContain('نجح 14، فشل 0، لم يُفحص 1')
    expect(arabic).toMatch(/<bdi dir="ltr"[^>]*>11.124.0.31<\/bdi>/)
  })

  it('shows a run with its mapping report, its filters and the actions it allows', () => {
    const html = view()
    expect(html).toContain('Migration from cPanel &amp; WHM')
    expect(html).toContain('ALICE_WP')
    expect(html).toContain('database names are uppercase here')
    expect(html).toContain('Not carried')
    expect(html).toContain('Converted')
    for (const label of ['Account', 'Kind', 'Result']) expect(html).toContain(`aria-label="${label}"`)
    expect(html).toContain('Warnings (1)')
    expect(html).toContain('Rollback: the old panel was removed')
    // Rollback is no longer possible, so its button is off; the cleanup can still be reviewed.
    expect(html).toMatch(/<button[^>]*disabled=""[^>]*>(?:(?!<\/button>).)*Roll back/)
    expect(html).not.toMatch(/<button[^>]*disabled=""[^>]*>(?:(?!<\/button>).)*Review cleanup/)
    expect(html).not.toContain('The cleanup removes')
  })

  it('filters the mapping report by account, kind and result', () => {
    const rows = detail.mapping
    expect(filterMapping(rows, { account: '', kind: '', state: '' })).toHaveLength(4)
    expect(filterMapping(rows, { account: 'bob', kind: '', state: '' }).map(r => r.subject)).toEqual(['info@bob.example.test', 'MAXADDON'])
    expect(filterMapping(rows, { account: '', kind: 'database', state: '' }).map(r => r.xpanel)).toEqual(['ALICE_WP'])
    expect(filterMapping(rows, { account: 'bob', kind: '', state: 'not-carried' }).map(r => r.kind)).toEqual(['mailbox'])
    expect(filterMapping(rows, { account: 'alice', kind: 'limit', state: '' })).toHaveLength(0)
  })

  it('puts each phase where the run stands and marks a failed one', () => {
    expect(phaseStatus('en', 'preflight', detail)).toEqual({ tone: 'ok', label: 'Done' })
    expect(phaseStatus('en', 'verify', detail)).toEqual({ tone: 'ok', label: 'Verified' })
    expect(phaseStatus('en', 'cleanup', detail).tone).toBe('neutral')
    const failed: InplaceRunDetail = {
      ...detail,
      run: { ...run, phase: 'cutover', state: 'rollback-failed' },
      steps: detail.steps.map(step => (step.phase === 'cutover' ? { ...step, state: 'failed' as const, error: 'cpsrvd did not stop' } : step)),
    }
    expect(phaseStatus('en', 'cutover', failed)).toEqual({ tone: 'bad', label: 'Failed' })
    expect(phaseStatus('en', 'verify', failed).tone).toBe('neutral')
  })

  it('lists what the cleanup removes before it offers the cleanup', () => {
    const html = view({ removals: [{ kind: 'path', path: '/usr/local/cpanel' }, { kind: 'unit', unit: 'cpanel.service' }, { kind: 'user', user: 'mailnull' }] })
    expect(html).toContain('The cleanup removes')
    expect(html).toMatch(/<bdi dir="ltr"[^>]*>\/usr\/local\/cpanel<\/bdi>/)
    expect(html).toContain('cpanel.service')
    expect(html).toMatch(/System user<\/span><bdi[^>]*>mailnull</)
    expect(html).toContain('Keep the old panel for now')
    // While its job runs, no other action starts.
    const running = view({ removals: [], running: 'cleanup' })
    expect(running).toContain('The cleanup is running.')
    expect(running).toMatch(/<button[^>]*disabled=""[^>]*>(?:(?!<\/button>).)*Verify again/)
  })

  it('asks once before the cleanup: the old panel, what is deleted and that no rollback follows', () => {
    const html = render(<InplaceConfirm locale="en" kind="cleanup" run={run} onOpenChange={noop} onConfirm={async () => {}} />)
    expect(html).toContain('role="dialog"')
    expect(html).toContain('Clean up the old panel')
    expect(html).toContain('ds-btn--danger')
    expect(html).toContain('cPanel &amp; WHM 11.124.0.31</bdi>')
    expect(html).toContain('cPanel &amp; WHM and its quarantine are deleted for good')
    expect(html).toContain('can no longer be rolled back')
    const arabic = render(<InplaceConfirm locale="ar" kind="cleanup" run={run} onOpenChange={noop} onConfirm={async () => {}} />)
    expect(arabic).toContain('لا يمكن التراجع عن الترحيل')
  })

  it('asks once before the rollback: xPanel stops, the old panel comes back, a new run can follow', () => {
    const html = render(<InplaceConfirm locale="en" kind="rollback" run={run} onOpenChange={noop} onConfirm={async () => {}} />)
    expect(html).toContain('Roll back this migration')
    expect(html).toContain('xPanel stops and cPanel &amp; WHM comes back')
    expect(html).toContain('migrate this server again later with a new run')
    expect(render(<InplaceConfirm locale="en" kind={null} run={run} onOpenChange={noop} onConfirm={async () => {}} />)).not.toContain('role="dialog"')
  })

  it('ends a job with what it did, and a failed job with its error', () => {
    expect(jobOutcome('en', 'rollback', { status: 'succeeded', error: null })).toEqual({ title: 'The previous panel is back', tone: 'ok' })
    expect(jobOutcome('en', 'cleanup', { status: 'failed', error: 'step cleanup failed: exit code 6' })).toEqual({
      title: 'The cleanup did not finish', description: 'step cleanup failed: exit code 6', tone: 'bad',
    })
  })
})
