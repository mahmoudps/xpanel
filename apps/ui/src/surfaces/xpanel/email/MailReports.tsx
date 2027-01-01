import { Inbox } from 'lucide-react'
import { useState } from 'react'
import { Button } from '../../../components/Button.tsx'
import { Card, CardBody, CardHeader } from '../../../components/Card.tsx'
import { DataTable, type DataTableColumn } from '../../../components/DataTable.tsx'
import { EmptyState } from '../../../components/EmptyState.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { Select } from '../../../components/Select.tsx'
import { TableSkeleton } from '../../../components/Skeleton.tsx'
import { StatStrip } from '../../../components/StatStrip.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { apiGet, apiPost } from '../../../lib/api-client.ts'
import { formatDateTime, formatNumber, formatPercent } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { MAIL_DOMAINS, type MailDomainsView } from './MailProtection.tsx'
import { getErrorDetail, LtrCode } from './shared.tsx'
import './messages.ts'

/** Why a connection failed, as RFC 8460 names it. */
const REASONS = new Set([
  'starttls-not-supported', 'certificate-host-mismatch', 'certificate-expired', 'certificate-not-trusted', 'validation-failure',
  'sts-policy-fetch-error', 'sts-policy-invalid', 'sts-webpki-invalid',
])

interface Source {
  readonly address: string | null
  readonly name: string | null
  readonly here: boolean
  readonly messages: number
  readonly passed: number
  readonly failed: number
  readonly held: number
  readonly refused: number
}

interface Reports {
  readonly readAt: string | null
  readonly unreadable: number
  readonly messages: number
  readonly passed: number
  readonly failed: number
  readonly held: number
  readonly refused: number
  readonly senders: number
  readonly sources: readonly Source[]
  readonly perDay: readonly { readonly day: string; readonly passed: number; readonly failed: number }[]
  readonly reporters: readonly string[]
  readonly tls: {
    readonly encrypted: number
    readonly failed: number
    readonly reasons: readonly { readonly reason: string; readonly sessions: number }[]
  }
}

const PERIODS = [7, 30, 90] as const

