import { ChevronDown, ChevronUp } from 'lucide-react'
import { useEffect, useId, useRef, useState, type ReactNode } from 'react'
import { Link, useNavigate } from 'react-router'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { Card } from '../../../components/Card.tsx'
import { ConfirmDialog } from '../../../components/ConfirmDialog.tsx'
import { DataTable } from '../../../components/DataTable.tsx'
import { Field } from '../../../components/Field.tsx'
import { Select } from '../../../components/Select.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { Tabs } from '../../../components/Tabs.tsx'
import { ApiError, apiPost } from '../../../lib/api-client.ts'
import { formatDateTime, formatDeadline } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import {
  blocked, enabled, payload, permitted, policyScope, previousPolicy, recommendation, redundantProfile, reportPath, unresolved,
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
  const { text, modules, modes, profiles, profileNotes, triggers, decisions, engines, problems, effect, metrics, statuses, networkChange, firewallStep } = operationLabels(locale)
  const goTo = useNavigate()
  const workspace = useRef<HTMLDivElement>(null)
  const [tab, selectTab] = useState('summary')
  const [module, selectModule] = useState('')
  const [expanded, setExpanded] = useState(false)
  const detailsId = useId()
  const scopeId = useId()
  const [prompt, setPrompt] = useState<Prompt | null>(null)
  // The operator's own request is already a decision: once the report holds it, its effect opens with one button.
  const [prepared, setPrepared] = useState<{ id: string; title: string } | null>(null)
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
  const pendingReviews = report.pending.filter(r => enabled(report, r.action))
  const scope = policyScope(report)
  const grants = report.policies.filter(p => p.granted)
  const mixed = text('Mixed', 'إعدادات مختلطة')
  const autonomy = text('Autonomy', 'مستوى التحكم')
  const currentProfile = scope && scope.profile !== 'custom' ? scope.profile : ''
  const suggestionRule = (action: string) => action === 'hermes-review'
    ? text('Reviews are off. Hermes will not read measurements or call the model.',
      'المراجعات متوقفة. لن يقرأ Hermes القياسات أو يستدعي النموذج.')
    : text('Hermes can recommend this action. It cannot be previewed, queued or run.',
      'يمكن أن يقترح Hermes هذا الإجراء فقط. لا يمكن معاينته أو طلب الموافقة عليه أو تنفيذه.')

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
      else if (key === 'expiresAt' || key === 'trafficAt' || key === 'performanceAt') value = time(n)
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
      {advice?.text ? <p dir="auto">{advice.text}</p>
        : <p>{advice?.problem ? problems[advice.problem] : text('Recommendation unavailable.', 'التوصية غير متاحة.')}</p>}
      {advice && !advice.problem && <p className="text-text-2">{advice.action && <>{identifier(advice.action)} · </>}{decisions[advice.decision]}</p>}
      {advice && <p className="text-text-2">{text('Provider', 'المزوّد')} <Bdi>{engines[advice.engine]}</Bdi></p>}
    </div>
  }
  function navigate(tab: 'policies' | 'approvals', module = '') {
    if (tab === 'policies') {
      selectModule(module)
      setExpanded(true)
    }
    selectTab(tab)
    setMessage('')
    requestAnimationFrame(() => workspace.current?.querySelector<HTMLElement>('[role="tab"][aria-selected="true"]')?.focus())
  }
  function runButton(p: Policy, title?: string) {
    const review = p.mode === 'approval'
    const request: Request = { kind: review ? 'preview' : 'run', policy: p }
    const label = title ?? (p.trigger === 'condition' && !review
      ? text('Run if eligible', 'تشغيل عند تحقق الشرط') : text('Run now', 'تشغيل الآن'))
    // A check only reads, so the click runs it. A change shows its effect once before it runs.
    return <Button disabled={inactive(request)} onClick={() => review || p.trigger === 'scheduled' ? void submit(request)
      : setPrompt({ request, title: label, description: effect(p.action) ?? '', target: p.action })}>{label}</Button>
  }
  function executePrompt(review: Review, title: string): Prompt {
    return {
      request: { kind: 'execute', review }, title, target: review.action, destructive: true,
      description: [impactText(review), ...facts(review.impact).map(f => f.label + ' ' + f.value),
        text('Expires', 'تنتهي المهلة'), deadline(review.expiresAt)].join(' '),
    }
  }
  function hermesPanel() {
    const policy = report.policies.find(p => p.action === 'hermes-review')
    const active = policy && enabled(report, policy.action)
    const last = active && report.history.find(e => e.action === policy.action && e.status !== 'policy')
    const advice = last ? recommendation(last, report.policies) : null
    const suggested = report.policies.find(p => p.action === advice?.action)
    const pending = active && pendingReviews.some(r => r.expiresAt > now && (r.action === policy.action || r.action === suggested?.action))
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
      {policy?.granted && policy.mode === 'suggestion' &&
        <p className="text-sm">{modes.suggestion} · {suggestionRule(policy.action)}</p>}
      {policy && active && <div className="space-y-2 text-sm text-text-2">
        <div className="flex flex-wrap items-center gap-2">
          <StatusBadge tone={ready ? 'ok' : 'warn'} label={
            ready ? text('AI provider connected', 'مزوّد الذكاء مربوط')
              : runtime?.state === 'blocked' ? text('Check the current review', 'تحقّق من المراجعة الحالية')
              : runtime?.state === 'revoked' ? text('Authorization unavailable', 'التفويض غير متاح')
              : text('No AI provider', 'لا يوجد مزوّد ذكاء')
          } />
          {ready && runtime.engine && <span>{text('Model', 'النموذج')} <Bdi>{runtime.engine.model}</Bdi></span>}
          {typeof sources === 'number' && Number.isSafeInteger(sources) && sources >= 0 &&
            <span>{text('Recent data sources', 'عدد مصادر البيانات الحديثة')} <Bdi>{sources}</Bdi></span>}
        </div>
        {ready ? <p>{policy.mode === 'automatic'
          ? text('Reviews run on schedule. Each action keeps its own policy.', 'تعمل المراجعات حسب الجدول. يخضع كل إجراء لسياسته.')
          : text('Reviews run when you ask. A permitted automatic action can run immediately.',
            'تعمل المراجعات عندما تطلبها. قد يُنفَّذ إجراء تلقائي مسموح به فورًا.')}</p>
          : <p>{runtime?.state === 'revoked'
            ? text('Check the granting administrator and the policy.', 'تحقّق من حساب المسؤول الذي منح التفويض ومن السياسة.')
            : runtime?.state === 'blocked' ? text('A review is open or its outcome is unconfirmed.', 'توجد مراجعة مفتوحة أو لم تتأكد نتيجتها.')
            : text('Add your provider key in Server assistant. The scheduled rules work without it.', 'أضف مفتاح المزوّد في مساعد الخادم. تعمل القواعد المجدولة بدونه.')}</p>}
        {ready && policy.mode === 'automatic' && typeof next === 'number' && Number.isSafeInteger(next) &&
          next > now && next <= now + 86400 && <p>{text('Eligible after', 'تُتاح المراجعة بعد')} <Bdi>{time(next)}</Bdi></p>}
      </div>}
      {last && (advice || last.status === 'completed') ? adviceText(advice)
        : <p className="text-sm text-text-2">
          {active && !last && text('No review recorded yet.', 'لم تُسجّل أي مراجعة حتى الآن.')}
          {' '}{text('Monitoring and the scheduled rules work without Hermes.', 'تعمل المراقبة والقواعد المجدولة بدون Hermes.')}
        </p>}
      {policy && <div className="flex flex-wrap gap-2">
        {ready && !pending && permitted(report, policy.action) && runButton(policy, text('Review now', 'مراجعة الآن'))}
        {active && runtime?.state === 'unavailable' &&
          <Button variant="primary" onClick={() => goTo('/whm/server/assistant')}>{text('Connect a provider', 'ربط مزوّد')}</Button>}
        <Button onClick={() => navigate('policies', policy.module)}>{text('Hermes policy', 'سياسة Hermes')}</Button>
        {suggested && <Button onClick={() => navigate('policies', suggested.module)}>{text('Review action policy', 'مراجعة سياسة الإجراء')}</Button>}
        {pending && <Button onClick={() => navigate('approvals')}>{text('View approvals', 'عرض الموافقات')}</Button>}
      </div>}
    </Card>
  }
  const proposalLabel = (enable: boolean) => enable
    ? text('Schedule proposals', 'جدولة الاقتراحات')
    : text('Pause proposals', 'إيقاف جدولة الاقتراحات')
  function openProfile(mode: Mode) {
    if (!scope || locked || mode === scope.profile || redundantProfile(scope, mode)) return
    setPrompt({
      request: { kind: 'policy', scope, mode },
      title: text('Apply to all', 'تطبيق على الكل'),
      description: [
        text(`Change from ${currentProfile ? profiles[currentProfile] : mixed} to ${profiles[mode]}.`,
          `تغيير مستوى التحكم من «${currentProfile ? profiles[currentProfile] : mixed}» إلى «${profiles[mode]}».`),
        profileNotes[mode],
        text(`This replaces individual exceptions across all granted actions (${grants.length}), including actions outside the current filter. It cancels affected approvals and pending Hermes reviews.`,
          `سيُطبّق التغيير على كل الإجراءات الممنوحة (${grants.length}) حتى لو لم تظهر في نتائج البحث. سيستبدل الاستثناءات الفردية ويُلغي طلبات الموافقة المتأثرة ومراجعات Hermes المعلّقة.`),
      ].join(' '),
      destructive: mode === 'automatic',
    })
  }
  function openPolicy(policy: Policy, mode: Mode, scheduleProposals?: boolean) {
    const proposalsOnly = mode === policy.mode && scheduleProposals !== undefined
    const proposalNote = scheduleProposals
      ? text('When the condition is met, a proposal enters the approval queue. You decide whether to run it.',
        'عند تحقّق الشرط، يُضاف اقتراح إلى قائمة الموافقات. أنت تقرّر إن كنت تريد تنفيذه.')
      : text('Scheduled checks will no longer queue this action. You can still request a review.',
        'لن تضيف الفحوص الدورية هذا الإجراء إلى قائمة الموافقات. يمكنك طلب مراجعته يدويًا.')
    const rule = mode === 'denied' ? text('This blocks further runs.', 'يمنع هذا أي تشغيل جديد.')
      : mode === 'suggestion' ? suggestionRule(policy.action)
      : mode === 'approval' && policy.trigger === 'condition' ? proposalNote
      : mode === 'approval' ? text('It runs when you run it, or when you approve a proposal.', 'يعمل عندما تشغّله أنت، أو عندما توافق على اقتراح.')
      : policy.trigger === 'request' ? text('Requests run without a queued approval.', 'تُنفّذ الطلبات دون انتظار موافقة.')
      : text('This action can run in the background without further approval.', 'قد يُنفّذ هذا الإجراء في الخلفية دون طلب موافقة أخرى.')
    setPrompt({
      request: { kind: 'policy', policy, mode, scheduleProposals },
      title: proposalsOnly ? proposalLabel(scheduleProposals) : text('Change policy', 'تغيير السياسة'),
      description: [
        proposalsOnly ? '' : text(`From ${modes[policy.mode]} to ${modes[mode]}.`, `من «${modes[policy.mode]}» إلى «${modes[mode]}».`),
        mode === 'suggestion' ? '' : effect(policy.action), rule,
        text('Changing the policy cancels related approvals and all pending Hermes reviews.',
          'يُلغي تغيير السياسة طلبات الموافقة المرتبطة بها وكل مراجعات Hermes المعلّقة.'),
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
    let requested: string | null = null
    try {
      const result = await apiPost<Record<string, unknown>>(reportPath + '/' + request.kind, body)
      switch (request.kind) {
        case 'policy':
          if ('scope' in request) {
            const { updated } = result
            if (result.mode !== request.mode || typeof updated !== 'number' || !Number.isSafeInteger(updated) ||
              updated < 1 || updated > Object.keys(request.scope.revisions).length) throw new Error()
            setMessage(text(`Policies updated · ${updated}`, `عدد السياسات التي حُدّثت · ${updated}`))
            break
          }
          if (result.action !== request.policy.action || result.mode !== request.mode ||
            result.revision !== request.policy.revision + 1 ||
            (request.mode === 'approval' && request.policy.trigger === 'condition' &&
              result.proposalsScheduled !== (request.scheduleProposals ?? false))) throw new Error()
          setMessage(text('Policy saved.', 'حُفظت السياسة.'))
          break
        case 'preview':
        case 'rollback':
          if (!result.preview || result.action !== (request.kind === 'preview' ? request.policy.action : request.entry.rollback)) throw new Error()
          requested = String(result.preview)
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
      if (requested) setPrepared({ id: requested, title: request.kind === 'rollback' ? text('Roll back', 'تراجع') : text('Run now', 'تشغيل الآن') })
    }
  }

  const policies = report.policies.filter(p => !module || p.module === module)
    .sort((a, b) => Number(b.granted) - Number(a.granted))
  const evaluate = text('Evaluate rules', 'تقييم القواعد')
  const policyTable = <div className="space-y-4">
    <Card className="space-y-4">
      <div className="grid min-w-0 items-start gap-4 md:grid-cols-[minmax(0,16rem)_minmax(0,1fr)]">
        <Field label={autonomy}>{({ id }) =>
          <Select id={id} ariaLabel={autonomy} ariaDescribedBy={scopeId} value={currentProfile}
            placeholder={scope ? mixed : grants.length ? text('Unknown', 'غير معروف') : text('No grants', 'لا توجد صلاحيات')}
            disabled={locked || !scope} onValueChange={value => openProfile(value as Mode)}
            options={Object.entries(profiles).map(([value, label]) => ({
              value, label, disabled: !!scope && redundantProfile(scope, value),
            }))} />
        }</Field>
        <div id={scopeId} className="min-w-0 space-y-2 wrap-anywhere text-sm text-text-2">
          {grants.length ? <>
            <p className="font-medium text-text">{text('Granted actions', 'عدد الإجراءات الممنوحة')} <Bdi>{grants.length}</Bdi></p>
            <p>{scope ? profileNotes[scope.profile] :
              text('Refresh to check the current level before changing it.', 'حدّث الصفحة للتحقّق من المستوى الحالي قبل تغييره.')}</p>
            {scope?.scheduledOnly && <p>{text(
              'Only scheduled checks are granted. Approval and suggestions would run the same checks as full autonomy.',
              'تقتصر الصلاحيات على الفحوص المجدولة. يعمل وضعا الموافقة والاقتراح هنا مثل القيادة الذاتية الكاملة.',
            )}</p>}
          </> : <p>{text('No operations granted on this server.', 'لم تُمنح أي صلاحيات تنفيذ على هذا الخادم.')}</p>}
        </div>
      </div>
      <div className="flex flex-wrap gap-2">
        <Button disabled={inactive({ kind: 'cycle' })} onClick={() => setPrompt({
          title: evaluate, request: { kind: 'cycle' }, description: text(
            'Evaluate rules across all modules. Eligible automatic actions can run immediately. Other matches can enter the approval queue.',
            'يقيّم القواعد في جميع الوحدات. قد تُنفّذ الإجراءات التلقائية المستوفية للشروط فورًا، وقد تنتظر إجراءات أخرى موافقتك.'),
        })}>{evaluate}</Button>
        <Button aria-expanded={expanded} aria-controls={detailsId} onClick={() => setExpanded(open => !open)}
          trailingIcon={expanded ? <ChevronUp className="size-4" /> : <ChevronDown className="size-4" />}>
          {text('Individual policies', 'سياسات الإجراءات')}
        </Button>
      </div>
    </Card>
    <div id={detailsId} hidden={!expanded} className="space-y-4">
      <DataTable<Policy> rows={policies} getRowId={p => p.action} scrollRegionLabel={policyTitle}
        getRowLabel={p => [modules[p.module], effect(p.action), modes[p.mode]].join(' ')}
        toolbarExtra={
          <Select value={module} onValueChange={selectModule} ariaLabel={text('Module', 'الوحدة')} className="sm:max-w-56"
            options={[{ value: '', label: text('All modules', 'كل الوحدات') },
              ...Object.entries(modules).map(([value, label]) => ({ value, label }))]} />
        }
        columns={[
          { id: 'action', header: text('Module and action', 'الوحدة والإجراء'), mobileRole: 'primary', className: 'md:min-w-44',
            cell: p => <><div className="font-medium">{modules[p.module]}</div>{identifier(p.action)}</> },
          { id: 'effect', header: text('Effect and timing', 'الأثر والتوقيت'), mobileRole: 'secondary',
            cell: p => <>{p.mode === 'suggestion' && p.action === 'hermes-review' ? null : effect(p.action)}<div className="text-sm text-text-2">
              {p.mode === 'suggestion' ? suggestionRule(p.action)
                : p.mode === 'denied' ? null
                : p.trigger === 'condition' && p.mode === 'approval' && typeof p.proposalsScheduled === 'boolean'
                ? p.proposalsScheduled
                  ? text('Proposals scheduled · Approval required', 'الاقتراحات مجدولة والتنفيذ بموافقتك')
                  : text('Proposals on request', 'الاقتراحات عند الطلب')
                : triggers[p.trigger === 'scheduled' && p.mode === 'approval' ? 'request' : p.trigger]}
            </div></> },
          { id: 'policy', header: text('Policy', 'السياسة'), mobileRole: 'metric',
            cell: p => p.granted ? <div className="w-32"><Select value={p.mode} ariaLabel={text('Policy for ', 'سياسة ') + p.action}
              className="[&>span]:whitespace-normal!"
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
  const approvals = <DataTable<Review> rows={pendingReviews} getRowId={r => r.preview} getRowLabel={r => r.action}
    scrollRegionLabel={queueTitle} searchable={pendingReviews.length > 10}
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
          <Button variant="primary" disabled={!effect(review.action) || inactive({ kind: 'execute', review })}
            onClick={() => setPrompt(executePrompt(review, approve))}>{approve}</Button>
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
        {e.action === 'hermes-review' && (e.status === 'completed' || e.advice) && adviceText(recommendation(e, report.policies))}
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
              ].join(' '),
            })}>{title}</Button>
          </div>
        }
        const previous = previousPolicy(report, entry)
        if (previous) return <Button disabled={locked} onClick={() => openPolicy(previous.policy, previous.mode, previous.scheduleProposals)}>
          {text('Restore policy', 'استعادة السياسة')}</Button>
        return entry.rollback && entry.rollback !== 'policy' &&
          <Button disabled={inactive({ kind: 'rollback', entry })} onClick={() => void submit({ kind: 'rollback', entry })}>
            {text('Roll back', 'تراجع')}</Button>
      } },
    ]} />

  const ready = prepared && report.pending.find(r => r.preview === prepared.id && payload(report, { kind: 'execute', review: r }, now))
  const shown = prompt ?? (ready ? executePrompt(ready, prepared.title) : null)
  return <div ref={workspace} className="space-y-4">
    {message && <p role="status">{message}</p>}
    <Tabs
      value={tab} onValueChange={value => { selectTab(value); setMessage('') }} items={[
      { value: 'summary', label: text('Summary', 'الملخص'), content: children(hermesPanel()) },
      { value: 'policies', label: policyTitle, content: policyTable },
      { value: 'approvals', label: queueTitle + (pendingReviews.length ? ' (' + pendingReviews.length + ')' : ''), content: approvals },
      { value: 'history', label: historyTitle, content: history },
    ]} />
    {shown && <ConfirmDialog open onOpenChange={open => { if (!open) { setPrompt(null); setPrepared(null) } }}
      title={shown.title} description={shown.description} targetLabel={shown.target}
      confirmLabel={shown.title} destructive={shown.destructive} onConfirm={() => submit(shown.request)} />}
  </div>
}
