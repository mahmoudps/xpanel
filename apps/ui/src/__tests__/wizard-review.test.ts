import { describe, expect, it } from 'vitest'
import { provisioningState } from '../surfaces/xwhm/accounts/CreateAccountPage.tsx'
import {
  componentsReady, filesReady, inspected, partsVerified, restoreVerified,
  type FilePreview, type MailPreview, type RestoreResult,
} from '../surfaces/xwhm/server/restore-review.ts'

const archive = { file: 'sample.tar', bytes: 4096, integrity: 'unverified', sha256: 'a'.repeat(64) }
const mailbox = ['inbox@example.invalid']
const base = { archive, revision: 'r', writer: 'available', quota: { fits: true } } as const
const mail: MailPreview = {
  ...base, mailboxes: mailbox, counts: { messages: 5, present: 2, batch: 2, remaining: 1, refused: 0 },
}
const files: FilePreview = {
  ...base, destination: { mode: 'in-place' },
  rows: [
    { path: 'a,b', destination: 'a,b', exists: 'yes', bytes: 1, action: 'restore' },
    { path: 'c', destination: 'c', exists: 'no', bytes: 1, action: 'restore' },
  ],
}
const result: RestoreResult = {
  archive, revision: 'r', complete: true, verificationRequired: false,
  counts: { restored: 1, 'skipped-exists': 1, failed: 0, 'not-attempted': 0 },
}

describe('restore review', () => {
  it('requires an inspected archive and a matching current preview for any selected mailbox', () => {
    const ready = (preview: MailPreview | null, names = mailbox) =>
      componentsReady(archive, archive.file, preview, names, [], [])
    expect(ready(null)).toBe(false)
    expect(ready(mail)).toBe(true)
    expect(ready(mail, ['other@example.invalid'])).toBe(false)
    expect(ready({ ...mail, archive: { ...archive, bytes: 8192 } })).toBe(false)
    expect(ready({ ...mail, archive: { ...archive, file: 'other.tar' } })).toBe(false)
    expect(ready({ ...mail, writer: 'unavailable' })).toBe(false)
    expect(ready({ ...mail, revision: '' })).toBe(false)
    expect(ready({ ...mail, quota: { fits: false } })).toBe(false)
    expect(ready({ ...mail, counts: { ...mail.counts, refused: 1 } })).toBe(false)
    expect(ready({ ...mail, counts: { ...mail.counts, batch: 0, present: 5, remaining: 0 } })).toBe(false)
    expect(componentsReady(archive, archive.file, null, mailbox, ['db'], [])).toBe(false)
  })

  it('allows a deliberate database or zone restore without a mailbox and checks returned names', () => {
    expect(componentsReady(archive, archive.file, null, [], [], [])).toBe(false)
    expect(componentsReady(archive, archive.file, null, [], ['db'], [])).toBe(true)
    expect(componentsReady(archive, 'other.tar', null, [], ['db'], [])).toBe(false)
    expect(componentsReady(undefined, archive.file, null, [], [], ['example.invalid'])).toBe(false)
    expect(inspected({ ...archive, integrity: 'rejected' }, archive.file)).toBe(false)
    expect(inspected({ ...archive, sha256: '' }, archive.file)).toBe(false)
    const parts = { file: archive.file, restored: { databases: ['db'], zones: ['example.invalid'] } }
    expect(partsVerified(parts, archive.file, ['db'], ['example.invalid'])).toBe(true)
    expect(partsVerified(parts, archive.file, ['db', 'other'], ['example.invalid'])).toBe(false)
    expect(partsVerified(parts, archive.file, ['db'], ['other.invalid'])).toBe(false)
  })

  it('matches exact paths, destination and permissions instead of a comma-joined path list', () => {
    const paths = ['a,b', 'c']
    expect(filesReady(files, archive, paths, 'in-place')).toBe(true)
    expect(filesReady(files, archive, ['a', 'b,c'], 'in-place')).toBe(false)
    expect(filesReady(files, archive, paths, 'replace')).toBe(false)
    expect(filesReady({ ...files, writer: 'unavailable' }, archive, paths, 'in-place')).toBe(false)
    expect(filesReady({ ...files, quota: { fits: false } }, archive, paths, 'in-place')).toBe(false)
    const refused = { ...files, rows: files.rows.map(row => ({ ...row, action: 'refuse' as const })) }
    expect(filesReady(refused, archive, paths, 'in-place')).toBe(false)
  })

  it('checks the returned revision and individual outcomes even after a successful HTTP response', () => {
    expect(restoreVerified(result, files)).toBe(true)
    expect(restoreVerified({ ...result, complete: false }, files)).toBe(false)
    expect(restoreVerified({ ...result, verificationRequired: true }, files)).toBe(false)
    expect(restoreVerified({ ...result, revision: 'other' }, files)).toBe(false)
    expect(restoreVerified({ ...result, counts: { ...result.counts, failed: 1 } }, files)).toBe(false)
    expect(restoreVerified(result, { ...files, destination: { mode: 'replace' } })).toBe(false)
    const batch = { ...result, counts: { ...result.counts, restored: 2, 'skipped-exists': 0 }, complete: false, remaining: 1 }
    expect(restoreVerified(batch, mail)).toBe(true)
    expect(restoreVerified({ ...batch, complete: true }, mail)).toBe(false)
    expect(restoreVerified({ ...batch, remaining: 2 }, mail)).toBe(false)
  })
})

describe('account creation evidence', () => {
  it('requires the requested identity or a confirmed operation with the same ID', () => {
    const account = { username: 'sample', id: 'acc', primaryDomain: 'example.invalid' }
    const check = (reply: Parameters<typeof provisioningState>[0], id?: string) =>
      provisioningState(reply, account.username, account.primaryDomain, id)
    expect(check({})).toBe('unknown')
    expect(check({ account })).toBe('succeeded')
    expect(check({ account: { ...account, username: 'other' } })).toBe('unknown')
    expect(check({ account, status: 'accepted' })).toBe('unknown')
    expect(check({ operation: { id: 'a', status: 'queued' } })).toBe('queued')
    expect(check({ operation: { id: 'a', status: 'running' } }, 'a')).toBe('running')
    expect(check({ operation: { id: 'a', status: 'succeeded' } }, 'b')).toBe('unknown')
    expect(check({ operation: { id: 'a', status: 'succeeded' } }, 'a')).toBe('succeeded')
    expect(check({ operation: { id: 'a', status: 'failed' }, result: { account } }, 'a')).toBe('failed')
  })
})
