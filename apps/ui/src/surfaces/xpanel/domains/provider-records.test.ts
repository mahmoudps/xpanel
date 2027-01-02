import { describe, expect, it } from 'vitest'
import { loadNamespace, translate, type MessageValues } from '../../../lib/i18n.tsx'
import { messageOf, partsOf, type ProviderRecords, type ProviderRecordSet } from './provider-records.ts'

await loadNamespace('xpanelDomains')

const set = (name: string, type: string, content: string, more: Partial<ProviderRecordSet> = {}): ProviderRecordSet => ({
  name, type, records: [{ priority: null, content }], state: 'missing', when: 'now', published: [], ...more,
})
const say = (locale: 'en' | 'ar') => (key: string, values?: MessageValues) => translate(locale, `xpanelDomains.providerRecords.${key}`, values)
const elsewhere: ProviderRecords = {
  zone: 'shop.example',
  providerZone: 'shop.example',
  nameServers: ['ada.ns.cloudflare.com', 'bob.ns.cloudflare.com'],
  elsewhere: true,
  connected: false,
  records: [
    set('shop.example', 'A', '192.0.2.10', { state: 'proxied', when: null, published: ['104.21.5.5'] }),
    set('mail.shop.example', 'A', '192.0.2.10'),
    set('www.shop.example', 'CNAME', 'shop.example', { state: 'same', when: null }),
    set('shop.example', 'MX', '', {
      records: [{ priority: 10, content: 'mail.shop.example' }], state: 'differs', when: 'move', published: ['5 mx1.other.example'],
    }),
  ],
}

describe('records for a DNS provider', () => {
  it('puts what can be added at once first and leaves out what is there', () => {
    expect(partsOf(elsewhere).map(([part, sets]) => [part, sets.map(one => one.type)])).toEqual([
      ['now', ['A']], ['move', ['MX']], ['proxied', ['A']],
    ])
  })

  it('lists every record of a zone this server answers for', () => {
    expect(partsOf({ ...elsewhere, elsewhere: false })).toEqual([['all', elsewhere.records]])
    expect(partsOf({ ...elsewhere, elsewhere: false, records: [] })).toEqual([])
  })

  it('writes the list as a message, each value on a line of its own', () => {
    const text = messageOf(elsewhere, say('en'), 'en')
    expect(text).toContain('DNS records for shop.example\n')
    expect(text).toContain('ada.ns.cloudflare.com and bob.ns.cloudflare.com')
    expect(text).toContain('Type: A\nName: mail\nValue:\n192.0.2.10')
    expect(text).toContain('Type: MX\nName: @\nPriority: 10\nThere now:\n5 mx1.other.example\nValue:\nmail.shop.example')
    expect(text).toContain('DNS only')
    expect(text).not.toContain('Name: www')
    expect(messageOf(elsewhere, say('ar'), 'ar')).toContain('النوع: A\nالاسم: mail\nالقيمة:\n192.0.2.10')
  })

  it('names the records of a subdomain as its domain keeps them', () => {
    const sub = { ...elsewhere, zone: 'new.shop.example', records: [set('new.shop.example', 'A', '192.0.2.10')] }
    expect(messageOf(sub, say('en'), 'en')).toContain('Name: new\n')
  })
})
