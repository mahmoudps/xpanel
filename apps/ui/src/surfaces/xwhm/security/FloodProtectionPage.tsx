import { useEffect, useMemo, useRef, useState } from 'react'
import { CheckCircle2, RefreshCw, RotateCcw, ShieldCheck } from 'lucide-react'
import {
  Bdi, Button, Card, CardBody, CardFooter, Dialog, Field, Input, LiveFormNotice, StatusBadge, Switch, useToast,
} from '../../../components/index.ts'
import { apiGet } from '../../../lib/api-client.ts'
import { formatDeadline } from '../../../lib/formatters.ts'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import { confirmChange, useConfirmationWindow } from './firewall-confirmation.ts'
import {
  floodDraft, floodPath, hasFloodState, limitNames, needsNetworkReview, requestFloodChange, validateLimits,
  trafficChange, type Adjustment, type FloodChange, type FloodPolicy, type FloodResponse, type LimitName,
} from './flood-policy.ts'
import { describeApiError, useSecurityText } from './i18n.ts'
import { SecurityPageShell } from './shared.tsx'
import { TrafficEvidence } from './TrafficEvidence.tsx'
import type { WorkspacePageProps } from './types.ts'

interface Review {
  change: FloodChange
  proposed: FloodResponse
}

export function FloodProtectionPage(props: WorkspacePageProps) {
  const { locale, text, formatNum, formatDur } = useSecurityText()
  const { pushToast } = useToast()
  const unavailable = text('Could not verify the current flood limits. Refresh before making changes.', 'تعذّر التحقق من حدود الحماية الحالية. حدّث الصفحة قبل إجراء أي تغيير.')
  const { data: result, loading, error, stale, reload } = useLiveResource(async signal => {
    const view = await apiGet<FloodResponse>(floodPath, { signal })
    if (!hasFloodState(view) || view.dryRun) throw new Error(unavailable)
    return view
  }, { topics: ['state', 'job', 'host:metrics'] })
  const data = hasFloodState(result) ? result : null
  const [now, setNow] = useState(() => Math.floor(Date.now() / 1000))
  const observedAt = data?.traffic?.observedAt
  useEffect(() => {
    if (!observedAt || !Number.isSafeInteger(observedAt)) return
    const clock = Date.now()
    setNow(Math.floor(clock / 1000))
    const untilStale = (observedAt + 91) * 1000 - clock
    if (untilStale <= 0 || untilStale > 91000) return
    const timer = window.setTimeout(() => setNow(Math.floor(Date.now() / 1000)), untilStale)
    return () => window.clearTimeout(timer)
  }, [observedAt])
  const saved = useMemo(() => data ? floodDraft(data) : null, [data])
  const form = useLiveForm(saved, {
    enabled: false, adaptive: false, revision: '', pingPerSecond: '', connectionsPerAddress: '',
    newConnectionsPerSecond: '', newConnectionsBurst: '', udpPacketsPerSecond: '',
    webConnectionsPerAddress: '', webRequestsPerSecond: '', webRequestBurst: '',
  })
  const [review, setReview] = useState<Review | null>(null)
  const [busy, setBusy] = useState(false)
  const [message, setMessage] = useState<string | null>(null)
  const [touched, setTouched] = useState<readonly LimitName[]>([])
  const fields = useRef<Partial<Record<LimitName, HTMLInputElement | null>>>({})
  const pending = data?.pending
  const { canConfirm, notice } = useConfirmationWindow(pending, 'flood', reload)
  const locked = !data || stale || Boolean(pending) || busy
  const canReview = !locked && !form.changedUnderneath && form.values.revision === data?.revision
  const { errors, policy, noLimits } = validateLimits(form.values)

  const labels: Record<LimitName, string> = {
    pingPerSecond: text('ICMP echo requests per second', 'طلبات صدى ICMP في الثانية'),
    udpPacketsPerSecond: text('UDP packets per second', 'حزم UDP في الثانية'),
    connectionsPerAddress: text('Concurrent TCP connections', 'اتصالات TCP المتزامنة'),
    newConnectionsPerSecond: text('New TCP connections per second', 'اتصالات TCP الجديدة في الثانية'),
    newConnectionsBurst: text('Extra TCP connections in a burst', 'الاتصالات الإضافية عند زيادة طلبات TCP'),
    webConnectionsPerAddress: text('Concurrent web connections', 'اتصالات الويب المتزامنة'),
    webRequestsPerSecond: text('Web requests per second', 'طلبات الويب في الثانية'),
    webRequestBurst: text('Extra requests in a burst', 'الطلبات الإضافية عند زيادة الضغط'),
  }
  const errorsText = {
    range: text('Enter a whole number from 1 to 100000.', 'أدخل عددًا صحيحًا من 1 إلى 100000.'),
    burst: text('Enter a whole number from 0 to 100000.', 'أدخل عددًا صحيحًا من 0 إلى 100000.'),
    rate: text('Set the rate per second or enable adaptive limits.', 'حدّد المعدّل في الثانية أو فعّل الحدود التلقائية.'),
  }
  const display = (limits: FloodPolicy, key: LimitName) => {
    if (!limits.enabled) return text('Off', 'متوقفة')
    return limits[key] === null ? text('No limit', 'بلا حد') : <Bdi>{formatNum(limits[key])}</Bdi>
  }
  const warning = text(
    'People behind a proxy or NAT may share one address. Check the limits against their combined traffic.',
    'قد يشترك عدة مستخدمين في عنوان واحد عبر خادم وسيط أو NAT. راجع الحدود على أساس حركة المستخدمين مجتمعة.',
  )

  const preview = async (reset: boolean, adapt?: Adjustment) => {
    if (!data || locked || (!reset && !canReview)) return
    setMessage(null)
    if (!reset && !adapt && !policy) {
      setTouched(limitNames)
      const first = limitNames.find(key => errors[key]) ?? 'pingPerSecond'
      fields.current[first]?.focus()
      return
    }
    const change: FloodChange | null = adapt
      ? trafficChange(data, adapt, Math.floor(Date.now() / 1000))
      : !reset && policy
      ? { expectedRevision: form.values.revision, policy }
      : { expectedRevision: data.revision }
    if (!change || (adapt && form.dirty)) {
      setMessage(unavailable)
      await reload()
      return
    }
    setBusy(true)
    try {
      const proposed = await requestFloodChange(change, true)
      if (!hasFloodState(proposed) || !proposed.dryRun || proposed.pending || proposed.revision !== change.expectedRevision) {
        throw new Error(unavailable)
      }
      setReview({ change, proposed })
    } catch (err) {
      setMessage(describeApiError(err, locale).message)
      await reload()
    } finally {
      setBusy(false)
    }
  }

  const uncertain = text(
    'The outcome could not be verified. Check the current limits and any pending change before retrying.',
    'تعذّر التحقق من النتيجة. راجع الحدود الحالية وأي تغيير بانتظار التأكيد قبل إعادة المحاولة.',
  )
  const apply = async () => {
    if (!review || locked || review.change.expectedRevision !== data?.revision) return
    if (review.change.adapt && (!data || form.dirty || !sameProposal(review.change, data, Math.floor(Date.now() / 1000)))) {
      setReview(null)
      setMessage(unavailable)
      await reload()
      return
    }
    setBusy(true)
    setMessage(null)
    try {
      const response = await requestFloodChange(review.change, false)
      if (!hasFloodState(response) || response.dryRun || response.pending?.kind !== 'flood') {
        setMessage(uncertain)
      } else {
        form.discard()
        setTouched([])
      }
    } catch (err) {
      const detail = describeApiError(err, locale)
      setMessage(detail.unknownOutcome ? uncertain : detail.message)
    } finally {
      setReview(null)
      await reload()
      setBusy(false)
    }
  }

  const confirm = async () => {
    if (busy || stale || !pending || !canConfirm) return
    setBusy(true)
    setMessage(null)
    try {
      if (await confirmChange(pending, 'flood')) {
        pushToast({ tone: 'ok', title: text('Flood limits confirmed', 'تم تأكيد حدود الحماية') })
      } else {
        setMessage(uncertain)
      }
    } catch (err) {
      const detail = describeApiError(err, locale)
      setMessage(detail.unknownOutcome ? uncertain : detail.message)
    } finally {
      await reload()
      setBusy(false)
    }
  }

  const input = (key: LimitName) => {
    const errorKey = errors[key]
    return (
      <Field
        key={key}
        label={labels[key]}
        error={errorKey && touched.includes(key) ? errorsText[errorKey] : null}
      >
        {({ id, describedBy, invalid }) => (
          <>
            <Input
              ref={node => { fields.current[key] = node }}
              id={id}
              name={key}
              technicalLtr
              inputMode="numeric"
              autoComplete="off"
              aria-invalid={invalid || undefined}
              aria-describedby={describedBy}
              readOnly={locked}
              value={form.values[key]}
              onChange={event => form.set(key, event.target.value)}
              onBlur={() => setTouched(previous => previous.includes(key) ? previous : [...previous, key])}
            />
            {data && !stale && <span className="text-[13px] text-muted">
              {text('Configured limit', 'الحد المضبوط')} {display(data.effective, key)}
            </span>}
          </>
        )}
      </Field>
    )
  }
  const currentReview = review && data && !stale && !pending && review.change.expectedRevision === data.revision ? review : null
  const expired = currentReview && data && !sameProposal(currentReview.change, data, now)
  const status = !data || stale ? text('Unverified', 'لم يُتحقق منها')
    : pending?.kind === 'flood' ? text('Awaiting confirmation', 'بانتظار التأكيد')
    : data.effective.enabled ? text('Enabled', 'مفعّلة') : text('Disabled', 'متوقفة')
  const reviewLabel = text('Review changes', 'مراجعة التغييرات')
  return (
    <SecurityPageShell
      {...props}
      statusPill={<StatusBadge tone={!data || stale || pending ? 'warn' : data.effective.enabled ? 'ok' : 'neutral'} label={status} />}
      loading={loading}
      error={error ?? (!loading && (!data || stale) ? new Error(unavailable) : null)}
      onRetry={() => void reload()}
      primaryAction={{
        label: reviewLabel,
        icon: <ShieldCheck className="size-4" aria-hidden="true" />,
        disabled: !canReview,
        onClick: () => void preview(false),
      }}
      secondaryActions={[
        {
          id: 'reset',
          label: text('Review defaults', 'مراجعة الإعدادات الافتراضية'),
          icon: <RotateCcw className="size-4" aria-hidden="true" />,
          disabled: locked,
          onSelect: () => void preview(true),
        },
        {
          id: 'refresh',
          label: text('Refresh', 'تحديث'),
          icon: <RefreshCw className="size-4" aria-hidden="true" />,
          onSelect: () => void reload(),
        },
      ]}
    >
      {message && <p role="alert" className="text-bad">{message}</p>}
      {pending && !stale && (
        <div className="rounded-card border border-warn-line bg-warn-soft p-4 flex flex-wrap items-center gap-4">
          <div className="min-w-0 grow basis-64 space-y-2 text-[14px]" role="status">
            <p className="font-semibold">{pending.kind === 'rules'
              ? text('A firewall rule change needs confirmation.', 'هناك تغيير في قواعد الجدار الناري بانتظار التأكيد.')
              : canConfirm ? text('Check access to the panel and hosted sites before confirming.', 'تحقّق من الوصول إلى اللوحة والمواقع المستضافة قبل التأكيد.') : notice}</p>
            <p data-ds-ts="true">
              {text('Automatic rollback unless confirmed by', 'تعود الإعدادات السابقة تلقائيًا إذا لم تؤكّد التغيير قبل')} <Bdi>{formatDeadline(pending.deadline)}</Bdi>
            </p>
          </div>
          {pending.kind === 'rules' ? (
            <a className="ds-btn ds-btn--secondary" href="/whm/security/firewall">{text('Review firewall rules', 'مراجعة قواعد الجدار الناري')}</a>
          ) : canConfirm && (
            <Button variant="primary" loading={busy} onClick={() => void confirm()} leadingIcon={<CheckCircle2 className="size-4" />}>
              {text('Confirm connectivity', 'تأكيد استمرار الاتصال')}
            </Button>
          )}
        </div>
      )}
      {data && (
        <form noValidate onSubmit={event => { event.preventDefault(); void preview(false) }}>
          <Card>
            <CardBody className="space-y-6">
              <LiveFormNotice form={form} />
              {!stale && <TrafficEvidence data={data} now={now} dirty={form.dirty} disabled={!canReview}
                review={action => { void preview(false, action) }} />}
              <div className="grid gap-4 md:grid-cols-2">
                <Switch
                  checked={form.values.enabled}
                  disabled={locked}
                  onCheckedChange={value => form.set('enabled', value)}
                  label={text('Enable flood protection', 'تفعيل الحماية من الإغراق')}
                  description={text('Limits apply per source address only while protection is on.', 'تُطبّق الحدود على كل عنوان مصدر عند تفعيل الحماية فقط.')}
                />
                <Switch
                  checked={form.values.adaptive}
                  disabled={locked}
                  onCheckedChange={value => form.set('adaptive', value)}
                  label={text('Adaptive limits', 'حدود تلقائية')}
                  description={text('Use server defaults for empty fields. Otherwise an empty field removes that limit.', 'يطبّق الخادم حدوده الافتراضية على الحقول الفارغة. عند إيقاف هذا الخيار يبقى الحقل الفارغ بلا حد.')}
                />
              </div>

              {noLimits && touched.length === limitNames.length && (
                <p role="alert" className="text-[14px] text-bad">
                  {text('Set a limit or enable adaptive limits to turn on protection.', 'حدّد قيمة واحدة على الأقل أو فعّل الحدود التلقائية لتشغيل الحماية.')}
                </p>
              )}
              <fieldset className="min-w-0 space-y-4">
                <legend className="font-semibold">{text('Network and transport (L3/L4)', 'الشبكة والنقل (L3/L4)')}</legend>
                {!stale && needsNetworkReview(data) && (
                  <p className="text-sm font-medium" role="status">{text(
                    'Some saved network limits are inactive. Review the proposed limits before applying them.',
                    'بعض حدود الشبكة المحفوظة غير مفعّلة. راجع الحدود المقترحة قبل تطبيقها.',
                  )}</p>
                )}
                <p className="text-[13px] text-muted">{text(
                  'ICMP echo, UDP on ports 53 and 443, and TCP hosting services excluding SSH and control panels. Manual limits drop excess traffic. Adaptive mode also blocks that traffic from the source for 20 seconds. A firewall ping block overrides the echo limit.',
                  'تشمل الحماية طلبات صدى ICMP وحزم UDP على المنفذين 53 و443 واتصالات TCP لخدمات الاستضافة، باستثناء SSH ولوحات الإدارة. تُسقِط الحدود اليدوية الحركة الزائدة. في الوضع التلقائي يُحظر هذا النوع من الحركة من المصدر نفسه لمدة 20 ثانية أيضًا. إذا حظر الجدار الناري طلبات الصدى، يسري الحظر مهما كان الحدّ.',
                )}</p>
                <div className="grid gap-4 md:grid-cols-2">
                  {input('pingPerSecond')}
                  {input('udpPacketsPerSecond')}
                </div>
                <div className="grid gap-4 md:grid-cols-3">
                  {input('connectionsPerAddress')}
                  {input('newConnectionsPerSecond')}
                  {input('newConnectionsBurst')}
                </div>
              </fieldset>
              <fieldset className="min-w-0 space-y-4">
                <legend className="font-semibold">{text('Hosted websites (L7)', 'المواقع المستضافة (L7)')}</legend>
                <p className="text-[13px] text-muted">{text(
                  'NGINX returns HTTP 429 for excess requests. Stricter web application firewall limits still apply.',
                  'يردّ NGINX بالرمز 429 على الطلبات الزائدة. تظلّ حدود جدار حماية تطبيقات الويب الأشد سارية.',
                )}</p>
                <div className="grid gap-4 md:grid-cols-3">
                  {input('webConnectionsPerAddress')}
                  {input('webRequestsPerSecond')}
                  {input('webRequestBurst')}
                </div>
              </fieldset>
              <p className="text-[14px] text-text-2">{warning}</p>
            </CardBody>
            <CardFooter>
              <Button type="submit" variant="primary" loading={busy} disabled={!canReview}>{reviewLabel}</Button>
            </CardFooter>
          </Card>
        </form>
      )}

      <Dialog
        open={Boolean(currentReview)}
        onOpenChange={open => { if (!open && !busy) setReview(null) }}
        title={currentReview?.change.policy ? text('Review flood limits', 'مراجعة حدود الحماية') : text('Restore server defaults', 'استعادة الإعدادات الافتراضية للخادم')}
        description={warning}
        footer={
          <>
            <Button disabled={busy} onClick={() => setReview(null)}>{text('Cancel', 'إلغاء')}</Button>
            <Button variant="primary" loading={busy} disabled={!currentReview || !!expired} onClick={() => void apply()}>
              {text('Apply change', 'تطبيق التغيير')}
            </Button>
          </>
        }
      >
        {currentReview && data && (
          <div className="space-y-4">
            {expired && <p role="alert" className="text-sm text-bad">{text(
              'Traffic changed or the sample expired. Close this review and check the latest sample.',
              'تغيّرت حركة الخادم أو انتهت صلاحية القياس. أغلق المراجعة وتحقّق من آخر قياس.',
            )}</p>}
            <p className="text-[14px]">{text(
              'Confirm connectivity in this xWHM session within {duration} of applying the change or the server will restore the previous settings.',
              'أكّد استمرار الاتصال من جلسة xWHM هذه خلال {duration} من تطبيق التغيير، وإلا سيستعيد الخادم الإعدادات السابقة.',
              { duration: formatDur(currentReview.proposed.confirmWindowSeconds) },
            )}</p>
            <p className="font-medium">{!currentReview.proposed.effective.enabled
              ? text('Protection will be off.', 'ستتوقف الحماية.')
              : currentReview.proposed.effective.adaptive
                ? text('Protection will use adaptive limits.', 'ستعمل الحماية بالحدود التلقائية.')
                : text('Protection will use custom limits only.', 'ستعمل الحماية بالحدود المخصّصة فقط.')}</p>
            <dl className="grid gap-4 sm:grid-cols-2">
              {limitNames.map(key => (
                <div key={key} className="grid gap-2 text-[13px]">
                  <dt className="font-semibold">{labels[key]}</dt>
                  <dd>{text('Current', 'الحالي')} {display(data.effective, key)} · {text('Proposed', 'المقترح')} {display(currentReview.proposed.effective, key)}</dd>
                </div>
              ))}
            </dl>
          </div>
        )}
      </Dialog>
    </SecurityPageShell>
  )
}

function sameProposal(change: FloodChange, data: FloodResponse, now: number) {
  if (!change.adapt) return true
  const latest = trafficChange(data, change.adapt, now)?.policy
  return Boolean(latest && latest.enabled === change.policy?.enabled && latest.adaptive === change.policy?.adaptive
    && limitNames.every(key => latest[key] === change.policy?.[key]))
}
