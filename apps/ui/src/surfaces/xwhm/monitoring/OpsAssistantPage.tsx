import { RefreshCw } from 'lucide-react'
import { useState, type ReactNode } from 'react'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { Card, CardHeader } from '../../../components/Card.tsx'
import { ConfirmDialog } from '../../../components/ConfirmDialog.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { Field } from '../../../components/Field.tsx'
import { PageHeader } from '../../../components/PageHeader.tsx'
import { Select } from '../../../components/Select.tsx'
import { Skeleton } from '../../../components/Skeleton.tsx'
import { StatusBadge, type StatusTone } from '../../../components/StatusBadge.tsx'
import { apiGet, apiPost } from '../../../lib/api-client.ts'
import { formatDateTime } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { pick } from './i18n.ts'

const path = '/api/server/ops-assistant'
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
interface Report {
  simulation?: boolean
  summary: Summary
  checks: Record<Check, Reason>
  overall: 'attention' | 'incomplete' | 'ok'
  explanation: string | null
  actions: string[]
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
    return <div key={id} className="min-w-0 space-y-2">
      <dt className="font-medium text-text">{label}</dt>
      <dd className="space-y-2 text-sm text-text-2">
        <div>{value}</div>
        {observed !== s.measuredAt && <div>{text('Measured', 'وقت القياس')} {time(observed)}</div>}
        <StatusBadge tone={tone} label={verdict} />
        {reason !== 'ok' && <p>{step}</p>}
      </dd>
    </div>
  }
  return <Card>
    <CardHeader title={text('Measurements and review steps', 'القياسات وخطوات المراجعة')} />
    <dl className="grid gap-6 pt-4 sm:grid-cols-2 xl:grid-cols-3">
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

interface Preview {
  action: string
  preview: string
  impact: { accounts: number; destinations: number; control: boolean } | { install: number; configure: number } | null
}

function Operations({ actions, reload }: { actions: string[]; reload: () => Promise<void> }) {
  const { locale } = useI18n()
  const text = (en: string, ar: string) => pick(locale, en, ar)
  const [action, choose] = useState('')
  const [plan, setPlan] = useState<Preview | null>(null)
  const [pending, setPending] = useState(false)
  const [notice, setNotice] = useState('')
  const effects: Record<string, string> = {
    'rebuild-index': text('Rebuilds the search index from saved state.', 'يعيد بناء فهرس البحث من البيانات المحفوظة.'),
    backup: text('Runs the saved schedule now. It may send data off this server and delete older archives under the retention policy.', 'يشغّل الجدول المحفوظ الآن. قد يرسل البيانات خارج الخادم ويحذف أرشيفات قديمة حسب سياسة الاحتفاظ.'),
    restart: text('Restarts this service. Active connections may be interrupted.', 'يعيد تشغيل هذه الخدمة وقد يقطع الاتصالات الحالية.'),
    enable: text('Enables this service at boot.', 'يفعّل هذه الخدمة عند إقلاع الخادم.'),
    disable: text('Disables this service at boot. It may be unavailable after a reboot.', 'يلغي بدء الخدمة عند الإقلاع. قد تصبح غير متاحة بعد إعادة تشغيل الخادم.'),
    'repair:dpkg-configure': text('Completes interrupted package configuration. Services may restart.', 'يكمل إعداد الحزم المتوقفة وقد يعيد تشغيل خدمات.'),
    'repair:apt-fix-broken': text('Repairs package dependencies without approving removals.', 'يصلح اعتماديات الحزم دون السماح بإزالتها.'),
    'repair:dnf-cache-refresh': text('Refreshes the package cache from configured repositories.', 'يحدّث بيانات الحزم من المستودعات المضبوطة.'),
  }
  const impact = effects[action] ?? effects[action.split(':')[0] ?? '']
  const counts = plan?.impact
  const scope = !counts ? '' : 'accounts' in counts
    ? text(`Covers ${counts.accounts} accounts and ${counts.destinations} configured destinations.`, `عدد الحسابات ${counts.accounts}، وعدد الوجهات المحددة ${counts.destinations}.`)
      + (counts.control ? text(' Includes panel data.', ' يشمل بيانات اللوحة.') : '')
    : text(`Packages to install ${counts.install}, to configure ${counts.configure}.`, `عدد الحزم للتثبيت ${counts.install}، وللإعداد ${counts.configure}.`)
  async function review() {
    setPending(true)
    setNotice('')
    try {
      const result = await apiPost<Preview>(path + '/preview', { action })
      if (result.action !== action || !result.preview) throw new Error()
      setPlan(result)
    } catch {
      setNotice(text('Review unavailable. Check permissions and the target state.', 'تعذّرت المعاينة. راجع الصلاحيات وحالة الهدف.'))
    } finally { setPending(false) }
  }
  async function execute() {
    if (!plan) return
    const uncertain = text('Outcome unconfirmed. Check the audit and jobs before retrying.', 'النتيجة غير مؤكدة. راجع سجل التدقيق والمهام قبل المحاولة مجددًا.')
    try {
      const { status } = await apiPost<{ status: string }>(path + '/execute', { preview: plan.preview, confirm: plan.action })
      setNotice(status === 'completed' ? text('Index rebuilt.', 'أُعيد بناء الفهرس.')
        : status === 'accepted' ? text('Request accepted. Check the run history.', 'قُبل الطلب. راجع سجل التشغيل.')
        : status === 'verify' ? text('Service command submitted. Verify the service state.', 'أُرسل أمر الخدمة. تحقّق من حالتها.')
        : uncertain)
    } catch { setNotice(uncertain) }
    finally { setPlan(null) }
    await reload()
  }
  return <Card className="space-y-4">
    <CardHeader title={text('Permitted operations', 'الإجراءات المسموح بها')} />
    {actions.length ? <div className="flex flex-wrap items-end gap-4">
      <Field label={text('Select an operation', 'اختر إجراءً')} className="min-w-0 max-w-full grow sm:max-w-sm">
        {({ id }) => <Select id={id} value={action} onValueChange={value => { choose(value); setNotice('') }}
          placeholder={text('Choose an action', 'حدّد الإجراء')}
          options={actions.map(value => ({ value, label: value, technical: true }))} disabled={pending} />}
      </Field>
      <Button variant="secondary" onClick={review} disabled={!impact || !actions.includes(action)} loading={pending}>
        {text('Review operation', 'مراجعة الإجراء')}
      </Button>
    </div> : <p>{text('No operations granted on this server.', 'لم تُمنح أي صلاحيات تنفيذ على هذا الخادم.')}</p>}
    {impact && <p>{impact}</p>}
    <div role="status">{notice}</div>
    {plan && impact && <ConfirmDialog open onOpenChange={open => { if (!open) setPlan(null) }}
      title={text('Confirm operation', 'تأكيد الإجراء')} targetLabel={plan.action} requireTypedTarget destructive
      description={impact + ' ' + scope + ' ' + text('Type the exact action within 60 seconds.', 'اكتب الإجراء كما يظهر خلال 60 ثانية.')}
      onConfirm={execute} />}
  </Card>
}

