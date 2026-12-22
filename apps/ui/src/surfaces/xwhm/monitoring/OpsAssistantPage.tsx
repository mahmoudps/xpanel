import { RefreshCw } from 'lucide-react'
import type { ReactNode } from 'react'
import { Bdi } from '../../../components/Bdi.tsx'
import { Card, CardHeader } from '../../../components/Card.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { PageHeader } from '../../../components/PageHeader.tsx'
import { Skeleton } from '../../../components/Skeleton.tsx'
import { StatusBadge, type StatusTone } from '../../../components/StatusBadge.tsx'
import { apiGet } from '../../../lib/api-client.ts'
import { formatDateTime } from '../../../lib/formatters.ts'
import { translate, useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { OpsWorkspace } from './OpsWorkspace.tsx'
import { reportPath, type Operations } from './ops-actions.ts'
import { OPS_ASSISTANT_TITLE } from './ops-assistant-route.ts'
import './messages.ts'

const surfaces = ['xpanel', 'xwhm', 'xmail'] as const
type Surface = typeof surfaces[number]
type Check = Surface | 'disk' | 'memory' | 'api' | 'agent' | 'backup'
type Reason = 'ok' | 'down' | 'stale' | 'expired' | 'expiring' | 'untrusted' | 'high' | 'unknown'
type Time = number | null
type Summary = Record<Surface, { https: boolean | null; observedAt: Time; expiresAt: Time }> & {
  measuredAt: number
  resourcesAt: Time
  diskPercent: number | null
  memoryPercent: number | null
  apiResponding: boolean | null
  agentListening: boolean | null
  backupAt: Time
}
interface Report extends Operations {
  summary: Summary
  checks: Record<Check, Reason>
  overall: 'critical' | 'attention' | 'incomplete' | 'ok'
  explanation: string | null
}

function Measurements({ report }: { report: Report }) {
  const { locale, t } = useI18n()
  const s = report.summary
  const unknown = t('states.unavailable')
  const time = (at: Time) => at ? <Bdi>{formatDateTime(new Date(at * 1000), locale)}</Bdi> : unknown
  const percent = (value: number | null) => value == null ? unknown : <Bdi>{value}%</Bdi>
  const state = (value: boolean | null, yes: string, no: string) => value == null ? unknown : value ? yes : no
  const reasons: Record<Reason, [StatusTone, string]> = {
    ok: ['ok', translate(locale, 'xwhmMonitoring.opsAssistant.withinLimits')],
    unknown: ['neutral', translate(locale, 'xwhmMonitoring.opsAssistant.missingEvidence')],
    down: ['bad', translate(locale, 'common.unavailable')],
    stale: ['warn', translate(locale, 'xwhmMonitoring.opsAssistant.outDate')],
    expired: ['bad', translate(locale, 'xwhmMonitoring.opsAssistant.expired')],
    expiring: ['warn', translate(locale, 'xwhmMonitoring.opsAssistant.expiresWithin14Days')],
    untrusted: ['warn', translate(locale, 'xwhmMonitoring.opsAssistant.certificateNotTrusted')],
    high: ['warn', translate(locale, 'xwhmMonitoring.opsAssistant.least90')],
  }
  function item(id: Check, label: string, value: ReactNode, observed: Time, step: string) {
    const reason = report.checks[id]
    const [tone, verdict] = reasons[reason] ?? reasons.unknown
    const resource = id === 'disk' || id === 'memory'
    const span = id === 'api' || id === 'agent' ? 'xl:col-span-3' : 'xl:col-span-2'
    return <div key={id} className={`min-w-0 space-y-2 wrap-anywhere ${resource ? '' : 'col-span-2 sm:col-span-1'} ${span}`}>
      <dt className="font-medium text-text">{label}</dt>
      <dd className="space-y-2 text-sm text-text-2">
        <div className={resource ? 'text-xl font-semibold tabular-nums text-text' : undefined}>{value}</div>
        {observed !== s.measuredAt && <div>{translate(locale, 'xwhmMonitoring.common.measured')} {time(observed)}</div>}
        <StatusBadge tone={tone} label={verdict} />
        {reason !== 'ok' && <p>{step}</p>}
      </dd>
    </div>
  }
  return <Card>
    <CardHeader title={translate(locale, 'xwhmMonitoring.opsAssistant.measurementsReviewSteps')} />
    <dl className="grid grid-cols-2 items-start gap-x-4 gap-y-6 pt-4 xl:grid-cols-6">
      {item('disk', translate(locale, 'xwhmMonitoring.opsAssistant.rootDisk'), percent(s.diskPercent), s.resourcesAt,
        translate(locale, 'xwhmMonitoring.opsAssistant.reviewDiskUsageBreakdownBefore'))}
      {item('memory', translate(locale, 'xwhmMonitoring.common.memory'), percent(s.memoryPercent), s.resourcesAt,
        translate(locale, 'xwhmMonitoring.opsAssistant.checkMemoryHistoryLargestProcesses'))}
      {item('backup', translate(locale, 'xwhmMonitoring.opsAssistant.lastRecordedSuccessfulBackupRun'), <>{time(s.backupAt)}
        <p>{translate(locale, 'xwhmMonitoring.opsAssistant.verifyRecoverySeparateRestoreTest')}</p></>, s.measuredAt,
        translate(locale, 'xwhmMonitoring.opsAssistant.checkScheduleDestinationRunHistory'))}
      {surfaces.map(id => item(id, ({ xpanel: 'xPanel', xwhm: 'xWHM', xmail: 'xMail' })[id],
        <>
          <div><Bdi>HTTPS</Bdi> · {state(s[id].https, translate(locale, 'xwhmMonitoring.opsAssistant.observed'), translate(locale, 'xwhmMonitoring.opsAssistant.failed'))}</div>
          <div>{translate(locale, 'xwhmMonitoring.common.certificateExpiry')} · {time(s[id].expiresAt)}</div>
        </>, s[id].observedAt, translate(locale, 'xwhmMonitoring.opsAssistant.reviewPublicEndpointCertificate')))}
      {item('api', 'xpanel-api', state(s.apiResponding, translate(locale, 'xwhmMonitoring.opsAssistant.answeredRequest'), translate(locale, 'xwhmMonitoring.opsAssistant.noResponse')), s.measuredAt,
        translate(locale, 'xwhmMonitoring.opsAssistant.reviewApiServiceStatus'))}
      {item('agent', 'xpanel-agent', state(s.agentListening, translate(locale, 'xwhmMonitoring.opsAssistant.socketListening'), translate(locale, 'xwhmMonitoring.opsAssistant.noListeningSocket')), s.measuredAt,
        translate(locale, 'xwhmMonitoring.opsAssistant.checkSocketPermissionsProcessMay'))}
    </dl>
  </Card>
}

export default function OpsAssistantPage() {
  const { locale, t } = useI18n()
  const { data, loading, error, stale, reload } = useLiveResource<Report>(
    signal => apiGet<Report>(reportPath, { signal }), { deps: [locale], topics: ['host:metrics', 'job'] },
  )
  const report = !loading && !stale && !error ? data : null
  const overall = report?.overall
  return <div data-ds-template="dashboard" className="space-y-4">
    <PageHeader title={OPS_ASSISTANT_TITLE} breadcrumbs={[
      { label: translate(locale, 'xwhmMonitoring.common.serverHealth'), to: '/whm/monitoring/health' }, { label: OPS_ASSISTANT_TITLE },
    ]} primaryAction={{ label: translate(locale, 'common.refresh'), icon: <RefreshCw className="size-4" />, onClick: reload, disabled: loading }}
      statusPill={report && <>
        <StatusBadge tone={overall === 'critical' ? 'bad' : overall === 'ok' ? 'ok' : 'warn'} label={
          overall === 'critical' ? translate(locale, 'xwhmMonitoring.opsAssistant.critical') : overall === 'ok' ? translate(locale, 'xwhmMonitoring.opsAssistant.withinLimits')
            : overall === 'attention' ? translate(locale, 'xwhmMonitoring.opsAssistant.reviewNeeded') : translate(locale, 'xwhmMonitoring.opsAssistant.incompleteData')
        } />
        <span className="text-sm text-text-2">
          {t('xwhmMonitoring.common.lastMeasurement')} <Bdi>{formatDateTime(new Date(report.summary.measuredAt * 1000), locale)}</Bdi>
        </span>
      </>} />
    {loading && <Skeleton heightClass="h-48" />}
    {(error || stale) && <ErrorState message={t('states.errorDefaultBody')} onRetry={reload} />}
    {report && <OpsWorkspace report={report} reload={reload}>{addon =>
      <div className="space-y-6">
        <Measurements report={report} />
        <div className="grid min-w-0 items-start gap-6 lg:grid-cols-[minmax(0,2fr)_minmax(0,3fr)]">
          <Card className="space-y-2">
            <h2 className="text-lg font-semibold">{translate(locale, 'xwhmMonitoring.opsAssistant.localInterpretation')}</h2>
            <p className="break-words">{report.explanation ?? translate(locale, 'xwhmMonitoring.opsAssistant.explanationUnavailableMeasurementsRulesStill')}</p>
          </Card>
          {addon}
        </div>
      </div>
    }</OpsWorkspace>}
  </div>
}
