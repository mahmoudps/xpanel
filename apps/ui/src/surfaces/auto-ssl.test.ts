import { describe, expect, it } from 'vitest'
import { AUTO_SSL_REASONS, issuedToast, reasonText, rowText, runToast, type AutoSslRow } from './auto-ssl.ts'
import source from '../../../../rust/crates/xpanel-state/src/autossl.rs?raw'

const plain = (text: string | undefined) => (text ?? '').replace(/[\u2066-\u2069]/g, '')

const row = (over: Partial<AutoSslRow>): AutoSslRow => ({
  domain: 'example.com', result: 'skipped', code: null, message: '', found: null, expected: null, leftOut: null, ...over,
})

describe('the words of an AutoSSL run', () => {
  it('has a sentence for every reason the server gives, in both languages', () => {
    const body = /pub enum AutoSslReason \{([\s\S]*?)\n\}/.exec(source)?.[1] ?? ''
    const reasons = [...body.matchAll(/^ {4}([A-Z]\w+),$/gm)]
      .map(m => m[1]!.replace(/(?<=.)[A-Z]/g, c => `-${c}`).toLowerCase())
      // A certificate that is still good is not in the log.
      .filter(reason => reason !== 'valid')
    expect(reasons.length).toBeGreaterThan(5)
    expect(Object.keys(AUTO_SSL_REASONS).sort()).toEqual(reasons.sort())
    for (const reason of reasons) {
      expect(reasonText('en', reason)).not.toContain('sslStore.')
      expect(reasonText('ar', reason)).not.toContain('sslStore.')
    }
  })

  it('says where a domain points and where it must point', () => {
    const text = rowText('en', row({ code: 'dns-not-pointing-here', found: ['198.51.100.9'], expected: ['192.0.2.10'] }))
    expect(plain(text)).toBe('The domain points to 198.51.100.9, which does not pass requests on to this server. Point it to 192.0.2.10; the next run requests the certificate.')
  })

  it('warns when a run left domains without a certificate, and names them', () => {
    const done = { counts: { issued: 1, refused: 1, notReached: 0 }, stopped: null, reconcile: { state: 'applied' } }
    const results = [
      { domain: 'a.test', outcome: 'issued' },
      { domain: 'b.test', outcome: 'failed', reason: 'request-refused' },
      { domain: 'c.test', outcome: 'skipped', reason: 'valid' },
    ]
    const toast = runToast('en', { ...done, results })
    expect(toast.tone).toBe('warn')
    expect(plain(toast.title)).toBe('AutoSSL finished: 1 issued, 1 refused, 0 not reached')
    expect(plain(toast.description)).toContain('Refused: b.test.')
    expect(runToast('en', { ...done, results: results.slice(0, 1) }).tone).toBe('ok')
    expect(runToast('en', { ...done, stopped: 'rate-limited', results }).description).toBe(reasonText('en', 'rate-limited'))
    const unserved = runToast('en', { ...done, reconcile: { state: 'failed', error: 'nginx: no' }, results })
    expect(unserved.tone).toBe('bad')
    expect(plain(unserved.description)).toContain('nginx: no')
  })

  it('names the www name a certificate does not cover', () => {
    const toast = issuedToast('en', 'Certificate issued', {
      names: ['example.com'], leftOut: ['www.example.com'], expected: ['192.0.2.10'],
    })
    expect(toast.tone).toBe('warn')
    expect(plain(toast.description)).toContain('Issued for example.com. Issued without www.example.com')
  })
})
