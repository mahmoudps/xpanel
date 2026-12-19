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
import { useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { pick } from './i18n.ts'
import { OpsWorkspace } from './OpsWorkspace.tsx'
import { reportPath, type Operations } from './ops-actions.ts'

const title = 'xPanel Ops Assistant'
const surfaces = ['xpanel', 'xwhm', 'xmail'] as const
type Surface = typeof surfaces[number]
type Check = Surface | 'disk' | 'memory' | 'api' | 'agent' | 'backup'
type Reason = 'ok' | 'down' | 'stale' | 'expired' | 'expiring' | 'high' | 'unknown'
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
  const text = (en: string, ar: string) => pick(locale, en, ar)
  const s = report.summary
  const unknown = t('states.unavailable')
  const time = (at: Time) => at ? <Bdi>{formatDateTime(new Date(at * 1000), locale)}</Bdi> : unknown
  const percent = (value: number | null) => value == null ? unknown : <Bdi>{value}%</Bdi>
  const state = (value: boolean | null, yes: string, no: string) => value == null ? unknown : value ? yes : no
  const reasons: Record<Reason, [StatusTone, string]> = {
    ok: ['ok', text('Within limits', 'ضمن الحدود')],
    unknown: ['neutral', text('Missing evidence', 'بيانات ناقصة')],
    down: ['bad', text('Unavailable', 'غير متاح')],
    stale: ['warn', text('Out of date', 'بيانات قديمة')],
    expired: ['bad', text('Expired', 'منتهية')],
    expiring: ['warn', text('Expires within 14 days', 'تنتهي خلال 14 يومًا')],
    high: ['warn', text('At least 90%', 'بلغ 90% أو أكثر')],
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
        {observed !== s.measuredAt && <div>{text('Measured', 'وقت القياس')} {time(observed)}</div>}
        <StatusBadge tone={tone} label={verdict} />
        {reason !== 'ok' && <p>{step}</p>}
      </dd>
    </div>
  }
  return <Card>
    <CardHeader title={text('Measurements and review steps', 'القياسات وخطوات المراجعة')} />
    <dl className="grid grid-cols-2 items-start gap-x-4 gap-y-6 pt-4 xl:grid-cols-6">
      {item('disk', text('Root disk', 'قرص النظام'), percent(s.diskPercent), s.resourcesAt,
        text('Review the disk usage breakdown before freeing space.', 'راجع توزيع استخدام القرص قبل إخلاء مساحة.'))}
      {item('memory', text('Memory', 'الذاكرة'), percent(s.memoryPercent), s.resourcesAt,
        text('Check memory history and the largest processes.', 'راجع سجل الذاكرة والعمليات الأكثر استهلاكًا.'))}
      {item('backup', text('Last recorded successful backup run', 'آخر تشغيل ناجح مسجّل للنسخ الاحتياطي'), <>{time(s.backupAt)}
        <p>{text('Verify recovery with a separate restore test.', 'تحقّق من إمكانية الاستعادة باختبار مستقل.')}</p></>, s.measuredAt,
        text('Check the schedule, destination and run history.', 'راجع الجدول والوجهة وسجل التشغيل.'))}
      {surfaces.map(id => item(id, ({ xpanel: 'xPanel', xwhm: 'xWHM', xmail: 'xMail' })[id],
        <>
          <div><Bdi>HTTPS</Bdi> · {state(s[id].https, text('Observed', 'رُصد اتصال آمن'), text('Failed', 'تعذّر الاتصال'))}</div>
          <div>{text('Certificate expiry', 'انتهاء الشهادة')} · {time(s[id].expiresAt)}</div>
        </>, s[id].observedAt, text('Review the public endpoint and its certificate.', 'راجع عنوان اللوحة العام وشهادتها.')))}
      {item('api', 'xpanel-api', state(s.apiResponding, text('Answered this request', 'استجاب لهذا الطلب'), text('No response', 'لا استجابة')), s.measuredAt,
        text('Review API service status.', 'راجع حالة خدمة الواجهة البرمجية.'))}
      {item('agent', 'xpanel-agent', state(s.agentListening, text('Socket listening', 'المقبس يستمع'), text('No listening socket', 'المقبس لا يستمع')), s.measuredAt,
        text('Check the socket and its permissions. A process may start on demand.', 'راجع المقبس وصلاحياته. قد تبدأ العملية عند الطلب.'))}
    </dl>
  </Card>
}

export default function OpsAssistantPage() {
  const { locale, t } = useI18n()
  const text = (en: string, ar: string) => pick(locale, en, ar)
  const { data, loading, error, stale, reload } = useLiveResource<Report>(
    signal => apiGet<Report>(reportPath, { signal }), { deps: [locale], topics: ['host:metrics', 'job'] },
  )
  const report = !loading && !stale && !error ? data : null
  const overall = report?.overall
  return <div data-ds-template="dashboard" className="space-y-4">
    <PageHeader title={title} breadcrumbs={[
      { label: text('Server health', 'صحة الخادم'), to: '/whm/monitoring/health' }, { label: title },
    ]} primaryAction={{ label: text('Refresh', 'تحديث'), icon: <RefreshCw className="size-4" />, onClick: reload, disabled: loading }}
      statusPill={report && <>
        <StatusBadge tone={overall === 'critical' ? 'bad' : overall === 'ok' ? 'ok' : 'warn'} label={
          overall === 'critical' ? text('Critical', 'حالة حرجة') : overall === 'ok' ? text('Within limits', 'ضمن الحدود')
            : overall === 'attention' ? text('Review needed', 'يحتاج إلى مراجعة') : text('Incomplete data', 'بيانات ناقصة')
        } />
        <span className="text-sm text-text-2">
          {report.simulation && <strong>{text('Offline simulation', 'محاكاة محلية')} · </strong>}
          {text('Last measurement', 'آخر قياس')} <Bdi>{formatDateTime(new Date(report.summary.measuredAt * 1000), locale)}</Bdi>
        </span>
      </>} />
    {loading && <Skeleton heightClass="h-48" />}
    {(error || stale) && <ErrorState message={t('states.errorDefaultBody')} onRetry={reload} />}
    {report && <OpsWorkspace report={report} reload={reload}>{addon =>
      <div className="space-y-6">
        <Measurements report={report} />
        <div className="grid min-w-0 items-start gap-6 lg:grid-cols-[minmax(0,2fr)_minmax(0,3fr)]">
          <Card className="space-y-2">
            <h2 className="text-lg font-semibold">{text('Local interpretation', 'التفسير المحلي')}</h2>
            <p className="break-words">{report.explanation ?? text('Explanation unavailable. The measurements and rules still apply.', 'التفسير غير متاح. تبقى القياسات ونتائج القواعد ظاهرة.')}</p>
          </Card>
          {addon}
        </div>
      </div>
    }</OpsWorkspace>}
  </div>
}
