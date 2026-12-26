import { renderToStaticMarkup } from 'react-dom/server'
import { describe, expect, it } from 'vitest'
import { hostWarningToast } from '../lib/host-warnings.ts'
import { I18nProvider } from '../lib/i18n.tsx'
import { RestoreOutcome, type RestorationResultView } from '../surfaces/xpanel/files/BackupWizardPage.tsx'
import { creationGaps } from '../surfaces/xwhm/accounts/CreateAccountPage.tsx'
import { resellerEmailResult } from '../surfaces/xwhm/accounts/ResellersPage.tsx'
import { syncOutcome, SyncOutcomes } from '../surfaces/xwhm/mail/DnsClusterPage.tsx'
import { runFailures, RunFailures } from '../surfaces/xwhm/server/BackupsPage.tsx'
import { reconcileResult } from '../surfaces/xwhm/server/shared.tsx'
import { quotaInitResult } from '../surfaces/xwhm/server/SetupServerPage.tsx'
import { PreflightAnswer, preflightResult } from '../surfaces/xwhm/server/UpgradePage.tsx'

const render = (node: React.ReactNode) => renderToStaticMarkup(<I18nProvider>{node}</I18nProvider>)

describe('the check before an upgrade', () => {
  const blocked = {
    ok: false,
    targetVersion: '0.2.0',
    start: { enabled: false, reasons: [{ message: 'a backup is running' }, { message: 'the disk is full' }] },
  }

  it('says that a blocked upgrade cannot start, and every reason', () => {
    expect(preflightResult(blocked, 'en'))
      .toEqual({ tone: 'warn', title: 'The upgrade cannot start', description: 'a backup is running. the disk is full' })
    const html = render(<PreflightAnswer answer={blocked} locale="en" />)
    expect(html).toContain('The upgrade cannot start')
    expect(html).toContain('a backup is running. the disk is full')
    expect(html).not.toContain('{')
  })

  it('is green only when the upgrade can start', () => {
    expect(preflightResult({ ...blocked, ok: true, start: { enabled: true, reasons: [] } }, 'en'))
      .toEqual({ tone: 'ok', title: 'The upgrade to 0.2.0 can start' })
  })
})

it('a finished reconciliation names the units of accounts it left out', () => {
  expect(reconcileResult('Rollback finished', { status: 'applied' }, 'en').tone).toBe('ok')
  const { tone, description } = reconcileResult('Rollback finished', {
    status: 'applied', accountUnitFailures: [{ unit: 'xpanel-app-alice-shop.service' }],
  }, 'en')
  expect(tone).toBe('warn')
  expect(description).toContain('Failed: 1 (xpanel-app-alice-shop.service)')
})

describe('a backup run', () => {
  const run = { id: 'r', trigger: 'manual', startedAt: '2026-12-20T10:00:00Z', finishedAt: null, state: 'partial', control: null, retention: [] } as const
  const destinations = [{ id: 'd1', name: 'Off-site' }]

  it('lists each account and upload that failed with its reason', () => {
    const rows = runFailures({
      ...run,
      accounts: [
        { username: 'alice', outcome: 'created', uploads: [{ destinationId: 'd1', outcome: 'sent', error: null }] },
        { username: 'bob', outcome: 'failed', error: 'the disk is full' },
        { username: 'carol', outcome: 'upload_failed', uploads: [{ destinationId: 'd1', outcome: 'failed', error: 'refused' }] },
      ],
      retention: [{ destinationId: 'd1', outcome: 'failed', error: 'no answer' }],
    }, destinations, 'en')
    expect(rows.map(({ username, what, reason }) => [username, what, reason])).toEqual([
      ['bob', 'The archive was not made', 'the disk is full'],
      ['carol', 'Not sent to Off-site', 'refused'],
      [null, 'Old archives were not removed from Off-site', 'no answer'],
    ])
    const html = render(<RunFailures rows={rows} locale="en" />)
    expect(html).toContain('bob')
    expect(html).toContain('the disk is full')
  })

  it('names the archive of the server settings and an account the run did not reach', () => {
    const accounts = [{ username: 'alice', outcome: 'created' }, { username: 'bob', outcome: 'interrupted' }] as const
    const control = { outcome: 'upload_failed', uploads: [{ destinationId: 'd1', outcome: 'failed', error: 'refused' }] } as const
    expect(runFailures({ ...run, accounts, control }, destinations, 'en').map(({ username, what, reason }) => [username, what, reason])).toEqual([
      ['bob', 'Interrupted', null],
      [null, 'The archive of the server settings was not made or not sent', 'refused'],
    ])
    expect(runFailures({ ...run, accounts: accounts.slice(0, 1), control: { outcome: 'created' } }, destinations, 'en')).toEqual([])
  })
})

