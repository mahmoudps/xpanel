import { renderToStaticMarkup } from 'react-dom/server'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import { ToastProvider } from '../components/Toast.tsx'
import { apiPost } from '../lib/api-client.ts'
import { I18nProvider } from '../lib/i18n.tsx'
import { BulkTtlCard } from '../surfaces/xwhm/mail/BulkTtlCard.tsx'
import {
  applyTtl, changeDomains, changing, checkDomains, checksToast, domainsToast, mailboxesToast, maintainMailboxes, previewTtl, readZoneReport, ttlToast,
} from '../surfaces/xwhm/mail/bulk.ts'

vi.mock('../lib/api-client.ts', async original => ({ ...await original<typeof import('../lib/api-client.ts')>(), apiPost: vi.fn() }))

const post = vi.mocked(apiPost)
const names = (count: number, name: string) => Array.from({ length: count }, (_, i) => `${name}${i}.example.com`)
const bodies = () => post.mock.calls.map(([, body]) => body as Record<string, readonly unknown[]>)
const summary = (over: object = {}) => ({ applied: 0, refused: 0, reviewRequired: 0, notAttempted: 0, ...over })

beforeEach(() => { post.mockReset() })

describe('an action on many domains', () => {
  const ids = names(60, 'site')

  it('reaches every one, 25 in a request, and adds the results up', async () => {
    post.mockImplementation(async (_, body) => ({ summary: summary({ applied: (body as { domains: unknown[] }).domains.length - 1, refused: 1 }) }))
    const run = await changeDomains('delete', ids)
    expect(bodies().map(body => body.domains?.length)).toEqual([25, 25, 10])
    expect(bodies().flatMap(body => body.domains)).toEqual(ids.map(id => ({ id })))
    expect(run).toEqual({ applied: 57, refused: 3, reviewRequired: 0, open: 0, error: undefined })
    expect(domainsToast(run, 'en')).toEqual({ title: 'Bulk domain action completed', description: 'Applied: 57, Refused: 3, Review: 0', tone: 'warn' })
  })

  it('stops after a result nobody can prove and counts the rest', async () => {
    post.mockResolvedValueOnce({ summary: summary({ applied: 25 }) })
      .mockResolvedValueOnce({ summary: summary({ applied: 4, reviewRequired: 1, notAttempted: 20 }) })
    const run = await changeDomains('stop', ids)
    expect(post).toHaveBeenCalledTimes(2)
    expect(run).toMatchObject({ applied: 29, reviewRequired: 1, open: 30 })
    expect(domainsToast(run, 'en')).toEqual({
      title: 'The action stopped before the end', description: 'Applied: 29, Refused: 0, Review: 1, Without a result: 30', tone: 'warn',
    })
  })

  it('reports a request that failed with its reason and the right numbers', async () => {
    post.mockResolvedValueOnce({ summary: summary({ applied: 25 }) }).mockRejectedValueOnce(new Error('The server did not answer.'))
    const toast = domainsToast(await changeDomains('stop', ids), 'en')
    expect(post).toHaveBeenCalledTimes(2)
    expect(toast.description).toBe('Applied: 25, Refused: 0, Review: 0, Without a result: 35. The server did not answer.')
    expect(toast.tone).toBe('warn')
  })

  it('fails as a whole when the first request fails', async () => {
    post.mockRejectedValue(new Error('refused'))
    await expect(changeDomains('stop', ids)).rejects.toThrow('refused')
  })
})

describe('maintenance of many mailboxes', () => {
  const mailboxes = names(70, 'box')
  const follow = (request: Promise<unknown>) => request

  it('starts a job for 32 at a time and names how many follow', async () => {
    const waiting: number[] = []
    post.mockResolvedValue({})
    const run = await maintainMailboxes('resync', mailboxes, follow, left => waiting.push(left))
    expect(bodies().map(body => body.mailboxes?.length)).toEqual([32, 32, 6])
    expect(waiting).toEqual([38, 6, 0])
    expect(run).toEqual({ done: 70, open: [], error: undefined })
  })

  it('says how many are done when a job fails, the first one included', async () => {
    post.mockResolvedValueOnce({}).mockRejectedValueOnce(new Error('No space left.'))
    const later = mailboxesToast(await maintainMailboxes('resync', mailboxes, follow, () => {}), 'en')
    expect(later.description).toBe('Finished: 32, Without a result: 38. No space left.')
    post.mockRejectedValueOnce(new Error('No space left.'))
    const first = mailboxesToast(await maintainMailboxes('resync', mailboxes, follow, () => {}), 'en')
    expect(first.description).toBe('Finished: 0, Without a result: 70. No space left.')
  })
})

