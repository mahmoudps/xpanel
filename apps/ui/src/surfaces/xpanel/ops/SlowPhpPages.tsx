import { useState } from 'react'
import { Card, CardBody, CardHeader, DataTable, DateCell, ErrorState, Field, Select, StatusBadge, useToast } from '../../../components/index.ts'
import { TableSkeleton } from '../../../components/Skeleton.tsx'
import { apiGet, apiPost } from '../../../lib/api-client.ts'
import { formatDateTime, formatNumber } from '../../../lib/formatters.ts'
import { translate, useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { formatApiError, TechnicalCode } from './shared.tsx'
import './messages.ts'

interface SlowLogView {
  readonly seconds: number | null
  readonly pages: readonly {
    readonly at: string | null
    readonly script: string
    readonly method: string
    readonly path: string
    readonly seconds: number
    readonly stopped: boolean
  }[]
}

const ROUTE = '/api/account/php/slow-log'
const LIMITS = [2, 5, 10, 30, 60]

/** The pages of one site that ran past its limit, from the log of the account's own PHP. */
export function SlowPhpPages({ domainId }: { readonly domainId: string }) {
  const { locale, t } = useI18n()
  const { pushToast } = useToast()
  const [saving, setSaving] = useState(false)
  const c = (key: string, values?: Record<string, string>) => translate(locale, `xpanelOps.slowLog.${key}`, values)
  const { data, error, reload } = useLiveResource(
    signal => apiGet<SlowLogView>(`${ROUTE}?domainId=${encodeURIComponent(domainId)}`, { signal }),
    { deps: [domainId] },
  )
  const saved = data?.seconds ?? null
  const limits = saved === null || LIMITS.includes(saved) ? LIMITS : [...LIMITS, saved].sort((a, b) => a - b)

  const save = async (value: string) => {
    setSaving(true)
    try {
      await apiPost(ROUTE, { domainId, seconds: value === 'off' ? null : Number(value) })
      pushToast({ tone: 'ok', title: c('saved') })
    } catch (err) {
      pushToast({ tone: 'bad', title: formatApiError(err, t('states.errorDefaultBody')).message })
    } finally {
      setSaving(false)
      void reload()
    }
  }

  return (
    <Card>
      <CardHeader title={c('title')} subtitle={c('subtitle')} />
      <CardBody className="space-y-4">
        {error ? (
          <ErrorState message={formatApiError(error, t('states.errorDefaultBody')).message} onRetry={() => void reload()} />
        ) : !data ? (
          <TableSkeleton rows={3} columns={4} />
        ) : (
          <>
            <Field label={c('limit')} hint={c('limitHint')} className="max-w-sm">
              {({ id, describedBy }) => (
                <Select
                  id={id}
                  aria-describedby={describedBy}
                  value={saved === null ? 'off' : String(saved)}
                  disabled={saving}
                  onValueChange={value => void save(value)}
                  options={[
                    { value: 'off', label: c('off') },
                    ...limits.map(n => ({ value: String(n), label: c('seconds', { count: String(n) }) })),
                  ]}
                />
              )}
            </Field>
            <DataTable
              rows={data.pages.map((page, at) => ({ ...page, id: String(at) }))}
              getRowId={r => r.id}
              getRowLabel={r => r.script}
              searchable={data.pages.length > 9}
              emptyTitle={saved === null ? c('isOff') : c('none')}
              columns={[
                {
                  id: 'script',
                  header: c('script'),
                  mobileRole: 'primary',
                  sortValue: r => r.script,
                  cell: r => (
                    <div className="flex flex-wrap items-center gap-2">
                      <TechnicalCode>{r.script}</TechnicalCode>
                      {r.stopped && <StatusBadge tone="bad" label={c('stopped')} />}
                    </div>
                  ),
                },
                { id: 'request', header: c('request'), mobileRole: 'secondary', cell: r => <TechnicalCode>{`${r.method} ${r.path}`}</TechnicalCode> },
                { id: 'at', header: c('time'), sortValue: r => r.at ?? '', cell: r => r.at ? <DateCell>{formatDateTime(r.at, locale)}</DateCell> : '—' },
                {
                  id: 'ran',
                  header: c('ran'),
                  numeric: true,
                  mobileRole: 'metric',
                  sortValue: r => r.seconds,
                  cell: r => formatNumber(r.seconds, locale, { maximumFractionDigits: 1 }),
                },
              ]}
            />
          </>
        )}
      </CardBody>
    </Card>
  )
}
