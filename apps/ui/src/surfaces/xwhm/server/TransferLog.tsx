import { Download } from 'lucide-react'
import { useId, useMemo, useRef, useState, type ReactNode } from 'react'
import {
  Bdi, Button, DataTable, DateCell, Drawer, SearchField, Select, Skeleton, StatusBadge, useToast,
  type DataTableColumn, type StatusTone,
} from '../../../components/index.ts'
import { JobLine, JobProgress } from '../../../components/ProgressMeter.tsx'
import { apiGet } from '../../../lib/api-client.ts'
import { formatDateTime, formatDuration } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { useJob, type JobView } from '../../../lib/jobs.ts'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { stateLabel } from '../../../lib/state-labels.ts'
import type { MoveRecord } from './move-server.ts'
import { extractErrorInfo } from './shared.tsx'
import { LOG_RESULTS, downloadLog, filterLog, logRows, resultKey, type LogResult, type LogRow } from './transfer-log.ts'
import { downloadReport, notArrived, type AccountReport } from './transfer-report.ts'
import './messages.ts'

const TONES: Readonly<Record<LogResult, StatusTone>> = { moving: 'info', moved: 'ok', incomplete: 'warn', fetched: 'info', failed: 'bad' }

/** What an account that moves does now: the job at work, or the turn it waits for. */
export function MovingLine({ record, jobs, label }: { readonly record: MoveRecord; readonly jobs: readonly JobView[]; readonly label: string }) {
  const { t, locale } = useI18n()
  const job = jobs.find(({ id }) => id === record.jobIds?.at(-1))
  if (job) return <div className="w-full"><JobLine job={job} label={label} /></div>
  return (
    <span className="text-[13px] leading-(--ds-lh-13) text-text-2">
      {record.state === 'queued' ? t('xwhmServer.moveServer.waitsTurn') : stateLabel(locale, record.state)}
    </span>
  )
}

function Fact({ label, children }: { readonly label: string; readonly children: ReactNode }) {
  return (
    <div className="grid min-w-0 content-start gap-2">
      <dt className="text-[13px] leading-(--ds-lh-13) text-muted">{label}</dt>
      <dd className="font-medium tabular-nums wrap-anywhere">{children}</dd>
    </div>
  )
}

/** One job of the account: when it ran, its steps and its log. */
function Attempt({ id }: { readonly id: string }) {
  const { t } = useI18n()
  const { data: job, error } = useJob(id)
  if (job) return <JobProgress job={job} dated />
  return error ? <p className="text-text-2">{t('xwhmServer.transferLog.jobGone')}</p> : <Skeleton heightClass="h-32" />
}

/** What the report says did not arrive. */
function Missing({ id }: { readonly id: string }) {
  const { t, locale } = useI18n()
  const { data, error } = useLiveResource(
    signal => apiGet<{ imports: readonly AccountReport[] }>(`/api/transfers/cpanel-imports/report?id=${id}`, { signal }),
    { deps: [id] },
  )
  if (error && !data) return <p role="alert" className="text-warn">{t('xwhmServer.transferLog.reportFailed')}</p>
  const lines = data?.imports[0] ? notArrived(locale, data.imports[0]) : []
  return lines.length > 0 && (
    <section className="grid gap-2">
      <h3 className="font-semibold">{t('xwhmServer.transferLog.notArrived')}</h3>
      <ul className="grid list-disc gap-2 ps-6 text-[14px] leading-(--ds-lh-14)">
        {lines.map(line => <li key={line} className="wrap-anywhere"><bdi>{line}</bdi></li>)}
      </ul>
    </section>
  )
}