export default function OpsAssistantPage() {
  const { locale, t } = useI18n()
  const text = (en: string, ar: string) => pick(locale, en, ar)
  const { data, loading, error, stale, reload } = useLiveResource<Report>(
    signal => apiGet<Report>(path, { signal }), { deps: [locale], topics: ['host:metrics', 'job'] },
  )
  const report = !loading && !stale && !error ? data : null
  const overall = report?.overall
  return <div data-ds-template="dashboard" className="space-y-6">
    <PageHeader title={title} breadcrumbs={[
      { label: text('Server health', 'صحة الخادم'), to: '/whm/monitoring/health' }, { label: title },
    ]} primaryAction={{ label: text('Refresh', 'تحديث'), icon: <RefreshCw className="size-4" />, onClick: reload, disabled: loading }}
      statusPill={report && <StatusBadge tone={overall === 'ok' ? 'ok' : 'warn'} label={
        overall === 'ok' ? text('Within limits', 'ضمن الحدود') : overall === 'attention' ? text('Review needed', 'يحتاج إلى مراجعة') : text('Incomplete data', 'بيانات ناقصة')
      } />}
      subtitle={report && <>{report.simulation && <strong>{text('Offline simulation', 'محاكاة محلية')} · </strong>}
        {text('Last measurement', 'آخر قياس')} <Bdi>{formatDateTime(new Date(report.summary.measuredAt * 1000), locale)}</Bdi></>} />
    {loading && <Skeleton heightClass="h-48" />}
    {(error || stale) && <ErrorState message={t('states.errorDefaultBody')} onRetry={reload} />}
    {report && <>
      <Measurements report={report} />
      <Card className="space-y-2">
        <h2 className="text-lg font-semibold">{text('Local interpretation', 'التفسير المحلي')}</h2>
        <p className="break-words">{report.explanation ?? text('Explanation unavailable. The measurements and rules still apply.', 'التفسير غير متاح. تبقى القياسات ونتائج القواعد ظاهرة.')}</p>
      </Card>
      {!report.simulation && <Operations actions={report.actions} reload={reload} />}
    </>}
  </div>
}
