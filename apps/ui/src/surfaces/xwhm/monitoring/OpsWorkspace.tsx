import { useEffect, useRef, useState, type ReactNode } from 'react'
import { Link } from 'react-router'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { Card } from '../../../components/Card.tsx'
import { ConfirmDialog } from '../../../components/ConfirmDialog.tsx'
import { DataTable } from '../../../components/DataTable.tsx'
import { Select } from '../../../components/Select.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { Tabs } from '../../../components/Tabs.tsx'
import { ApiError, apiPost } from '../../../lib/api-client.ts'
import { formatDateTime, formatDeadline } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import {
  blocked, payload, permitted, previousPolicy, recommendation, reportPath, unresolved,
  type Entry, type Impact, type Mode, type Operations, type Policy, type Request, type Review,
} from './ops-actions.ts'
import { operationLabels } from './ops-labels.ts'
import { OpsLogReview } from './OpsLogReview.tsx'

interface Prompt {
  request: Request
  title: string
  description: string
  target?: string
  destructive?: boolean
}

interface Props {
  report: Operations & { summary: { measuredAt: number } }
  reload: () => Promise<void>
  children: (addon: ReactNode) => ReactNode
}

function identifier(id: string) {
  return <Bdi className="font-mono text-sm [overflow-wrap:anywhere]">{id}</Bdi>
}