function LogEntry({ row }: { readonly row: LogRow }) {
  const { t, locale } = useI18n()
  const { record, user, domain, source, at, result } = row
  const jobs = [...record.jobIds ?? []].reverse()
  return (
    <div className="@container grid gap-6">
      <dl className="grid grid-cols-2 gap-4 @min-[32rem]:grid-cols-3">
        <Fact label={t('xwhmServer.transferLog.result')}><StatusBadge tone={TONES[result]} label={t(resultKey(result))} /></Fact>
        <Fact label={t('xwhmServer.transferLog.started')}><Bdi>{formatDateTime(at, locale)}</Bdi></Fact>
        {typeof record.seconds === 'number' && <Fact label={t('xwhmServer.transferLog.duration')}>{formatDuration(record.seconds, locale)}</Fact>}
        <Fact label={t('xwhmServer.transferLog.source')}><Bdi>{source}</Bdi></Fact>
        {domain && <Fact label={t('xwhmServer.transferLog.domain')}><Bdi>{domain}</Bdi></Fact>}
        {record.ssh && record.ssh.cpanelUser !== user && <Fact label={t('xwhmServer.transferLog.nameThere')}><Bdi className="font-mono">{record.ssh.cpanelUser}</Bdi></Fact>}
      </dl>
      {record.error && <p className="text-bad wrap-anywhere"><bdi>{record.error}</bdi></p>}
      {result === 'incomplete' && <Missing id={record.id} />}
      <section className="grid gap-4">
        <h3 className="font-semibold">{t('xwhmServer.transferLog.steps')}</h3>
        {jobs.map(id => <Attempt key={id} id={id} />)}
        {jobs.length === 0 && <p className="text-text-2">{t('xwhmServer.transferLog.noSteps')}</p>}
      </section>
    </div>
  )
}