describe('the check of many domains', () => {
  it('checks all and hands on each reply as it comes', async () => {
    const seen: unknown[] = []
    post.mockImplementation(async (_, body) => body)
    const run = await checkDomains(names(120, 'mail'), 50, reply => seen.push(reply))
    expect(seen).toHaveLength(3)
    expect(run.done).toBe(120)
    expect(checksToast(run, false, 'en')).toMatchObject({ description: 'Checked 120 domains.', tone: 'ok' })
    expect(checksToast(run, true, 'en').tone).toBe('warn')
  })

  it('names the domains that were not checked', async () => {
    post.mockResolvedValueOnce({}).mockRejectedValueOnce(new Error('Time is up.'))
    const few = checksToast(await checkDomains(names(52, 'mail'), 50, () => {}), false, 'en')
    expect(few.description).toBe('Checked 50 domains. Not checked: mail50.example.com, mail51.example.com. Time is up.')
    post.mockResolvedValueOnce({}).mockRejectedValueOnce(new Error('Time is up.'))
    const many = checksToast(await checkDomains(names(75, 'mail'), 50, () => {}), false, 'en')
    expect(many.description).toContain('mail59.example.com and 15 more')
  })
})

describe('a report over every zone', () => {
  const all = names(60, 'zone')
  const page = async (at: number) => ({ zones: all.slice((at - 1) * 25, at * 25), total: all.length })

  it('reads page after page and shows what has come so far', async () => {
    const shown: number[] = []
    let last: readonly string[] = []
    await readZoneReport(page, ({ zones, total }) => {
      expect(total).toBe(60)
      shown.push(zones.length)
      last = zones
    })
    expect(shown).toEqual([25, 50, 60])
    expect(last).toEqual(all)
  })

  it('keeps the zones it read when a later page fails, and asks once for a server without zones', async () => {
    const show = vi.fn()
    const read = async (at: number) => {
      if (at === 2) throw new Error('Time is up.')
      return page(at)
    }
    await expect(readZoneReport(read, show)).rejects.toThrow('Time is up.')
    expect(show.mock.lastCall).toEqual([{ zones: all.slice(0, 25), total: 60 }])
    const none = vi.fn(async () => ({ zones: [], total: 0 }))
    await readZoneReport(none, show)
    expect(none).toHaveBeenCalledTimes(1)
  })
})

describe('one TTL for many zones', () => {
  const zones = names(40, 'zone')
  const row = (zone: string) => ({ zone, state: zone === 'zone3.example.com' ? 'unchanged' : 'ready', changes: 2, revision: `r-${zone}` })

  it('previews and changes the chosen zones and no other, each at the revision of its preview', async () => {
    post.mockImplementation(async (path, body) => path.endsWith('preview')
      ? { zones: (body as { zones: string[] }).zones.map(row) }
      : { results: (body as { zones: unknown[] }).zones.map((_, i) => ({ state: i ? 'applied' : 'conflict' })) })
    const preview = await previewTtl(600, zones)
    expect(bodies().map(body => body.zones?.length)).toEqual([32, 8])
    expect(bodies().flatMap(body => body.zones)).toEqual(zones)
    post.mockClear()
    const run = await applyTtl(preview)
    expect(changing(preview)).toHaveLength(39)
    expect(bodies().map(body => body.zones?.length)).toEqual([32, 7])
    expect(bodies()[0]).toMatchObject({ ttl: 600, zones: expect.arrayContaining([{ zone: 'zone0.example.com', expectedZoneRevision: 'r-zone0.example.com' }]) })
    expect(ttlToast(run, 'en')).toEqual({
      title: 'TTL updated', description: 'Updated: 37, Changed since the preview and left as they are: 2', tone: 'warn',
    })
  })

  it('has no half preview, and reports a change that stopped', async () => {
    post.mockResolvedValueOnce({ zones: zones.slice(0, 32).map(row) }).mockRejectedValueOnce(new Error('lost'))
    await expect(previewTtl(600, zones)).rejects.toThrow('lost')
    post.mockResolvedValueOnce({ results: Array.from({ length: 32 }, () => ({ state: 'applied' })) }).mockRejectedValueOnce(new Error('Lost.'))
    const run = await applyTtl({ ttl: 600, rows: zones.map(zone => ({ ...row(zone), state: 'ready' })) })
    expect(ttlToast(run, 'en').description).toBe('Updated: 32, Without a result: 8. Lost.')
  })

  it('offers every zone, none chosen at first, and no change before a preview', () => {
    const html = renderToStaticMarkup(
      <I18nProvider><ToastProvider><BulkTtlCard zones={zones} beside loading={false} onRefresh={() => {}} onApplied={async () => {}} /></ToastProvider></I18nProvider>,
    )
    expect(html.match(/type="checkbox"/g)).toHaveLength(zones.length + 1)
    expect(html).not.toContain('checked=""')
    expect(html).toContain('0 of 40 chosen')
    expect(html).toContain('zone39.example.com')
    expect(html).toMatch(/<button[^>]*disabled=""[^>]*>(?:(?!<\/button>).)*Preview TTL changes/)
    expect(html).not.toContain('>Apply<')
  })
})