export function OpsWorkspace({ report, reload, children }: Props) {
  const { locale } = useI18n()
  const { text, modules, modes, triggers, decisions, effect, metrics, statuses, networkChange, firewallStep } = operationLabels(locale)
  const workspace = useRef<HTMLDivElement>(null)
  const [tab, selectTab] = useState('summary')
  const [module, selectModule] = useState('')
  const [prompt, setPrompt] = useState<Prompt | null>(null)
  const [message, setMessage] = useState('')
  const [busy, setBusy] = useState(false)
  const inFlight = useRef(false)
  const [clock, setClock] = useState(() => Math.floor(Date.now() / 1000))
  const now = report.simulation ? report.summary.measuredAt : Math.max(report.summary.measuredAt, clock)
  const locked = report.simulation || busy
  const time = (at: number) => formatDateTime(new Date(at * 1000), locale)
  const deadline = (at: number) => formatDeadline(new Date(at * 1000))
  const inactive = (request: Request) => locked || !payload(report, request, now)
  const uncertain = text('Outcome unconfirmed. Check the history and jobs before retrying.', 'النتيجة غير مؤكدة. راجع السجل والمهام قبل المحاولة مجددًا.')
  const changed = text('The action is no longer available. Review the current policy and approvals.', 'لم يعد الإجراء متاحًا. راجع السياسة الحالية والموافقات.')
  const queueTitle = text('Approvals', 'الموافقات')
  const historyTitle = text('History', 'السجل')
  const policyTitle = text('Modules and policies', 'الوحدات والسياسات')
  const typed = text('Type the exact action to confirm.', 'اكتب معرّف الإجراء كما يظهر للتأكيد.')

  // Keep the queue current even when a background rule produces no host event.
  useEffect(() => {
    if (report.simulation) return
    const next = Math.min(report.pending.length ? 15_000 : 30_000,
      ...report.pending.filter(row => row.expiresAt > now).map(row => row.expiresAt * 1000 - Date.now()))
    const timer = window.setTimeout(() => {
      setClock(Math.floor(Date.now() / 1000))
      void reload()
    }, Math.max(0, next))
    return () => window.clearTimeout(timer)
  }, [report, now, reload])

  useEffect(() => {
    if (prompt && !busy && !payload(report, prompt.request, now)) {
      setPrompt(null)
      setMessage(changed)
    }
  }, [report, prompt, busy, now, changed])

  function rollbackNote(id: string) {
    const source = report.history.find(entry => entry.id === id)
    return <div className="text-sm text-text-2">
      {source ? <>{text('Reverses the change at', 'تراجع عن تغيير بتاريخ')} <Bdi>{time(source.at)}</Bdi></>
        : text('Rollback', 'تراجع عن تغيير')}
    </div>
  }

  function facts(values: Impact) {
    return Object.entries(values ?? {}).flatMap(([key, n]) => {
      if (typeof n !== 'boolean' && !Number.isFinite(n)) return []
      const unit = key.endsWith('Percent') ? '%' : /Mi?B$/i.test(key) ? ' MiB' : ''
      let value = String(n) + unit
      if (typeof n === 'boolean' || key.endsWith('Sustained') || ['enabled', 'archive', 'removePrevious'].includes(key)) value = n ? text('Yes', 'نعم') : text('No', 'لا')
      else if (n === 0 && (key.endsWith('Limit') || ['webConnections', 'previousWebConnections', 'retentionDays'].includes(key))) value = text('Unlimited', 'بلا حد')
      else if (n === 0 && ['pingPerSecond', 'newConnectionsPerSecond', 'newConnectionsBurst'].includes(key)) value = text('No new limit', 'بلا حد جديد')
      else if (key === 'expiresAt' || key === 'trafficAt') value = time(n)
      else if (key === 'listeners') value = ['xPanel', 'xWHM', 'xMail'].filter((_, i) => n & (1 << i)).join(', ')
      return [{ key, label: metrics[key] ?? key, value }]
    })
  }
  function evidence(values: Impact) {
    return <div className="flex flex-wrap gap-x-4 gap-y-2 text-sm text-text-2">
      {facts(values).map(({ key, label, value }) =>
        <span key={key}>{label} <Bdi className="font-medium tabular-nums text-text">{value}</Bdi></span>)}
    </div>
  }
  function adviceText(advice: ReturnType<typeof recommendation>) {
    return <div className="space-y-2 text-sm [overflow-wrap:anywhere]">
      <p className="font-medium">{text('Model recommendation', 'توصية النموذج')}</p>
      {advice?.text ? <p dir="auto">{advice.text}</p> : <p>{text('Recommendation unavailable.', 'التوصية غير متاحة.')}</p>}
      {advice && <p className="text-text-2">{advice.action && <>{identifier(advice.action)} · </>}{decisions[advice.decision]}</p>}
    </div>
  }
  function navigate(tab: 'policies' | 'approvals', module = '') {
    if (tab === 'policies') selectModule(module)
    selectTab(tab)
    setMessage('')
    requestAnimationFrame(() => workspace.current?.querySelector<HTMLElement>('[role="tab"][aria-selected="true"]')?.focus())
  }
  function runButton(p: Policy, title?: string) {
    const review = p.mode === 'approval'
    const request: Request = { kind: review ? 'preview' : 'run', policy: p }
    const label = title ?? (review ? text('Request approval', 'طلب الموافقة')
      : p.trigger === 'condition' ? text('Run if eligible', 'تشغيل عند تحقق الشرط') : text('Run now', 'تشغيل الآن'))
    return <Button disabled={inactive(request)} onClick={() => review ? void submit(request) : setPrompt({
      request, title: label, description: effect(p.action) + ' ' + typed, target: p.action,
    })}>{label}</Button>
  }
  function hermesPanel() {
    const policy = report.policies.find(p => p.action === 'hermes-review')
    const active = policy?.granted && policy.mode !== 'denied' && report.actions.includes(policy.action)
    const last = active && report.history.find(e => e.action === policy.action && e.status !== 'policy')
    const advice = last && last.status === 'completed' ? recommendation(last, report.policies) : null
    const suggested = report.policies.find(p => p.action === advice?.action)
    const pending = active && report.pending.some(r => r.expiresAt > now && (r.action === policy.action || r.action === suggested?.action))
    const outcome = last && last.status !== 'completed' && statuses[last.status]
    const runtime = active ? report.hermes : undefined
    const ready = runtime?.state === 'ready'
    const sources = runtime?.sources
    const next = runtime?.eligibleAt
    const label = !policy ? text('Unknown', 'غير معروف') : !active ? text('Disabled', 'معطّل')
      : outcome ? outcome[1] : modes[policy.mode]
    return <Card role="region" aria-label="Hermes Agent" className="space-y-4">
      <div className="flex flex-wrap items-center gap-2">
        <h2 className="text-lg font-semibold"><Bdi>Hermes Agent</Bdi></h2>
        <StatusBadge label={label} tone={outcome ? outcome[0] : active ? 'info' : 'neutral'} />
        {last && <span className="text-sm text-text-2">{text('Last review', 'آخر مراجعة')} <Bdi>{time(last.at)}</Bdi></span>}
      </div>
      {policy && active && <div className="space-y-2 text-sm text-text-2">
        <div className="flex flex-wrap items-center gap-2">
          <StatusBadge tone={ready ? 'ok' : 'warn'} label={
            ready ? text('Local model ready', 'النموذج المحلي جاهز')
              : runtime?.state === 'blocked' ? text('Check the current review', 'تحقّق من المراجعة الحالية')
              : runtime?.state === 'revoked' ? text('Authorization unavailable', 'التفويض غير متاح')
              : text('Model readiness unconfirmed', 'لم تتأكد جاهزية النموذج')
          } />
          {typeof sources === 'number' && Number.isSafeInteger(sources) && sources >= 0 &&
            <span>{text('Recent data sources', 'عدد مصادر البيانات الحديثة')} <Bdi>{sources}</Bdi></span>}
        </div>
        {ready ? <p>{policy.mode === 'automatic'
          ? text('Reviews run on schedule. Each action keeps its own policy.', 'تعمل المراجعات حسب الجدول. يخضع كل إجراء لسياسته.')
          : text('Approve each review. A permitted automatic action can run immediately.',
            'تحتاج كل مراجعة إلى موافقتك. قد يُنفَّذ إجراء تلقائي مسموح به فورًا.')}</p>
          : <p>{runtime?.state === 'revoked'
            ? text('Check the granting administrator and the policy.', 'تحقّق من حساب المسؤول الذي منح التفويض ومن السياسة.')
            : text('Local rules remain available. Check the service and refresh.', 'تبقى القواعد المحلية متاحة. تحقّق من الخدمة ثم حدّث الصفحة.')}</p>}
        {ready && policy.mode === 'automatic' && typeof next === 'number' && Number.isSafeInteger(next) &&
          next > now && next <= now + 86400 && <p>{text('Eligible after', 'تُتاح المراجعة بعد')} <Bdi>{time(next)}</Bdi></p>}
      </div>}
      {last && last.status === 'completed' ? adviceText(advice)
        : <p className="text-sm text-text-2">
          {active && !last && text('No review recorded yet.', 'لم تُسجّل أي مراجعة حتى الآن.')}
          {' '}{text('Local monitoring works independently of this add-on.', 'تعمل المراقبة المحلية بشكل مستقل عن هذه الإضافة.')}
        </p>}
      {policy && <div className="flex flex-wrap gap-2">
        {ready && !pending && permitted(report, policy.action) && runButton(policy, policy.mode === 'approval'
          ? text('Request a review', 'طلب مراجعة') : text('Review now', 'مراجعة الآن'))}
        <Button onClick={() => navigate('policies', policy.module)}>{text('Hermes policy', 'سياسة Hermes')}</Button>
        {suggested && <Button onClick={() => navigate('policies', suggested.module)}>{text('Review action policy', 'مراجعة سياسة الإجراء')}</Button>}
        {pending && <Button onClick={() => navigate('approvals')}>{text('View approvals', 'عرض الموافقات')}</Button>}
      </div>}
    </Card>
  }
  const proposalLabel = (enable: boolean) => enable
    ? text('Schedule proposals', 'جدولة الاقتراحات')
    : text('Pause proposals', 'إيقاف جدولة الاقتراحات')
  function openPolicy(policy: Policy, mode: Mode, scheduleProposals?: boolean) {
    const proposalsOnly = mode === policy.mode && scheduleProposals !== undefined
    const proposalNote = scheduleProposals
      ? text('When the condition is met, a proposal enters the approval queue. You decide whether to run it.',
        'عند تحقّق الشرط، يُضاف اقتراح إلى قائمة الموافقات. أنت تقرّر إن كنت تريد تنفيذه.')
      : text('Scheduled checks will no longer queue this action. You can still request a review.',
        'لن تضيف الفحوص الدورية هذا الإجراء إلى قائمة الموافقات. يمكنك طلب مراجعته يدويًا.')
    const rule = mode === 'denied' ? text('This blocks further runs.', 'يمنع هذا أي تشغيل جديد.')
      : mode === 'approval' && policy.trigger === 'condition' ? proposalNote
      : mode === 'approval' ? text('Execution requires approval.', 'يتطلب التنفيذ موافقة.')
      : policy.trigger === 'request' ? text('Requests run without a queued approval.', 'تُنفّذ الطلبات دون انتظار موافقة.')
      : text('This action can run in the background without further approval.', 'قد يُنفّذ هذا الإجراء في الخلفية دون طلب موافقة أخرى.')
    setPrompt({
      request: { kind: 'policy', policy, mode, scheduleProposals },
      title: proposalsOnly ? proposalLabel(scheduleProposals) : text('Change policy', 'تغيير السياسة'),
      description: [
        proposalsOnly ? '' : text(`From ${modes[policy.mode]} to ${modes[mode]}.`, `من «${modes[policy.mode]}» إلى «${modes[mode]}».`),
        effect(policy.action), rule,
        text('Changing the policy cancels related pending reviews.', 'يُلغي تغيير السياسة طلبات الموافقة المرتبطة بها.'),
        typed,
      ].filter(Boolean).join(' '),
      target: policy.action,
    })
  }
  async function submit(request: Request) {
    if (inFlight.current) return
    // A throttled tab may wake after the approval deadline but before its refresh timer.
    const body = payload(report, request, Math.max(now, Math.floor(Date.now() / 1000)))
    if (!body) return setMessage(changed)
    inFlight.current = true
    setBusy(true)
    setMessage('')
    try {
      const result = await apiPost<Record<string, unknown>>(reportPath + '/' + request.kind, body)
      switch (request.kind) {
        case 'policy':
          if (result.action !== request.policy.action || result.mode !== request.mode ||
            result.revision !== request.policy.revision + 1 ||
            (request.mode === 'approval' && request.policy.trigger === 'condition' &&
              result.proposalsScheduled !== (request.scheduleProposals ?? false))) throw new Error()
          setMessage(text('Policy saved.', 'حُفظت السياسة.'))
          break
        case 'preview':
        case 'rollback':
          if (!result.preview || result.action !== (request.kind === 'preview' ? request.policy.action : request.entry.rollback)) throw new Error()
          setMessage(text('Added to approvals. Review the impact before confirming.', 'أُضيف الطلب إلى الموافقات. راجع الأثر قبل التأكيد.'))
          selectTab('approvals')
          break
        case 'acknowledge':
          if (result.status !== 'acknowledged') throw new Error()
          setMessage(text('Another attempt is allowed. No action was run.', 'يمكن الآن المحاولة مجددًا. لم يُنفّذ أي إجراء.'))
          break
        case 'reject':
          if (result.status !== 'rejected') throw new Error()
          setMessage(text('Request rejected.', 'رُفض الطلب.'))
          break
        case 'cycle': {
          const { queued, executed, unavailable } = result
          if (![queued, executed, unavailable].every(n => Number.isSafeInteger(n) && Number(n) >= 0)) throw new Error()
          setMessage(text(`Queued ${queued} · Executed ${executed} · Unavailable ${unavailable}`,
            `بانتظار الموافقة ${queued} · نُفّذ ${executed} · غير متاح ${unavailable}`))
          break
        }
        case 'run':
        case 'execute': {
          const action = request.kind === 'run' ? request.policy.action : request.review.action
          setMessage(result.status === 'completed' ? action === 'rebuild-index' ? text('Index rebuilt.', 'أُعيد بناء الفهرس.')
            : action === 'analyze-logs' ? text('Review log coverage and alerts in History.',
              'راجع مدى تغطية السجلات والتنبيهات في سجل الإجراءات.')
            : action === 'hermes-review' ? text('Hermes review complete. Check approvals and history for the outcome of any delegated action.',
              'اكتملت مراجعة Hermes. راجع الموافقات والسجل لمعرفة نتيجة أي إجراء مفوّض.')
            : text('Operation completed.', 'اكتمل الإجراء.')
            : result.status === 'rolled-back' ? text('Previous state restored.', 'استُعيدت الحالة السابقة.')
            : result.status === 'accepted' ? text('Request accepted. Check the job status.', 'قُبل الطلب. راجع حالة المهمة.')
            : result.status === 'verify' ? networkChange(action) ? firewallStep : text('Command sent. Verify the result.', 'أُرسل الأمر. تحقّق من النتيجة.')
            : result.status === 'unavailable' ? text('Operation unavailable. Check the evidence.', 'الإجراء غير متاح. راجع القياسات.')
            : uncertain)
          selectTab('history')
        }
      }
    } catch (error) {
      setMessage(error instanceof ApiError && error.status < 500 && !error.unknownOutcome ? changed : uncertain)
    } finally {
      await reload()
      inFlight.current = false
      setBusy(false)
    }
  }

  const policies = report.policies.filter(p => !module || p.module === module)
    .sort((a, b) => Number(b.granted) - Number(a.granted))
  const evaluate = text('Evaluate rules', 'تقييم القواعد')
  const policyTable = <div className="space-y-4">
    {!report.policies.some(p => p.granted) &&
      <p>{text('No operations granted on this server.', 'لم تُمنح أي صلاحيات تنفيذ على هذا الخادم.')}</p>}
    <DataTable<Policy> rows={policies} getRowId={p => p.action} scrollRegionLabel={policyTitle}
      getRowLabel={p => [modules[p.module], effect(p.action)].join(' ')}
      toolbarExtra={<>
        <Select value={module} onValueChange={selectModule} ariaLabel={text('Module', 'الوحدة')} className="sm:max-w-56"
          options={[{ value: '', label: text('All modules', 'كل الوحدات') },
            ...Object.entries(modules).map(([value, label]) => ({ value, label }))]} />
        <Button disabled={inactive({ kind: 'cycle' })} onClick={() => setPrompt({
          title: evaluate, request: { kind: 'cycle' }, description: text(
            'Evaluate rules across all modules. Eligible automatic actions can run immediately. Other matches can enter the approval queue.',
            'يقيّم القواعد في جميع الوحدات. قد تُنفّذ الإجراءات التلقائية المستوفية للشروط فورًا، وقد تنتظر إجراءات أخرى موافقتك.'),
        })}>{evaluate}</Button>
      </>}
      columns={[
        { id: 'action', header: text('Module and action', 'الوحدة والإجراء'), mobileRole: 'primary', className: 'md:min-w-44',
          cell: p => <><div className="font-medium">{modules[p.module]}</div>{identifier(p.action)}</> },
        { id: 'effect', header: text('Effect and timing', 'الأثر والتوقيت'), mobileRole: 'secondary',
          cell: p => <>{effect(p.action)}<div className="text-sm text-text-2">
            {p.trigger === 'condition' && p.mode === 'approval' && typeof p.proposalsScheduled === 'boolean'
              ? p.proposalsScheduled
                ? text('Proposals scheduled · Approval required', 'الاقتراحات مجدولة والتنفيذ بموافقتك')
                : text('Proposals on request', 'الاقتراحات عند الطلب')
              : triggers[p.trigger === 'scheduled' && p.mode === 'approval' ? 'request' : p.trigger]}
          </div></> },
        { id: 'policy', header: text('Policy', 'السياسة'), mobileRole: 'metric',
          cell: p => p.granted ? <div className="w-32"><Select value={p.mode} ariaLabel={text('Policy for ', 'سياسة ') + p.action}
            disabled={locked || !effect(p.action)} onValueChange={value => openPolicy(p, value as Mode)}
            options={Object.entries(modes).map(([value, label]) => ({ value, label }))} /></div>
          : <StatusBadge label={text('Not granted', 'غير مخوّل')} /> },
        { id: 'run', header: text('Execution', 'التنفيذ'), mobileRole: 'actions', cell: p => {
          if (blocked(report, p.action)) return <Button onClick={() => selectTab('history')}>{text('Review history', 'مراجعة السجل')}</Button>
          if (!permitted(report, p.action) || !effect(p.action)) return null
          const review = p.mode === 'approval'
          return <div className="flex flex-wrap gap-2">
            {runButton(p)}
            {review && p.trigger === 'condition' && typeof p.proposalsScheduled === 'boolean' &&
              <Button variant="ghost" disabled={locked} onClick={() => openPolicy(p, 'approval', !p.proposalsScheduled)}>
                {proposalLabel(!p.proposalsScheduled)}
              </Button>}
          </div>
        } },
      ]} />
    <p className="text-sm text-text-2">{text('Only actions granted in server configuration can be enabled here.',
      'يمكنك تفعيل الإجراءات المسموح بها في إعدادات الخادم فقط.')}</p>
  </div>

  function impactText(r: Review) {
    if (!r.rollbackOf) return effect(r.action)
    if (r.action === 'flood-protect') return text('Restores the previous web limit. Zero means no limit.',
      'يستعيد حدّ اتصالات الويب السابق. تعني القيمة صفر عدم وجود حدّ.') + ' ' + firewallStep
    if (networkChange(r.action)) return text('Restores the previous rates only if the policy still matches this change.',
      'يستعيد المعدّلات السابقة فقط إذا كانت السياسة ما زالت مطابقة لهذا التغيير.') + ' ' + firewallStep
    if (r.action === 'quarantine-temp') return text('Returns the file from the trash to the original staging directory.',
      'يعيد الملف من سلة المهملات إلى مجلده المؤقت الأصلي.')
    if (r.action === 'archive-logs') return text(
      'Restores the previous archive policy. Expiration may resume and existing archives may be deleted on the next rotation.',
      'يستعيد سياسة الأرشفة السابقة. قد تعود مدة الاحتفاظ إلى السريان وتُحذف أرشيفات موجودة عند التدوير التالي.')
    return text('Restores the previous state of this setting.', 'يستعيد الحالة السابقة لهذا الإعداد.')
  }
  const approvals = <DataTable<Review> rows={report.pending} getRowId={r => r.preview} getRowLabel={r => r.action}
    scrollRegionLabel={queueTitle} searchable={report.pending.length > 10}
    emptyTitle={text('No pending approvals', 'لا توجد طلبات بانتظار الموافقة')}
    emptyDescription={text('New requests appear here until they expire.', 'تظهر الطلبات الجديدة هنا حتى انتهاء مهلتها.')}
    columns={[
      { id: 'action', header: text('Action', 'الإجراء'), mobileRole: 'primary', cell: r => <>
        {identifier(r.action)}
        {r.rollbackOf && rollbackNote(r.rollbackOf)}
      </> },
      { id: 'impact', header: text('Impact', 'الأثر'), mobileRole: 'secondary', cell: r => <>
        <p>{impactText(r)}</p>{evidence(r.impact)}
      </> },
      { id: 'expiry', header: text('Deadline', 'المهلة'), mobileRole: 'metric',
        cell: r => <div className="max-w-28 sm:max-w-none">
          <div className="text-sm">{text('Expires', 'تنتهي المهلة')}</div><Bdi>{deadline(r.expiresAt)}</Bdi>
        </div> },
      { id: 'decision', header: text('Decision', 'القرار'), mobileRole: 'actions', cell: review => {
        if (!review.canApprove) return text('View only', 'للعرض فقط')
        if (review.expiresAt <= now) return text('Expired', 'انتهت المهلة')
        const approve = text('Approve and run', 'موافقة وتنفيذ')
        const reject = text('Reject', 'رفض')
        return <div className="flex flex-wrap gap-2">
          <Button variant="primary" disabled={!effect(review.action) || inactive({ kind: 'execute', review })} onClick={() => setPrompt({
            request: { kind: 'execute', review }, title: approve, target: review.action, destructive: true,
            description: [impactText(review), ...facts(review.impact).map(f => f.label + ' ' + f.value), typed,
              text('Expires', 'تنتهي المهلة'), deadline(review.expiresAt)].join(' '),
          })}>{approve}</Button>
          <Button disabled={inactive({ kind: 'reject', review })} onClick={() => setPrompt({
            request: { kind: 'reject', review }, title: reject, target: review.action,
            description: text('Reject this request without running it?', 'هل تريد رفض هذا الطلب دون تنفيذه؟'),
          })}>{reject}</Button>
        </div>
      } },
    ]} />

  const history = <DataTable<Entry> rows={report.history} getRowId={r => r.id} getRowLabel={r => r.action}
    scrollRegionLabel={historyTitle} searchable={report.history.length > 10}
    emptyTitle={text('No history yet', 'السجل فارغ')}
    emptyDescription={text('Policy changes and operation results appear here.', 'تظهر هنا تغييرات السياسات ونتائج الإجراءات.')}
    columns={[
      { id: 'action', header: text('Action and time', 'الإجراء والوقت'), mobileRole: 'primary', cell: e => <>
        {identifier(e.action)}<div className="text-sm text-text-2"><Bdi>{time(e.at)}</Bdi></div>
        {e.rollbackOf && rollbackNote(e.rollbackOf)}
      </> },
      { id: 'metrics', header: text('Details', 'التفاصيل'), mobileRole: 'secondary', cell: e => <>
        <span>{modes[e.mode as Mode]}</span>
        {e.action === 'analyze-logs' && (e.status === 'unavailable' || (e.status === 'completed' && e.metrics.windowMinutes === 60))
          ? <OpsLogReview locale={locale} entry={e} />
          : evidence(e.metrics)}
        {e.action === 'hermes-review' && e.status === 'completed' && adviceText(recommendation(e, report.policies))}
        {networkChange(e.action) && unresolved(e) && <p className="text-sm">{firewallStep}</p>}
      </> },
      { id: 'status', header: text('Outcome', 'النتيجة'), mobileRole: 'metric', cell: e => {
        if (e.action === 'analyze-logs' && e.status === 'completed' && e.metrics.windowMinutes === 60) {
          if (typeof e.metrics.alerts === 'number' && e.metrics.alerts > 0) {
            return <StatusBadge label={text('Needs review', 'يحتاج إلى مراجعة')} tone="warn" />
          }
          if (e.metrics.sourcesComplete !== 3) {
            return <StatusBadge label={text('Partial results', 'نتائج جزئية')} tone="warn" />
          }
        }
        const [tone, label] = statuses[e.status] ?? ['warn', text('Unknown', 'غير معروف')]
        return <StatusBadge label={label} tone={tone} />
      } },
      { id: 'review', header: text('Review', 'المراجعة'), mobileRole: 'actions', cell: entry => {
        if (unresolved(entry)) {
          const request: Request = { kind: 'acknowledge', entry }
          const title = text('Acknowledge outcome', 'الإقرار بمراجعة النتيجة')
          return <div className="space-y-2">
            {networkChange(entry.action) && !report.simulation &&
              <Link to="/whm/security/flood" className="inline-flex min-h-11 items-center font-medium text-accent underline underline-offset-2">
                {text('Review in Flood Protection', 'المراجعة في صفحة الحماية من الإغراق')}
              </Link>}
            <Button disabled={inactive(request)} onClick={() => setPrompt({
              request, title, target: entry.action,
              description: [
                text('I checked the outcome externally. Allow another attempt. This does not run the action or mark it successful.',
                  'تحقّقت من النتيجة خارج المساعد وأسمح بمحاولة أخرى. لا ينفّذ الإقرار الإجراء ولا يسجّل نجاحه.'),
                networkChange(entry.action) ? text(
                  'Acknowledge only after confirmation or expiry. Check the current limits in Flood Protection. Acknowledgement does not confirm the change.',
                  'أقرّ بالمراجعة بعد التأكيد أو انتهاء المهلة فقط. تحقّق من الحدود الحالية في صفحة الحماية من الإغراق. الإقرار لا يؤكّد التغيير.') : '',
                typed,
              ].join(' '),
            })}>{title}</Button>
          </div>
        }
        const previous = previousPolicy(report, entry)
        if (previous) return <Button disabled={locked} onClick={() => openPolicy(previous.policy, previous.mode, previous.scheduleProposals)}>
          {text('Restore policy', 'استعادة السياسة')}</Button>
        return entry.rollback && entry.rollback !== 'policy' &&
          <Button disabled={inactive({ kind: 'rollback', entry })} onClick={() => void submit({ kind: 'rollback', entry })}>
            {text('Review rollback', 'مراجعة التراجع')}</Button>
      } },
    ]} />

  return <div ref={workspace} className="space-y-4">
    {message && <p role="status">{message}</p>}
    <Tabs
      value={tab} onValueChange={value => { selectTab(value); setMessage('') }} items={[
      { value: 'summary', label: text('Summary', 'الملخص'), content: children(hermesPanel()) },
      { value: 'policies', label: policyTitle, content: policyTable },
      { value: 'approvals', label: queueTitle + (report.pending.length ? ' (' + report.pending.length + ')' : ''), content: approvals },
      { value: 'history', label: historyTitle, content: history },
    ]} />
    {prompt && <ConfirmDialog open onOpenChange={open => { if (!open) setPrompt(null) }}
      title={prompt.title} description={prompt.description} targetLabel={prompt.target}
      requireTypedTarget={!!prompt.target && prompt.request.kind !== 'reject'}
      confirmLabel={prompt.title} destructive={prompt.destructive} onConfirm={() => submit(prompt.request)} />}
  </div>
}
