import type { ToastInput } from '../components/Toast.tsx'
import { formatDateTime, formatNumber } from '../lib/formatters.ts'
import { loadNamespace, translate } from '../lib/i18n.tsx'
import type { LocaleCode } from '../lib/types.ts'

await loadNamespace('sslStore')

/** What happened to one domain of an AutoSSL run. */
export interface AutoSslRow {
  readonly domain: string
  readonly result: string
  readonly code: string | null
  /** What the authority or the host said; the end of the certificate where one was issued. */
  readonly message: string
  /** The addresses the DNS of the domain names now, and those it must name. */
  readonly found: readonly string[] | null
  readonly expected: readonly string[] | null
  /** Names the certificate does not cover because they do not point to this server. */
  readonly leftOut: readonly string[] | null
}

export interface AutoSslCounts {
  readonly issued: number
  readonly refused: number
  readonly notReached: number
}

/** The answer of a whole run. */
export interface AutoSslRun {
  readonly counts: AutoSslCounts
  readonly stopped: string | null
  /** Whether the web server took the new certificates. */
  readonly reconcile: { readonly state: string; readonly error?: string }
  readonly results: readonly { readonly domain: string; readonly outcome: string; readonly reason?: string }[]
}

/** The answer of one certificate request. */
export interface IssuedCertificate {
  readonly names: readonly string[]
  readonly leftOut: readonly string[]
  readonly expected: readonly string[]
}

/** Why a domain got no certificate and what to do, for each reason the server gives. */
export const AUTO_SSL_REASONS: Readonly<Record<string, string>> = {
  suspended: 'sslStore.run.suspended',
  excluded: 'sslStore.run.excluded',
  'upload-kept': 'sslStore.run.uploadKept',
  'dns-not-pointing-here': 'sslStore.run.dnsNotPointingHere',
  'dns-no-address': 'sslStore.run.dnsNoAddress',
  'dns-no-answer': 'sslStore.run.dnsNoAnswer',
  'request-refused': 'sslStore.run.requestRefused',
  'request-timeout': 'sslStore.run.requestTimeout',
  'rate-limited': 'sslStore.run.rateLimited',
  'resolver-silent': 'sslStore.run.resolverSilent',
  'wildcard-kept': 'sslStore.run.wildcardKept',
  failed: 'sslStore.run.failed',
}

/** Names, addresses and the authority's words read left to right inside any sentence. */
const technical = (values: readonly string[]) => `\u2066${values.join(', ')}\u2069`

const NAMES_SHOWN = 5

/** The reason alone, as the notice of a run that stopped says it. */
export const reasonText = (locale: LocaleCode, code: string) =>
  AUTO_SSL_REASONS[code] ? translate(locale, AUTO_SSL_REASONS[code]) : code

/** One row of the certificate log as a sentence with its next step. */
export function rowText(locale: LocaleCode, row: AutoSslRow): string {
  if (row.result === 'issued') {
    if (row.leftOut?.length) return leftOutText(locale, row.leftOut, row.expected ?? [])
    return translate(locale, 'sslStore.run.validUntil', { time: formatDateTime(row.message, locale) })
  }
  const key = row.code ? AUTO_SSL_REASONS[row.code] : undefined
  if (!key) return row.message
  return translate(locale, key, {
    found: technical(row.found ?? []),
    expected: technical(row.expected ?? []),
    said: technical([row.message]),
  })
}

/** The names a certificate went without: a wildcard for its DNS, any other for where it leads. */
function leftOutText(locale: LocaleCode, leftOut: readonly string[], expected: readonly string[]): string {
  const wildcards = leftOut.filter(name => name.startsWith('*.'))
  const names = leftOut.filter(name => !name.startsWith('*.'))
  return [
    names.length > 0 && translate(locale, 'sslStore.run.leftOut', { names: technical(names), expected: technical(expected) }),
    wildcards.length > 0 && translate(locale, 'sslStore.run.leftOutWildcard', { names: technical(wildcards) }),
  ].filter(Boolean).join(' ')
}

export const countsText = (locale: LocaleCode, counts: AutoSslCounts) =>
  translate(locale, 'sslStore.run.counts', {
    issued: formatNumber(counts.issued, locale),
    refused: formatNumber(counts.refused, locale),
    notReached: formatNumber(counts.notReached, locale),
  })

/** The end of a run: how many got a certificate, which did not, and where the reasons are. */
export function runToast(locale: LocaleCode, run: AutoSslRun): ToastInput {
  const skipped = ['valid', 'suspended', 'excluded', 'upload-kept']
  const refused = run.results
    .filter(r => r.outcome !== 'issued' && !skipped.includes(r.reason ?? ''))
    .map(r => r.domain)
  const title = translate(locale, 'sslStore.run.done', { counts: countsText(locale, run.counts) })
  if (run.reconcile.state === 'failed') {
    return { title, description: translate(locale, 'sslStore.run.notServed', { said: technical([run.reconcile.error ?? '']) }), tone: 'bad' }
  }
  if (run.stopped) return { title, description: reasonText(locale, run.stopped), tone: 'warn' }
  if (refused.length === 0) return { title, tone: 'ok' }
  const names = technical([...refused.slice(0, NAMES_SHOWN), ...(refused.length > NAMES_SHOWN ? ['…'] : [])])
  return { title, description: translate(locale, 'sslStore.run.refusedNames', { names }), tone: 'warn' }
}

/** The end of one request: the names the certificate covers, and the one it does not. */
export function issuedToast(locale: LocaleCode, title: string, issued: IssuedCertificate): ToastInput {
  const covered = translate(locale, 'sslStore.run.issuedFor', { names: technical(issued.names) })
  if (issued.leftOut.length === 0) return { title, description: covered, tone: 'ok' }
  return { title, description: `${covered} ${leftOutText(locale, issued.leftOut, issued.expected)}`, tone: 'warn' }
}
