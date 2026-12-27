import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest'
import { apiGet } from '../lib/api-client.ts'
import { downloadTextFile } from '../lib/download.ts'
import { loadNamespace } from '../lib/i18n.tsx'
import type { MoveRecord } from '../surfaces/xwhm/server/move-server.ts'
import { downloadLog, filterLog, logRows, logText } from '../surfaces/xwhm/server/transfer-log.ts'

vi.mock('../lib/api-client.ts', async original => ({
  ...await original<typeof import('../lib/api-client.ts')>(),
  apiGet: vi.fn(),
}))
vi.mock('../lib/download.ts', () => ({ downloadTextFile: vi.fn() }))

const source = { host: 'source.example.test', port: 22, hostKeyFingerprint: 'verified-pin' }
const record = (cpanelUser: string, state: MoveRecord['state'], more: Partial<MoveRecord> = {}): MoveRecord => ({
  id: cpanelUser, state, running: false, error: null, createdAt: '2026-12-27T10:00:00Z', ssh: { ...source, cpanelUser }, ...more,
})
const now = new Date('2026-12-27T12:00:00Z')

beforeAll(() => loadNamespace('xwhmServer'))
beforeEach(() => vi.clearAllMocks())
afterEach(() => vi.unstubAllGlobals())

describe('the transfer log', () => {
  it('lists the accounts of every source, the last one that started first', () => {
    const rows = logRows([
      record('bob', 'imported', { startedAt: '2026-12-27T11:00:00Z' }),
      record('uploaded', 'imported', { ssh: null }),
      record('eve', 'imported', { createdAt: '2026-12-27T11:30:00Z', ssh: { ...source, host: 'other.example.test', port: 2222, cpanelUser: 'eve' } }),
      record('dave', 'failed'),
    ])
    expect(rows.map(row => [row.user, row.source, row.at])).toEqual([
      ['eve', 'other.example.test:2222', '2026-12-27T11:30:00Z'],
      ['bob', 'source.example.test', '2026-12-27T11:00:00Z'],
      ['dave', 'source.example.test', '2026-12-27T10:00:00Z'],
    ])
  })

  it('says how each one ended, and never that an account with a missing part arrived', () => {
    const result = (state: MoveRecord['state'], more?: Partial<MoveRecord>) => logRows([record('bob', state, more)])[0]?.result
    expect(result('queued', { running: true })).toBe('moving')
    expect(result('importing', { running: true })).toBe('moving')
    // Between its reading and its import, an account that is moved stands in review and still runs.
    expect(result('review', { running: true })).toBe('moving')
    expect(result('review')).toBe('fetched')
    expect(result('failed')).toBe('failed')
    expect(result('imported', { result: { notArrived: 0 } })).toBe('moved')
    expect(result('imported', { result: { notArrived: 2 } })).toBe('incomplete')
    expect(result('syncing', { running: true })).toBe('moved')
  })

  it('takes the name here and the main domain from what the record knows', () => {
    const [row] = logRows([record('bob', 'imported', { targetUsername: 'bobnew', domain: 'bob.example.test' })])
    expect(row).toMatchObject({ user: 'bobnew', domain: 'bob.example.test' })
    expect(logRows([record('bob', 'failed')])[0]?.domain).toBeNull()
  })

  it('filters by name, domain, source and result together', () => {
    const rows = logRows([
      record('bob', 'imported', { targetUsername: 'bobnew', domain: 'shop.example.test' }),
      record('eve', 'failed', { ssh: { ...source, port: 2222, cpanelUser: 'eve' } }),
    ])
    const users = (...filter: [string, string, Parameters<typeof filterLog>[3]]) => filterLog(rows, ...filter).map(row => row.record.id)
    expect(users('', '', '')).toHaveLength(2)
    expect(users('www.Shop.example', '', '')).toEqual(['bob'])
    expect(users('bobnew', '', '')).toEqual(['bob'])
    expect(users('', 'source.example.test:2222', '')).toEqual(['eve'])
    expect(users('', '', 'moved')).toEqual(['bob'])
    expect(users('eve', '', 'moved')).toEqual([])
  })

  it('writes every account with its facts and the log of each of its jobs, those of earlier tries too', () => {
    const rows = logRows([
      record('bob', 'failed', { error: 'The disk is full.', seconds: 75, jobIds: ['first', 'second'], domain: 'bob.example.test' }),
      record('eve', 'imported'),
    ])
    const text = logText('en', rows, new Map([['first', '[2026-12-27T10:00:10Z] Files: done\n']]), 'panel.example.test', now)
    expect(text).toContain('2 accounts')
    expect(text).toContain('bob (bob.example.test)')
    expect(text).toContain('Source: source.example.test\nStarted: 2026-12-27 10:00 UTC\nTime taken: 1m 15s\nResult: Failed\nReason: The disk is full.')
    expect(text).toContain('--- Step log 1 of 2\n[2026-12-27T10:00:10Z] Files: done\n')
    expect(text).toContain('--- Step log 2 of 2\nThe log of this step could not be read.')
    // An account without a measured time says none.
    expect(text.slice(text.indexOf('\neve\n'))).not.toContain('Time taken')
    expect(text).toContain('No steps were recorded for this account.')
  })

  it('names the steps as the page does and leaves every other line as it is', () => {
    const rows = logRows([record('bob', 'imported', { jobIds: ['one'] })])
    const log = '[2026-12-27T10:00:10Z] check-archive: done\nhome: skipped\nhooks: done\nthe archive holds 3 files: done well\n'
    const text = logText('en', rows, new Map([['one', log]]), 'panel.example.test', now)
    expect(text).toContain('[2026-12-27T10:00:10Z] Checking the archive: done\nCopying the home folder: skipped\nhooks: done\nthe archive holds 3 files: done well\n')
  })

  it('downloads the rows it is given, and one log that fails does not hold back the others', async () => {
    vi.stubGlobal('window', { location: { hostname: 'panel.example.test' } })
    vi.mocked(apiGet).mockImplementation(async path => {
      if (path === '/api/jobs/gone/log') throw new Error('not found')
      return { text: `steps of ${path}`, totalBytes: 1 }
    })
    const rows = logRows([record('bob', 'imported', { jobIds: ['gone', 'kept'] }), record('eve', 'imported', { jobIds: ['last'] })])
    await downloadLog('en', rows)
    expect(vi.mocked(apiGet).mock.calls.map(([path]) => path).sort()).toEqual(['/api/jobs/gone/log', '/api/jobs/kept/log', '/api/jobs/last/log'])
    const [text, name] = vi.mocked(downloadTextFile).mock.calls[0]!
    expect(name).toBe('transfer-log.txt')
    expect(text).toContain('steps of /api/jobs/kept/log')
    expect(text).toContain('steps of /api/jobs/last/log')
    expect(text).toContain('could not be read')
  })
})