/** Every account that was moved here from another server, readable without a source. */
export function TransferLog({ records, jobs }: { readonly records: readonly MoveRecord[]; readonly jobs: readonly JobView[] }) {
  const { t, locale } = useI18n()
  const { pushToast } = useToast()
  const [query, setQuery] = useState('')
  const [source, setSource] = useState('')
  const [result, setResult] = useState<LogResult | ''>('')
  const [openId, setOpenId] = useState<string | null>(null)
  const [collecting, setCollecting] = useState(false)
  const search = useRef<HTMLInputElement>(null)
  const listId = useId()
  const rows = useMemo(() => logRows(records), [records])
  const shown = useMemo(() => filterLog(rows, query, source, result), [rows, query, source, result])
  const sources = useMemo(() => [...new Set(rows.map(row => row.source))].sort(), [rows])
  const opened = rows.find(row => row.record.id === openId)

  const clear = () => {
    setQuery('')
    setSource('')
    setResult('')
    search.current?.focus()
  }

  const save = async (download: () => Promise<void>, failed: string) => {
    try {
      await download()
    } catch (err) {
      pushToast({ tone: 'bad', title: t(failed), description: extractErrorInfo(err, locale).message })
    }
  }

  const columns: DataTableColumn<LogRow>[] = [
    {
      id: 'account',
      header: t('xwhmServer.common.account'),
      cell: ({ user, domain }) => (
        <div className="grid min-w-0 gap-1">
          <Bdi className="font-mono wrap-anywhere">{user}</Bdi>
          {domain && <Bdi className="text-[13px] leading-(--ds-lh-13) font-normal text-text-2 wrap-anywhere">{domain}</Bdi>}
        </div>
      ),
      sortValue: row => row.user,
      mobileRole: 'primary',
      className: 'sm:min-w-52',
    },
    {
      id: 'source',
      header: t('xwhmServer.transferLog.source'),
      cell: row => <Bdi className="wrap-anywhere">{row.source}</Bdi>,
      sortValue: row => row.source,
      className: 'sm:min-w-40',
      phone: 'under',
    },
    {
      id: 'started',
      header: t('xwhmServer.transferLog.started'),
      cell: row => <DateCell>{formatDateTime(row.at, locale)}</DateCell>,
      sortValue: row => row.at,
      phone: 'under',
    },
    {
      id: 'duration',
      header: t('xwhmServer.transferLog.duration'),
      cell: ({ record }) => typeof record.seconds === 'number' && formatDuration(record.seconds, locale),
      sortValue: row => row.record.seconds ?? -1,
      numeric: true,
      phone: 'opposite',
    },
    {
      id: 'result',
      header: t('xwhmServer.transferLog.result'),
      cell: ({ record, user, domain, result: outcome }) => (
        <div className="grid min-w-0 justify-items-start gap-2">
          <StatusBadge tone={TONES[outcome]} label={t(resultKey(outcome))} />
          {outcome === 'moving' && <MovingLine record={record} jobs={jobs} label={domain ?? user} />}
          {outcome === 'failed' && record.error && <p className="text-[13px] leading-(--ds-lh-13) text-bad wrap-anywhere"><bdi>{record.error}</bdi></p>}
        </div>
      ),
      sortValue: row => LOG_RESULTS.indexOf(row.result),
      phone: 'under',
      className: 'sm:min-w-44',
    },
  ]

  return (
    <div id={listId}>
      <DataTable
        rows={shown}
        columns={columns}
        getRowId={row => row.record.id}
        getRowLabel={row => row.domain ?? row.user}
        scrollRegionLabel={t('xwhmServer.transferLog.title')}
        // The download takes what the search leaves too, so the search is this list's own.
        searchable={false}
        toolbarExtra={rows.length > 0 && <>
          <div className="flex w-full sm:w-80">
            <SearchField
              ref={search}
              value={query}
              onChange={setQuery}
              onClear={() => { setQuery(''); search.current?.focus() }}
              placeholder={t('xwhmServer.transferLog.search')}
              controls={listId}
            />
          </div>
          {sources.length > 1 && (
            <Select
              ariaLabel={t('xwhmServer.transferLog.source')}
              value={source}
              onValueChange={setSource}
              options={[{ value: '', label: t('xwhmServer.transferLog.everySource') }, ...sources.map(name => ({ value: name, label: name }))]}
            />
          )}
          <Select
            ariaLabel={t('xwhmServer.transferLog.result')}
            value={result}
            onValueChange={value => setResult(value as LogResult | '')}
            options={[
              { value: '', label: t('xwhmServer.transferLog.everyResult') },
              ...LOG_RESULTS.filter(id => id === result || rows.some(row => row.result === id)).map(id => ({ value: id, label: t(resultKey(id)) })),
            ]}
          />
          <Button
            leadingIcon={<Download className="size-4" />}
            loading={collecting}
            disabled={collecting || shown.length === 0}
            onClick={() => {
              setCollecting(true)
              void save(() => downloadLog(locale, shown), 'xwhmServer.transferLog.downloadFailed').finally(() => setCollecting(false))
            }}
          >
            {t('xwhmServer.transferLog.download')}
          </Button>
        </>}
        rowActions={[{
          id: 'open',
          action: row => (
            <Button size="sm" aria-label={`${t('xwhmServer.transferLog.open')} — ${row.domain ?? row.user}`} onClick={() => setOpenId(row.record.id)}>
              {t('xwhmServer.transferLog.open')}
            </Button>
          ),
        }]}
        emptyTitle={t(rows.length ? 'xwhmServer.transferLog.noMatch' : 'xwhmServer.transferLog.empty')}
        emptyDescription={rows.length ? undefined : t('xwhmServer.transferLog.emptyBody')}
        emptyAction={rows.length > 0 && <Button onClick={clear}>{t('common.clearAll')}</Button>}
      />
      <Drawer
        open={opened !== undefined}
        onOpenChange={open => { if (!open) setOpenId(null) }}
        title={opened?.user ?? ''}
        footer={<>
          {opened && ['moved', 'incomplete', 'failed'].includes(opened.result) && (
            <Button
              leadingIcon={<Download className="size-4" />}
              onClick={() => void save(() => downloadReport(locale, opened.record.id), 'xwhmServer.transferReport.downloadFailed')}
            >
              {t('xwhmServer.transferReport.download')}
            </Button>
          )}
          <Button variant="primary" onClick={() => setOpenId(null)}>{t('common.close')}</Button>
        </>}
      >
        {opened && <LogEntry row={opened} />}
      </Drawer>
    </div>
  )
}