describe('a DNS synchronization', () => {
  const member = {
    member: 'ns2.example.com', written: 2, removed: 0, unchanged: 5, conflicts: [], withheld: [], failure: null, skipped: null,
  }

  it('is amber for a member it could not reach or left something out of', () => {
    expect(syncOutcome(member, 'en')).toMatchObject({ tone: 'ok', details: ['Written: 2 · Removed: 0 · Unchanged: 5'] })
    expect(syncOutcome({ ...member, failure: 'unreachable' }, 'en')).toMatchObject({ tone: 'warn', details: ['Unreachable'] })
    expect(syncOutcome({ ...member, conflicts: [{ zone: 'a.test', reason: 'older_serial' }] }, 'en'))
      .toMatchObject({ tone: 'warn', details: [expect.any(String), 'a.test: The receiving server has a newer copy'] })
    expect(syncOutcome({ ...member, skipped: 'auto_disabled' }, 'en').tone).toBe('warn')
    expect(syncOutcome({ ...member, skipped: 'standalone' }, 'en').tone).toBe('neutral')
  })

  it('shows a row for each member and no raw answer', () => {
    const html = render(<SyncOutcomes reply={{ members: [{ ...member, failure: 'pin_mismatch' }] }} locale="en" />)
    expect(html).toContain('ns2.example.com')
    expect(html).toContain('Its certificate does not match the saved pin')
    expect(html).not.toContain('pin_mismatch')
  })
})

describe('a restore of chosen files', () => {
  const file = { destination: 'x', bytes: 1, verificationRequired: false }
  const result: RestorationResultView = {
    results: [
      { ...file, path: 'a.txt', result: 'restored', reason: null },
      { ...file, path: 'mail', result: 'failed', reason: 'mail-preserved' },
      { ...file, path: 'b.txt', result: 'failed', reason: 'readback-mismatch' },
    ],
    counts: { restored: 1, 'skipped-exists': 0, failed: 2, 'not-attempted': 0 },
    complete: true,
    verificationRequired: true,
  }

  it('is amber and names the files it left out', () => {
    const html = render(<RestoreOutcome result={result} locale="en" onContinue={() => undefined} />)
    expect(html).toContain('1 restored · 0 skipped · 2 failed')
    expect(html).toContain('border-warn-line')
    expect(html).not.toContain('border-ok-line')
    for (const words of ['b.txt', 'Mail is kept', 'Not the same as in the archive; check it']) expect(html).toContain(words)
  })

  it('is green when every file is there', () => {
    const whole = { ...result, results: result.results.slice(0, 1), counts: { ...result.counts, failed: 0 } }
    expect(render(<RestoreOutcome result={whole} locale="en" onContinue={() => undefined} />)).toContain('border-ok-line')
  })
})

it('a message to resellers names those it did not reach', () => {
  expect(resellerEmailResult({ sent: [1], failed: [], withoutContact: [] }, 'en')).toMatchObject({ tone: 'ok', description: 'Sent: 1' })
  expect(resellerEmailResult({ sent: [1], failed: [{ username: 'bob' }], withoutContact: ['eve'] }, 'en'))
    .toMatchObject({ tone: 'warn', description: 'Sent: 1. Failed: 1 (bob). No contact email: eve' })
})

it('a new account names the skeleton files it misses', () => {
  expect(creationGaps({ skeleton: { copied: 2, failed: [] } }, 'en')).toEqual([])
  expect(creationGaps({ skeleton: { copied: 0, failed: ['public_html/index.html'] } }, 'en'))
    .toEqual(['Skeleton files not copied: 1 (public_html/index.html)'])
  expect(creationGaps({ skeleton: { copied: 0, failed: [], error: 'x' } }, 'en')).toHaveLength(1)
})

describe('a disk limit that is not in force', () => {
  const off = { code: 'disk_limit_not_in_force', reason: 'quota_off', message: null, usernames: ['alice', 'bob'] } as const

  it('is named in the answer of the change, with the next step', () => {
    const { tone, title, description } = hostWarningToast([off], 'en')
    expect([tone, title]).toEqual(['warn', 'Saved, but the disk limit is not in force'])
    expect(description).toContain('alice, bob')
    expect(description).toContain('Server > Set up this server')
    const refused = { ...off, reason: 'quota_not_set', message: 'No such process', usernames: ['carol'] } as const
    expect(hostWarningToast([refused], 'en').description).toBe('The server refused the disk limit of carol: No such process')
    expect(hostWarningToast([off, refused], 'ar').description).toContain('\u2066carol\u2069')
  })

  it('stays reported until the quotas are really on', () => {
    const reply = { filesystem: '/home', quota: { status: 'enabled' }, diskLimitGaps: [] }
    expect(quotaInitResult(reply, 'en').tone).toBe('ok')
    expect(quotaInitResult({ ...reply, diskLimitGaps: [{ username: 'alice' }] }, 'en'))
      .toMatchObject({ tone: 'warn', description: 'Failed: 1 (alice)' })
    const still = quotaInitResult({ ...reply, quota: { status: 'disabled' } }, 'en')
    expect([still.tone, still.title]).toEqual(['warn', 'Disk quotas are still off'])
    expect(still.description).toContain('xpanel-ctl quota-setup --apply --yes /home')
  })
})
