import type { ToastInput } from '../../../components/Toast.tsx'
import { apiPost } from '../../../lib/api-client.ts'
import { sendInBatches } from '../../../lib/batches.ts'
import { formatNumber } from '../../../lib/formatters.ts'
import { translate } from '../../../lib/i18n.tsx'
import type { LocaleCode } from '../../../lib/types.ts'
import { extractErrorMessage } from './shared.tsx'
import './messages.ts'

/** The most items one request takes, as the server checks them (domain_ops.rs, mail_maintenance.rs, dns_tools.rs). */
const DOMAINS_PER_REQUEST = 25
const MAILBOXES_PER_JOB = 32
const ZONES_PER_REQUEST = 32

export type DomainAction = 'stop' | 'start' | 'backup' | 'delete'

interface DomainSummary {
  readonly applied: number
  readonly refused: number
  readonly reviewRequired: number
  readonly notAttempted: number
}

export interface DomainRun {
  readonly applied: number
  readonly refused: number
  readonly reviewRequired: number
  /** Domains without a confirmed result: never reached, or in a request that failed. */
  readonly open: number
  readonly error?: unknown
}

/**
 * Applies one action to every given domain. The server ends a request at the first result it cannot prove, so the next
 * one is not sent either.
 */
export async function changeDomains(action: DomainAction, ids: readonly string[]): Promise<DomainRun> {
  const run = await sendInBatches(
    ids,
    DOMAINS_PER_REQUEST,
    batch => apiPost<{ readonly summary: DomainSummary }>('/api/domains/bulk-actions', { action, domains: batch.map(id => ({ id })) }),
    ({ summary }) => summary.reviewRequired === 0 && summary.notAttempted === 0,
  )
  const sum = (field: keyof DomainSummary) => run.replies.reduce((total, { summary }) => total + summary[field], 0)
  return {
    applied: sum('applied'),
    refused: sum('refused'),
    reviewRequired: sum('reviewRequired'),
    open: sum('notAttempted') + run.left.length,
    error: run.error,
  }
}

/** The parts of a result with the reason it ended early, as one line. */
function told(locale: LocaleCode, parts: readonly (string | false)[], error?: unknown): string {
  const line = parts.filter(Boolean).join(translate(locale, 'common.listSeparator'))
  return error === undefined ? line : `${line}. ${extractErrorMessage(error, locale).message}`
}
const withoutResult = (locale: LocaleCode, count: number) =>
  count > 0 && translate(locale, 'xwhmMail.bulk.withoutResult', { count: formatNumber(count, locale) })

export function domainsToast(run: DomainRun, locale: LocaleCode): ToastInput {
  const { applied, refused, reviewRequired, open, error } = run
  return {
    title: translate(locale, open > 0 ? 'xwhmMail.bulk.stoppedEarly' : 'xwhmMail.domains.bulkDomainActionCompleted'),
    description: told(locale, [
      translate(locale, 'xwhmMail.domains.appliedAppliedRefusedRefusedReview', {
        applied: formatNumber(applied, locale), refused: formatNumber(refused, locale), reviewRequired: formatNumber(reviewRequired, locale),
      }),
      withoutResult(locale, open),
    ], error),
    tone: refused > 0 || reviewRequired > 0 || open > 0 ? 'warn' : 'ok',
  }
}

export interface ItemRun {
  readonly done: number
  /** The items without a confirmed result. */
  readonly open: readonly string[]
  readonly error?: unknown
}

/** Counts a run whose first request failed as well: nothing is done, everything is open. */
async function counted(items: readonly string[], run: Promise<{ readonly left: readonly string[]; readonly error?: unknown }>): Promise<ItemRun> {
  try {
    const { left, error } = await run
    return { done: items.length - left.length, open: left, error }
  } catch (error) {
    return { done: 0, open: items, error }
  }
}

/** What an unfinished maintenance run has done and what it has not. */
export function mailboxesToast(run: ItemRun, locale: LocaleCode): ToastInput {
  return {
    title: translate(locale, 'xwhmMail.mailboxMaintenance.maintenanceJobFailed'),
    description: told(locale, [
      translate(locale, 'xwhmMail.bulk.finished', { count: formatNumber(run.done, locale) }),
      withoutResult(locale, run.open.length),
    ], run.error),
    tone: 'bad',
  }
}

export type MaintenanceOp = 'quota-recalc' | 'resync' | 'index'

/** Runs a maintenance job for each part of the mailboxes, the next one after the one before has ended well. */
export function maintainMailboxes(
  operation: MaintenanceOp,
  mailboxes: readonly string[],
  follow: (request: Promise<unknown>) => Promise<unknown>,
  onJob: (waiting: number) => void,
): Promise<ItemRun> {
  let waiting = mailboxes.length
  return counted(mailboxes, sendInBatches(mailboxes, MAILBOXES_PER_JOB, (batch) => {
    waiting -= batch.length
    onJob(waiting)
    return follow(apiPost<{ readonly job: { readonly id: string } }>('/api/server/mail-maintenance/jobs', { operation, mailboxes: batch }))
  }))
}

type CheckState = 'pass' | 'warn' | 'fail' | 'unknown'

export interface QualityCheckOutcome {
  readonly state: CheckState
  readonly cause: string
  readonly fix: string
  readonly detail: string
}