/** Who sends in the name of a domain, as other mail servers saw it. */
export function MailReports({ onSettings }: { readonly onSettings: () => void }) {
  const { locale, t } = useI18n()
  const { pushToast } = useToast()
  const [chosen, setChosen] = useState<string | null>(null)
  const [days, setDays] = useState('30')
  const [reading, setReading] = useState(false)
  const settings = useLiveResource(signal => apiGet<MailDomainsView>(MAIL_DOMAINS, { signal }))
  const reporting = settings.data?.domains.filter(row => row.reports) ?? []
  const domain = reporting.find(row => row.domain === chosen)?.domain ?? reporting[0]?.domain ?? null
  const reports = useLiveResource(
    signal => domain ? apiPost<Reports>(`${MAIL_DOMAINS}/reports`, { domain, days: Number(days), read: false }, { signal }) : Promise.resolve(null),
    { deps: [domain, days] },
  )

  if (settings.loading) return <TableSkeleton rows={4} columns={4} />
  if (settings.error) return <ErrorState message={settings.error.message} onRetry={settings.reload} />
  if (!domain) {
    return (
      <EmptyState
        icon={<Inbox className="size-6" aria-hidden="true" />}
        title={t('xpanelEmail.mailReports.offTitle')}
        description={t('xpanelEmail.mailReports.offNote')}
        action={<Button variant="primary" onClick={onSettings}>{t('xpanelEmail.mailReports.openSettings')}</Button>}
      />
    )
  }

  const readNow = async () => {
    setReading(true)
    try {
      await apiPost(`${MAIL_DOMAINS}/reports`, { domain, days: Number(days), read: true })
      await reports.reload()
      pushToast({ tone: 'ok', title: t('xpanelEmail.mailReports.readDone') })
    } catch (err) {
      pushToast({ tone: 'bad', title: getErrorDetail(err, t('states.errorDefaultBody')).message })
    } finally {
      setReading(false)
    }
  }
  const data = reports.data
  const number = (value: number) => formatNumber(value, locale)
  const columns: DataTableColumn<Source>[] = [
    {
      id: 'sender', header: t('xpanelEmail.mailReports.sender'), mobileRole: 'primary', sortValue: row => row.name ?? row.address ?? '',
      cell: row => row.address ? (
        <div className="space-y-1 wrap-anywhere">
          <LtrCode className="block font-medium">{row.name ?? row.address}</LtrCode>
          {row.name && <LtrCode className="block text-[12px] leading-(--ds-lh-12) text-muted">{row.address}</LtrCode>}
          {row.here && <StatusBadge tone="info" label={t('xpanelEmail.mailReports.thisServer')} />}
        </div>
      ) : t('xpanelEmail.mailReports.otherSenders'),
    },
    {
      id: 'messages', header: t('xpanelEmail.mailReports.messages'), mobileRole: 'metric', numeric: true, sortValue: row => row.messages,
      cell: row => <span className="tabular-nums">{number(row.messages)}</span>,
    },
    {
      id: 'passed', header: t('xpanelEmail.mailReports.proven'), numeric: true, sortValue: row => row.passed,
      cell: row => <span className="tabular-nums">{number(row.passed)}</span>,
    },
    {
      id: 'failed', header: t('xpanelEmail.mailReports.notProven'), numeric: true, sortValue: row => row.failed,
      cell: row => <span className={`tabular-nums ${row.failed ? 'text-bad font-semibold' : ''}`.trim()}>{number(row.failed)}</span>,
    },
    {
      id: 'stopped', header: t('xpanelEmail.mailReports.stopped'), numeric: true, sortValue: row => row.held + row.refused,
      cell: row => <span className="tabular-nums">{number(row.held + row.refused)}</span>,
    },
  ]
  return (
    <div className="space-y-6">
      <div className="flex flex-wrap items-center gap-3">
        {reporting.length > 1 && (
          <div className="w-full sm:w-64">
            <Select ariaLabel={t('xpanelEmail.common.domain')} value={domain} onValueChange={setChosen}
              options={reporting.map(row => ({ value: row.domain, label: row.domain }))} />
          </div>
        )}
        <div className="w-full sm:w-44">
          <Select ariaLabel={t('xpanelEmail.mailReports.period')} value={days} onValueChange={setDays}
            options={PERIODS.map(count => ({ value: String(count), label: t('xpanelEmail.mailReports.lastDays', { count }) }))} />
        </div>
        <Button loading={reading} onClick={() => void readNow()}>{t('xpanelEmail.mailReports.readNow')}</Button>
        {data && (
          <span className="text-[13px] leading-(--ds-lh-13) text-muted">
            {data.readAt
              ? <>{t('xpanelEmail.mailReports.lastRead')} <LtrCode>{formatDateTime(data.readAt, locale)}</LtrCode></>
              : t('xpanelEmail.mailReports.neverRead')}
          </span>
        )}
      </div>
      {reports.loading ? <TableSkeleton rows={4} columns={5} /> : reports.error ? (
        <ErrorState message={reports.error.message} onRetry={reports.reload} />
      ) : data && (
        <>
          <StatStrip items={[
            { id: 'messages', label: t('xpanelEmail.mailReports.messages'), value: number(data.messages), sparkline: data.perDay.map(day => day.passed + day.failed) },
            { id: 'proven', label: t('xpanelEmail.mailReports.proven'), value: data.messages ? formatPercent((data.passed / data.messages) * 100, locale) : '—', helper: t('xpanelEmail.mailReports.provenNote') },
            { id: 'failed', label: t('xpanelEmail.mailReports.notProven'), value: number(data.failed), helper: t('xpanelEmail.mailReports.notProvenNote') },
            { id: 'senders', label: t('xpanelEmail.mailReports.senders'), value: number(data.senders) },
          ]} />
          <DataTable
            rows={data.sources}
            columns={columns}
            getRowId={row => row.address ?? 'others'}
            searchable={data.sources.length > 10}
            scrollRegionLabel={t('xpanelEmail.mailReports.senders')}
            emptyTitle={t('xpanelEmail.mailReports.noneTitle')}
            emptyDescription={t('xpanelEmail.mailReports.noneNote')}
          />
          {(data.tls.encrypted > 0 || data.tls.failed > 0) && (
            <Card>
              <CardHeader title={t('xpanelEmail.mailReports.connections')} subtitle={t('xpanelEmail.mailReports.connectionsNote')} />
              <CardBody>
                <dl className="grid grid-cols-2 gap-x-6 gap-y-4 sm:grid-cols-3">
                  <div>
                    <dt className="text-[13px] leading-(--ds-lh-13) text-muted">{t('xpanelEmail.mailReports.encrypted')}</dt>
                    <dd className="mt-2 font-semibold tabular-nums">{number(data.tls.encrypted)}</dd>
                  </div>
                  <div>
                    <dt className="text-[13px] leading-(--ds-lh-13) text-muted">{t('common.failed')}</dt>
                    <dd className="mt-2 font-semibold tabular-nums">{number(data.tls.failed)}</dd>
                  </div>
                  {data.tls.reasons.map(({ reason, sessions }) => (
                    <div key={reason} className="min-w-0">
                      <dt className="text-[13px] leading-(--ds-lh-13) text-muted wrap-anywhere">{REASONS.has(reason) ? t(`xpanelEmail.mailReports.reason.${reason}`) : <LtrCode>{reason}</LtrCode>}</dt>
                      <dd className="mt-2 tabular-nums">{number(sessions)}</dd>
                    </div>
                  ))}
                </dl>
              </CardBody>
            </Card>
          )}
          <p className="text-[13px] leading-(--ds-lh-13) text-muted">
            {t('xpanelEmail.mailReports.trustNote')}
            {data.reporters.length > 0 && <> {t('xpanelEmail.mailReports.reporters')} <LtrCode>{data.reporters.join(', ')}</LtrCode>.</>}
            {data.unreadable > 0 && <> {t('xpanelEmail.mailReports.unreadable', { count: data.unreadable })}</>}
          </p>
        </>
      )}
    </div>
  )
}
