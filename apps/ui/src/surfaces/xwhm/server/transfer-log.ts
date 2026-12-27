import { apiGet } from '../../../lib/api-client.ts'
import { downloadTextFile } from '../../../lib/download.ts'
import { formatDateTime, formatDuration, isolate } from '../../../lib/formatters.ts'
import { translate } from '../../../lib/i18n.tsx'
import type { JobLog } from '../../../lib/jobs.ts'
import type { LocaleCode } from '../../../lib/types.ts'
import { isMoving, nameMatches, sourceName, type MoveRecord } from './move-server.ts'
import './messages.ts'

export type LogResult = 'moving' | 'moved' | 'incomplete' | 'fetched' | 'failed'

/** The results in the order a reader looks for them. */
export const LOG_RESULTS: readonly LogResult[] = ['moving', 'failed', 'incomplete', 'moved', 'fetched']

/** The words of a result: the ones the accounts table has for the same state. */
export const resultKey = (result: LogResult) =>
  result === 'incomplete' ? 'xwhmServer.transferLog.incomplete' : `xwhmServer.moveServer.states.${result}`

/** The move of one account, as the log shows it. */
export interface LogRow {
  readonly record: MoveRecord
  readonly user: string
  readonly domain: string | null
  readonly source: string
  readonly at: string
  readonly result: LogResult
}

function resultOf(rec: MoveRecord): LogResult {
  if (isMoving(rec)) return 'moving'
  if (rec.state === 'failed') return 'failed'
  if (rec.state === 'review') return 'fetched'
  return rec.result?.notArrived ? 'incomplete' : 'moved'
}

/** Every account that came from a server over SSH, whatever server it was, the last one first. */
export function logRows(records: readonly MoveRecord[]): readonly LogRow[] {
  return records
    .flatMap(rec => rec.ssh ? [{
      record: rec,
      user: rec.targetUsername || rec.ssh.cpanelUser,
      domain: rec.domain ?? null,
      source: sourceName(rec.ssh),
      at: rec.startedAt ?? rec.createdAt,
      result: resultOf(rec),
    }] : [])
    .sort((a, b) => b.at.localeCompare(a.at))
}

export function filterLog(rows: readonly LogRow[], query: string, source: string, result: LogResult | ''): readonly LogRow[] {
  return rows.filter(row =>
    (!source || row.source === source) && (!result || row.result === result)
    && [row.user, row.record.ssh?.cpanelUser, row.domain].some(name => nameMatches(name, query)))
}

/** A line a job's log has for a step that ended, such as `[2026-12-27T10:00:00Z] check-archive: done`. */
const STEP_LINE = /^(\[[^\]]+\] )?([a-z][a-z-]*): (done|failed|skipped)$/gm

/** The log with its steps named as the page names them. */
const readable = (locale: LocaleCode, log: string) =>
  log.replace(STEP_LINE, (whole, when: string | undefined, id: string, state: string) => {
    const key = `progress.phase.${id}`
    const name = translate(locale, key)
    return name === key ? whole : `${when ?? ''}${name}: ${translate(locale, `progress.step.${state}`)}`
  })

/** The rows as text, each with the steps its jobs wrote. A job without a log is one that is no longer kept. */
export function logText(locale: LocaleCode, rows: readonly LogRow[], logs: ReadonlyMap<string, string>, server: string, now: Date): string {
  const text = (key: string, params?: Record<string, string | number>) => translate(locale, `xwhmServer.transferLog.${key}`, params)
  const line = (label: string, value: string) => `${label}: ${value}`
  const block = ({ record, user, domain, source, at, result }: LogRow) => {
    const jobs = record.jobIds ?? []
    return [
      '='.repeat(72),
      isolate(domain ? `${user} (${domain})` : user, locale),
      line(text('source'), isolate(source, locale)),
      line(text('started'), formatDateTime(at, locale)),
      ...(typeof record.seconds === 'number' ? [line(text('duration'), formatDuration(record.seconds, locale))] : []),
      line(text('result'), translate(locale, resultKey(result))),
      ...(record.error ? [line(text('reason'), record.error)] : []),
      ...jobs.flatMap((id, index) => [
        '',
        `--- ${text('job', { number: index + 1, count: jobs.length })}`,
        readable(locale, logs.get(id)?.trimEnd() ?? '') || text('jobGone'),
      ]),
      ...(jobs.length ? [] : ['', text('noSteps')]),
    ].join('\n')
  }
  return `${[
    [text('title'), line(text('made'), formatDateTime(now, locale)), line(text('server'), isolate(server, locale)), text('accounts', { count: rows.length })].join('\n'),
    ...rows.map(block),
  ].join('\n\n')}\n`
}

/** How many logs are read at once: a move of hundreds of accounts has a thousand of them. */
const READERS = 6

/** Downloads the rows with the log of each of their jobs. One that cannot be read does not hold back the others. */
export async function downloadLog(locale: LocaleCode, rows: readonly LogRow[]): Promise<void> {
  const logs = new Map<string, string>()
  const waiting = rows.flatMap(row => row.record.jobIds ?? [])
  const read = async () => {
    for (let id = waiting.shift(); id; id = waiting.shift()) {
      const log = await apiGet<JobLog>(`/api/jobs/${encodeURIComponent(id)}/log`).catch(() => null)
      if (log?.text) logs.set(id, log.text)
    }
  }
  await Promise.all(Array.from({ length: READERS }, read))
  downloadTextFile(logText(locale, rows, logs, window.location.hostname, new Date()), 'transfer-log.txt')
}