export interface QualityDomainResult {
  readonly domain: string
  readonly mx: QualityCheckOutcome
  readonly spf: QualityCheckOutcome
  readonly dkim: QualityCheckOutcome
  readonly dmarc: QualityCheckOutcome
  readonly ptr: QualityCheckOutcome
  readonly blockLists: QualityCheckOutcome
}

interface QualityCheckReply {
  readonly checkedAt: string
  readonly timedOut: boolean
  readonly results: readonly QualityDomainResult[]
}

/** Checks every given domain and hands on each reply as it comes. */
export function checkDomains(domains: readonly string[], perRequest: number, onReply: (reply: QualityCheckReply) => void): Promise<ItemRun> {
  return counted(domains, sendInBatches(domains, perRequest, async (batch) => {
    onReply(await apiPost<QualityCheckReply>('/api/server/mail-quality/check', { domains: batch }))
  }))
}

export interface ZoneReport<Row> {
  readonly zones: readonly Row[]
  /** How many zones the server has: more than `zones` while the report is being read, or after a failed page. */
  readonly total: number
}

/** Reads a report over every zone, one page after the other, and shows what has come so far. */
export async function readZoneReport<Row>(
  read: (page: number) => Promise<{ readonly zones: readonly Row[]; readonly total?: number }>,
  show: (report: ZoneReport<Row>) => void,
): Promise<void> {
  let report: ZoneReport<Row> = { zones: [], total: 1 }
  for (let page = 1; report.zones.length < report.total; page++) {
    const { zones, total } = await read(page)
    report = { zones: [...report.zones, ...zones], total: total ?? 0 }
    show(report)
    // An empty page adds nothing, so the next one would not end the run either.
    if (zones.length === 0) return
  }
}

/** How many names a message spells out; the table still shows the others as not checked. */
const NAMES_IN_MESSAGE = 10

export function checksToast(run: ItemRun, timedOut: boolean, locale: LocaleCode): ToastInput {
  const checked = translate(locale, 'xwhmMail.mailQuality.checkedResultscountDomainS', { resultsCount: formatNumber(run.done, locale) })
  if (run.error === undefined) {
    return { title: translate(locale, 'xwhmMail.mailQuality.dnsMailQualityCheckCompleted'), description: checked, tone: timedOut ? 'warn' : 'ok' }
  }
  const more = run.open.length - NAMES_IN_MESSAGE
  const domains = run.open.slice(0, NAMES_IN_MESSAGE).join(translate(locale, 'common.listSeparator'))
  return {
    title: translate(locale, 'xwhmMail.mailQuality.qualityCheckFailed'),
    description: [
      checked,
      `${translate(locale, more > 0 ? 'xwhmMail.bulk.notCheckedMore' : 'xwhmMail.bulk.notChecked', { domains, count: formatNumber(more, locale) })}.`,
      extractErrorMessage(run.error, locale).message,
    ].join(' '),
    tone: 'bad',
  }
}

export interface TtlPreviewRow {
  readonly zone: string
  readonly state: string
  readonly changes: number
  readonly revision: string | null
}

export interface TtlPreview {
  readonly ttl: number
  readonly rows: readonly TtlPreviewRow[]
}

/** What the TTL would change in every given zone. It is whole or it fails: a part of a preview cannot be applied. */
export async function previewTtl(ttl: number, zones: readonly string[]): Promise<TtlPreview> {
  const run = await sendInBatches(zones, ZONES_PER_REQUEST, batch =>
    apiPost<{ readonly zones: readonly TtlPreviewRow[] }>('/api/server/dns-tools/ttl/preview', { ttl, zones: batch }))
  if (run.error !== undefined) throw run.error
  return { ttl, rows: run.replies.flatMap(reply => reply.zones) }
}

/** The zones a preview changes: the others already have this TTL or are gone. */
export const changing = (preview: TtlPreview) => preview.rows.filter(row => row.state === 'ready' && row.revision !== null)

export interface TtlRun {
  readonly applied: number
  /** Zones that changed or went away after the preview, which the server left as they are. */
  readonly skipped: number
  readonly open: number
  readonly error?: unknown
}

/** Applies a preview, each zone at the revision the preview read. */
export async function applyTtl(preview: TtlPreview): Promise<TtlRun> {
  const run = await sendInBatches(changing(preview), ZONES_PER_REQUEST, batch =>
    apiPost<{ readonly results: readonly { readonly state: string }[] }>('/api/server/dns-tools/ttl/apply', {
      ttl: preview.ttl,
      zones: batch.map(row => ({ zone: row.zone, expectedZoneRevision: row.revision })),
    }))
  const results = run.replies.flatMap(reply => reply.results)
  return {
    applied: results.filter(result => result.state === 'applied' || result.state === 'unchanged').length,
    skipped: results.filter(result => result.state === 'conflict' || result.state === 'not-found').length,
    open: run.left.length,
    error: run.error,
  }
}

export function ttlToast(run: TtlRun, locale: LocaleCode): ToastInput {
  const { applied, skipped, open, error } = run
  return {
    title: translate(locale, open > 0 ? 'xwhmMail.bulk.stoppedEarly' : 'xwhmMail.dnsZones.ttlUpdated'),
    description: told(locale, [
      translate(locale, 'xwhmMail.bulk.updated', { count: formatNumber(applied, locale) }),
      skipped > 0 && translate(locale, 'xwhmMail.bulk.changedSincePreview', { count: formatNumber(skipped, locale) }),
      withoutResult(locale, open),
    ], error),
    tone: skipped > 0 || open > 0 ? 'warn' : 'ok',
  }
}
