import type { MessageValues } from '../../../lib/i18n.tsx'
import type { LocaleCode } from '../../../lib/types.ts'

/** The records of one name and type beside what the domain's provider answers; a text stands on its own. */
export interface ProviderRecordSet {
  readonly name: string
  readonly type: string
  readonly records: readonly { readonly priority: number | null; readonly content: string }[]
  readonly state: 'same' | 'missing' | 'differs' | 'proxied' | 'unchecked'
  /** When a record that is not there can be put there: at once, or with the move of the website or mail. */
  readonly when: 'now' | 'move' | null
  readonly published: readonly string[]
}

export interface ProviderRecords {
  readonly zone: string
  /** The domain the provider keeps the records under. */
  readonly providerZone: string | null
  readonly nameServers: readonly string[]
  /** Whether another server answers for the zone; null when that could not be told. */
  readonly elsewhere: boolean | null
  readonly connected: boolean
  readonly records: readonly ProviderRecordSet[]
}

export type Part = 'now' | 'move' | 'proxied' | 'unchecked' | 'all'

const partOf = (set: ProviderRecordSet): Part | null =>
  set.when ?? (set.state === 'proxied' || set.state === 'unchecked' ? set.state : null)

/** What is left to do at the provider, in order; every record when nothing was compared. */
export function partsOf({ elsewhere, records }: ProviderRecords): readonly (readonly [Part, readonly ProviderRecordSet[]])[] {
  if (!elsewhere) return records.length ? [['all', records]] : []
  return (['now', 'move', 'proxied', 'unchecked'] as const)
    .map(part => [part, records.filter(set => partOf(set) === part)] as const)
    .filter(([, sets]) => sets.length > 0)
}

/** A record's name as the page of a DNS provider asks for it. */
export function shortName(name: string, { zone, providerZone }: ProviderRecords): string {
  const domain = providerZone ?? zone
  return name === domain ? '@' : name.endsWith(`.${domain}`) ? name.slice(0, -domain.length - 1) : name
}

/** Cloudflare may stand in front of a website only: mail has to reach the server itself. */
export const mindsProxy = ({ elsewhere, nameServers }: ProviderRecords) =>
  !elsewhere || nameServers.some(server => server.endsWith('.ns.cloudflare.com'))

type Say = (key: string, values?: MessageValues) => string

export const serversOf = ({ nameServers }: ProviderRecords, locale: LocaleCode) => new Intl.ListFormat(locale).format(nameServers)

/** What to do with the records, for the page and for the message. */
export function introOf(data: ProviderRecords, say: Say, locale: LocaleCode): string {
  const { elsewhere } = data
  return say(elsewhere ? 'introElsewhere' : elsewhere === false ? 'introHere' : 'introUnknown', { servers: serversOf(data, locale) })
}

/** The whole list as a message for whoever keeps the domain's DNS. */
export function messageOf(data: ProviderRecords, say: Say, locale: LocaleCode): string {
  const lines = [say('messageTitle', { domain: data.providerZone ?? data.zone }), introOf(data, say, locale)]
  if (mindsProxy(data)) lines.push(say('proxyNote'))
  for (const [part, sets] of partsOf(data)) {
    lines.push('', `== ${say(`part.${part}`)} ==`, say(`partNote.${part}`))
    for (const set of sets) {
      for (const [index, { priority, content }] of set.records.entries()) {
        lines.push('', `${say('type')}: ${set.type}`, `${say('name')}: ${shortName(set.name, data)}`)
        if (priority !== null) lines.push(`${say('priority')}: ${String(priority)}`)
        if (index === 0 && set.published.length) lines.push(`${say('published')}:`, ...set.published)
        // A value has a line of its own: beside Arabic words its ends would change places.
        lines.push(`${say('value')}:`, content)
      }
    }
  }
  return lines.join('\n')
}
