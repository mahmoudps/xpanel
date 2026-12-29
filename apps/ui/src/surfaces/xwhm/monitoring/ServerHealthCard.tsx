import { useNavigate } from 'react-router'
import { Button } from '../../../components/Button.tsx'
import { Card, CardBody, CardHeader } from '../../../components/Card.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { MessageText } from '../../../components/MessageText.tsx'
import { Skeleton } from '../../../components/Skeleton.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { apiGet } from '../../../lib/api-client.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { healthCheckLabel, healthReasonLabel, healthStateBadge } from './i18n.ts'
import { HealthSummary } from './ServerHealthPage.tsx'
import type { ServerHealthReport } from './types.ts'
import './messages.ts'

/** Every health check with its state, from the report the Server health page shows in full. */
export function ServerHealthCard() {
  const { t } = useI18n()
  const navigate = useNavigate()
  const { data, error, stale, reload } = useLiveResource<ServerHealthReport>(
    (signal) => apiGet<ServerHealthReport>('/api/server/server-health', { signal }),
    { topics: ['state', 'job', 'host:services'] },
  )
  return (
    <Card>
      <CardHeader
        title={t('xwhmMonitoring.common.serverHealth')}
        actions={
          <>
            {data && <HealthSummary report={data} stale={stale} />}
            <Button variant="ghost" size="sm" onClick={() => navigate('/whm/monitoring/health')}>
              {t('common.details')}
            </Button>
          </>
        }
      />
      <CardBody>{data ? <HealthChecks report={data} /> : error ? (
        <ErrorState message={error.message} onRetry={() => void reload()} />
      ) : (
        <Skeleton heightClass="h-24" />
      )}
      </CardBody>
    </Card>
  )
}

export function HealthChecks({ report }: { readonly report: Pick<ServerHealthReport, 'checks'> }) {
  const { locale } = useI18n()
  // What needs attention stands first; the sort keeps the order inside each part.
  const checks = [...report.checks].sort((a, b) => Number(a.state === 'ok') - Number(b.state === 'ok'))
  return (
    <ul className="grid list-none grid-cols-2 gap-3 p-0 md:grid-cols-3 xl:grid-cols-6">
      {checks.map((check) => {
        const badge = healthStateBadge(check.state, locale)
        return (
          <li key={check.id} className="min-w-0 space-y-2 rounded-control border border-line bg-subtle p-3">
            <div className="text-[13px] leading-(--ds-lh-13) font-medium text-text">{healthCheckLabel(check.id, locale)}</div>
            <StatusBadge tone={badge.tone} label={badge.label} />
            {check.state !== 'ok' && (
              <div className="text-[13px] leading-(--ds-lh-13) text-muted"><MessageText message={healthReasonLabel(check.reason, locale)} /></div>
            )}
          </li>
        )
      })}
    </ul>
  )
}
