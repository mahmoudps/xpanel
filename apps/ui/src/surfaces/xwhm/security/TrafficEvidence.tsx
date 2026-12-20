import { Bdi, Button } from '../../../components/index.ts'
import {
  adjustments, hasTrafficReport, protocols, trafficChange, type Adjustment, type FloodResponse,
} from './flood-policy.ts'
import { useSecurityText } from './i18n.ts'

interface Props {
  data: FloodResponse
  now: number
  disabled: boolean
  dirty: boolean
  review: (scope: Adjustment) => void
}

export function TrafficEvidence({ data, now, disabled, dirty, review }: Props) {
  const { text, formatTs, formatNum } = useSecurityText()
  const traffic = data.traffic
  const heading = text('Observed traffic', 'حركة الخادم المرصودة')
  const missing = text('Unavailable', 'غير متاح')
  if (!hasTrafficReport(traffic)) return <p className="text-sm text-text-2">{heading} · {missing}</p>
  const old = traffic.observedAt !== null && (now < traffic.observedAt || now - traffic.observedAt > 90)
  const actions = adjustments.filter(action => trafficChange(data, action, now))
  const names = {
    echo: text('ICMP echo (L3)', 'طلبات صدى ICMP (L3)'),
    tcp: text('Passive TCP opens (L4)', 'اتصالات TCP الواردة (L4)'),
    udp: text('UDP datagrams (L4)', 'حزم UDP المستلمة (L4)'),
    web: text('NGINX requests (L7)', 'طلبات NGINX (L7)'),
  }
  const descriptions = {
    missing, stale: text('Outdated', 'قياس قديم'),
    learning: text('Collecting samples', 'جارٍ جمع القياسات'),
    steady: text('Below alert threshold', 'دون عتبة التنبيه'),
    spike: text('Brief increase', 'ارتفاع قصير'),
    sustained: text('Sustained increase', 'ارتفاع مستمر'),
  }
  const labels = {
    'adapt-echo': text('Review ICMP limit', 'مراجعة حدّ طلبات الصدى'),
    'adapt-transport': text('Review transport limits', 'مراجعة حدود النقل'),
    'adapt-web': text('Review website limit', 'مراجعة حدّ طلبات المواقع'),
  }
  const elevated = !old && protocols.some(key => traffic[key].state === 'sustained')
  const unavailable = protocols.every(key => traffic[key].state === 'missing')
  return <details className="min-w-0 border-y border-line py-3">
    <summary className="cursor-pointer text-sm font-medium">
      {heading} · {old ? descriptions.stale : unavailable ? missing : elevated ? descriptions.sustained
        : text('Samples collected', 'عدد القياسات')} {!old && !unavailable && !elevated && <Bdi>{formatNum(traffic.samples)}</Bdi>}
    </summary>
    <div className="mt-4 space-y-4">
      {traffic.observedAt !== null && <p className="text-sm text-text-2" data-ds-ts="true">
        {text('Latest sample', 'آخر قياس')} <Bdi>{formatTs(traffic.observedAt * 1000)}</Bdi>
      </p>}
      <p className="text-sm text-text-2">{text(
        'Host totals per second include other services and panel requests. Three elevated intervals against 12 earlier intervals can suggest a tighter limit per source. A rise alone does not prove an attack.',
        'تشمل معدّلات الخادم في الثانية خدمات أخرى وطلبات اللوحة. عند استمرار الارتفاع 3 فترات مقارنةً بـ12 فترة سابقة، قد يُقترح حدّ أشدّ لكل مصدر. لا يكفي الارتفاع وحده لإثبات وقوع هجوم.',
      )}</p>
      <dl className="grid gap-4 sm:grid-cols-2 xl:grid-cols-4">
        {protocols.map(key => {
          const signal = traffic[key]
          const state = old ? 'stale' : signal.state
          const measured = state === 'steady' || state === 'spike' || state === 'sustained'
          return <div key={key} className="min-w-0 space-y-2 text-sm">
            <dt className="font-medium">{names[key]}</dt>
            <dd className="space-y-1">
              <p>{descriptions[state]}</p>
              {measured && signal.rate !== null && signal.baseline !== null && <p className="text-text-2">
                {text('Latest', 'الأخير')} <Bdi>{formatNum(signal.rate)}</Bdi> · {text('Baseline', 'المعتاد')} <Bdi>{formatNum(signal.baseline)}</Bdi>
              </p>}
            </dd>
          </div>
        })}
      </dl>
      {elevated && !actions.length && !data.pending && <p className="text-sm text-text-2">{text(
        'No tighter limit is available for this policy. Check existing limits, inactive settings and firewall status.',
        'لا يتوفر حدّ أشدّ لهذه السياسة. راجع الحدود الحالية والإعدادات غير النشطة وحالة الجدار الناري.',
      )}</p>}
      {actions.length > 0 && <>
        {dirty && <p className="text-sm">{text('Save or discard your draft before reviewing a suggestion.',
          'احفظ تعديلاتك أو تجاهلها قبل مراجعة الاقتراح.')}</p>}
        <div className="flex flex-wrap gap-2">
          {actions.map(action => <Button key={action} type="button" variant="secondary" disabled={disabled || dirty}
            onClick={() => review(action)}>{labels[action]}</Button>)}
        </div>
      </>}
    </div>
  </details>
}
