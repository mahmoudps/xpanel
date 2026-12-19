import { describe, expect, it } from 'vitest'
import {
  authenticationRecords, inspectResults, repairConfirmed, supportsRepair,
} from '../surfaces/xpanel/email/DeliverabilityPage.tsx'
import type { DnsZoneItem } from '../surfaces/xpanel/email/types.ts'

const domain = 'owner.invalid'
const target = { domain, revision: 'saved' }
const pass = { state: 'pass', cause: 'ok', detail: 'example' } as const
const result = { domain, spf: pass, dkim: pass, dmarc: pass, ptr: pass, mx: pass }
const report = { checkedAt: '2026-12-19T13:00:00Z', timedOut: false, results: [result] }
const fail = (cause: string) => ({ state: 'fail', cause, detail: 'example' } as const)
type Report = Parameters<typeof inspectResults>[1]
const inspect = (change: Partial<Report['results'][number]>) =>
  inspectResults([target], { ...report, results: [{ ...result, ...change }] }).get(domain)!
const zone = (rows: [string, string][]): DnsZoneItem => ({
  id: 'zone', name: domain, serial: 1, accountId: 'owner',
  records: rows.map(([name, content], index) => ({
    id: String(index), zone: domain, name, content, type: 'TXT', ttl: 300, priority: null,
  })),
})

describe('mail DNS inspection', () => {
  it('keeps only requested domains with five checks, the saved revision and the agent timestamp', () => {
    const data = inspectResults([target], { ...report, results: [result, { ...result, domain: 'other.invalid' }] })
    expect([...data.keys()]).toEqual([domain])
    expect(data.get(domain)).toMatchObject({ revision: target.revision, checkedAt: report.checkedAt })
    expect(data.get(domain)?.findings.map(item => item.state)).toEqual(Array(5).fill('pass'))
  })

  it('prioritizes failures, warnings and unknowns before passed checks without treating a timeout as a failure', () => {
    const data = inspect({
      ptr: fail('ptr_missing'), mx: { ...pass, state: 'warn', cause: 'mx_elsewhere' },
      spf: { ...pass, state: 'unknown', cause: 'lookup_timeout' },
    })
    expect(data.findings.map(item => item.check)).toEqual(['ptr', 'mx', 'spf', 'dkim', 'dmarc'])
    expect(supportsRepair(data, undefined)).toBe(false)
  })

  it.each([
    { ...report, checkedAt: 'invalid' },
    { ...report, results: [] },
    { ...report, results: [result, result] },
    { ...report, results: [{ domain, spf: pass }] },
    { ...report, results: [{ ...result, dmarc: { ...pass, cause: 'dmarc_invalid' } }] },
    { ...report, results: [{ ...result, dkim: { ...pass, state: 'unexpected' } }] },
  ])('does not pass an ambiguous inspection %#', value => {
    const observation = inspectResults([target], value as Report).get(domain)
    expect(observation?.findings[0]?.state).toBe('unknown')
    expect(supportsRepair(observation, undefined)).toBe(false)
  })

  it('uses the exact owner and actual selectors in a parent zone, excluding unrelated records', () => {
    const saved = zone([
      ['@', 'v=spf1 -all'], ['sender', 'v=spf1 ~all'], ['_dmarc.sender.owner.invalid.', 'v=DMARC1; p=reject'],
      ['mail._domainkey', 'v=DKIM1; p=other'], ['news._domainkey.sender', 'v=DKIM1; p=example'],
      ['_dmarc.unrelated', 'v=DMARC1; p=none'], ['sender', 'unrelated'],
    ])
    expect(authenticationRecords('sender.owner.invalid', saved).map(item => item.host)).toEqual([
      'sender.owner.invalid', '_dmarc.sender.owner.invalid', 'news._domainkey.sender.owner.invalid',
    ])
  })

  it('only proposes changes the batch can make with a known signing key', () => {
    const spf = fail('spf_missing')
    expect(supportsRepair(inspect({ spf }), zone([]))).toBe(true)
    expect(supportsRepair(inspect({ spf }), zone([['@', 'v=spf1 -all']]))).toBe(false)
    expect(supportsRepair(inspect({ spf, dkim: { ...pass, state: 'unknown', cause: 'dkim_key_unknown' } }), zone([]))).toBe(false)
    expect(supportsRepair(inspect({ dkim: fail('dkim_mismatch') }), zone([]))).toBe(true)
    expect(supportsRepair(inspect({ dmarc: fail('dmarc_invalid') }), zone([]))).toBe(false)
    expect(supportsRepair(inspect({ dmarc: fail('dmarc_missing') }), zone([['_dmarc', 'invalid']]))).toBe(false)
  })

  it('requires explicit confirmation and returned records for the whole requested scope', () => {
    const provisioned = [{ domain, spf: 'v=spf1 ~all', dkim: 'v=DKIM1; p=example', dmarc: 'v=DMARC1; p=quarantine' }]
    expect(repairConfirmed([domain], { nativeApplied: true, provisioned })).toBe(true)
    expect(repairConfirmed([domain], { provisioned })).toBe(false)
    expect(repairConfirmed([domain], { nativeApplied: false, provisioned })).toBe(false)
    expect(repairConfirmed([domain, 'other.invalid'], { nativeApplied: true, provisioned })).toBe(false)
    expect(repairConfirmed([domain], { nativeApplied: true, provisioned: [{ ...provisioned[0]!, dkim: '' }] })).toBe(false)
  })
})
