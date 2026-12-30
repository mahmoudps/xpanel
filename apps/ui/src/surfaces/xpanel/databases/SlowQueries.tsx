import { useState, type ReactNode } from 'react'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { Card, CardBody, CardHeader } from '../../../components/Card.tsx'
import { CodeBlock } from '../../../components/CodeBlock.tsx'
import { DataTable, type DataTableColumn } from '../../../components/DataTable.tsx'
import { Dialog } from '../../../components/Dialog.tsx'
import { EmptyState } from '../../../components/EmptyState.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { TableSkeleton } from '../../../components/Skeleton.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { ApiError } from '../../../lib/api-client.ts'
import { formatDateTime, formatDuration, formatNumber } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import './messages.ts'

export interface SlowQuery {
  readonly account: string
  readonly database: string
  /** One form for every run: its values are left out. */
  readonly query: string
  readonly times: number
  readonly totalSeconds: number
  readonly typicalSeconds: number
  readonly worstSeconds: number
  /** Rows of one run. */
  readonly rowsRead: number
  readonly rowsReturned: number
  readonly indexMissing: boolean
  readonly lastAt: string | null
}

export interface SlowQueriesView {
  readonly state: 'read' | 'off' | 'unavailable'
  readonly observedAt: string
  /** From how many seconds on a query is written down. */
  readonly seconds: number | null
  readonly since: string | null
  readonly rows: readonly SlowQuery[]
}

/** The queries that take longest, of one account or of the server, and what would make each faster. */
export function SlowQueries({ read, server = false, off }: {
  readonly read: (signal: AbortSignal) => Promise<SlowQueriesView>
  /** Shows whose query it is. */
  readonly server?: boolean
  /** What the reader can do while nothing is recorded. */
  readonly off?: ReactNode
}) {
  const { t, locale } = useI18n()
  const { data, error, reload } = useLiveResource(read, { everyMs: 60_000 })
  const [open, setOpen] = useState<SlowQuery | null>(null)
  const seconds = (value: number) => t('xpanelDatabases.slow.seconds', { count: formatNumber(value, locale) })
  const columns: readonly DataTableColumn<SlowQuery>[] = [
    {
      id: 'query', header: t('xpanelDatabases.slow.query'), mobileRole: 'primary',
      cell: row => (
        <span className="grid min-w-0 gap-1">
          <code dir="ltr" className="line-clamp-2 justify-self-start font-mono text-[13px] leading-(--ds-lh-13) wrap-anywhere text-text">{row.query}</code>
          <span className="flex flex-wrap items-center gap-x-3 gap-y-1 text-[13px] leading-(--ds-lh-13) text-text-2">
            {server && <Bdi>{row.account}</Bdi>}
            {row.database && <Bdi>{row.database}</Bdi>}
            {row.indexMissing && <StatusBadge tone="warn" label={t('xpanelDatabases.slow.indexMissing')} />}
          </span>
        </span>
      ),
    },
    { id: 'total', header: t('xpanelDatabases.slow.together'), numeric: true, align: 'end', phone: 'opposite', sortValue: row => row.totalSeconds, cell: row => formatDuration(row.totalSeconds, locale) },
    { id: 'times', header: t('xpanelDatabases.slow.times'), numeric: true, align: 'end', phoneLabel: true, phone: 'under', sortValue: row => row.times, cell: row => formatNumber(row.times, locale) },
    { id: 'typical', header: t('xpanelDatabases.slow.typical'), numeric: true, align: 'end', phoneLabel: true, phone: 'under', sortValue: row => row.typicalSeconds, cell: row => seconds(row.typicalSeconds) },
  ]
  return (
    <Card>
      <CardHeader title={t('xpanelDatabases.slow.title')} subtitle={data?.state === 'read' && data.seconds !== null
        ? <>
            {t('xpanelDatabases.slow.longerThan', { count: formatNumber(data.seconds, locale) })}
            {data.since && <> {t('xpanelDatabases.slow.since')} <Bdi className="whitespace-nowrap">{formatDateTime(data.since, locale)}</Bdi></>}
          </>
        : undefined} />
      <CardBody>
        {error && !data ? <ErrorState message={error instanceof ApiError ? error.message : t('states.errorDefaultBody')} onRetry={() => void reload()} />
          : !data ? <TableSkeleton rows={4} columns={4} />
          : data.state === 'off' ? <EmptyState title={t('xpanelDatabases.slow.notRecorded')} description={t(off ? 'xpanelDatabases.slow.notRecordedServer' : 'xpanelDatabases.slow.notRecordedAccount')} action={off} />
          : data.state === 'unavailable' ? <EmptyState title={t('xpanelDatabases.slow.unread')} description={t('xpanelDatabases.slow.unreadWhy')} />
          : <DataTable rows={data.rows} columns={columns} getRowId={row => `${row.account} ${row.database} ${row.query}`} getRowLabel={row => row.query}
              searchable={data.rows.length > 9} pageSize={10} searchMatcher={(row, query) => `${row.account} ${row.database} ${row.query}`.toLowerCase().includes(query)}
              rowActions={[{ id: 'open', action: row => <Button size="sm" variant="secondary" onClick={() => setOpen(row)}>{t('xpanelDatabases.slow.open')}</Button> }]}
              emptyTitle={t('xpanelDatabases.slow.none')} emptyDescription={t('xpanelDatabases.slow.noneWhy')} />}
      </CardBody>
      <Dialog open={open !== null} onOpenChange={next => { if (!next) setOpen(null) }} title={t('xpanelDatabases.slow.one')}
        footer={<Button variant="secondary" onClick={() => setOpen(null)}>{t('common.close')}</Button>}>
        {open && (
          <div className="space-y-6">
            <p className="text-[14px] leading-(--ds-lh-14) text-text">
              {t('xpanelDatabases.slow.reads', { read: formatNumber(open.rowsRead, locale), sent: formatNumber(open.rowsReturned, locale) })} {t(open.indexMissing ? 'xpanelDatabases.slow.addIndex' : 'xpanelDatabases.slow.askLess')}
            </p>
            <CodeBlock wrap title={t('xpanelDatabases.slow.query')} code={open.query} />
            <dl className="grid grid-cols-2 gap-4 text-[14px] leading-(--ds-lh-14) @min-[34rem]:grid-cols-3">
              {([
                server && [t('xpanelDatabases.slow.account'), <Bdi key="a">{open.account}</Bdi>],
                [t('xpanelDatabases.slow.database'), <Bdi key="d">{open.database || '—'}</Bdi>],
                [t('xpanelDatabases.slow.times'), formatNumber(open.times, locale)],
                [t('xpanelDatabases.slow.typical'), seconds(open.typicalSeconds)],
                [t('xpanelDatabases.slow.worst'), seconds(open.worstSeconds)],
                open.lastAt && [t('xpanelDatabases.slow.last'), <Bdi key="l">{formatDateTime(open.lastAt, locale)}</Bdi>],
              ] satisfies readonly (false | null | '' | readonly [string, ReactNode])[]).filter(fact => !!fact).map(([name, value]) => (
                <div key={name} className="grid min-w-0 gap-1">
                  <dt className="text-[13px] leading-(--ds-lh-13) text-text-2">{name}</dt>
                  <dd className="min-w-0 break-words tabular-nums text-text">{value}</dd>
                </div>
              ))}
            </dl>
          </div>
        )}
      </Dialog>
    </Card>
  )
}
