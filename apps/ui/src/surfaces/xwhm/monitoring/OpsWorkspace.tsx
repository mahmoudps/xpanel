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
import './messages.ts'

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
  const { locale, t } = useI18n()
  const { modules, modes, profiles, profileNotes, triggers, decisions, engines, problems, effect, metrics, statuses, networkChange, firewallStep } = operationLabels(locale)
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
  const uncertain = t('xwhmMonitoring.opsWorkspace.outcomeUnconfirmedCheckHistoryJobs')
  const changed = t('xwhmMonitoring.opsWorkspace.actionNoLongerAvailableReview')
  const queueTitle = t('xwhmMonitoring.common.approvals')
  const historyTitle = t('xwhmMonitoring.opsWorkspace.history')
  const policyTitle = t('xwhmMonitoring.opsWorkspace.modulesPolicies')
  const pendingReviews = report.pending.filter(r => enabled(report, r.action))
  const scope = policyScope(report)
  const grants = report.policies.filter(p => p.granted)
  const mixed = t('xwhmMonitoring.opsWorkspace.mixed')
  const autonomy = t('xwhmMonitoring.opsWorkspace.autonomy')
  const currentProfile = scope && scope.profile !== 'custom' ? scope.profile : ''
  const suggestionRule = (action: string) => action === 'hermes-review'
    ? t('xwhmMonitoring.opsWorkspace.reviewsOffHermesNotRead')
    : t('xwhmMonitoring.opsWorkspace.hermesRecommendActionCannotPreviewed')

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
      {source ? <>{t('xwhmMonitoring.opsWorkspace.reversesChange')} <Bdi>{time(source.at)}</Bdi></>
        : t('xwhmMonitoring.opsWorkspace.rollback')}
    </div>
  }

  function facts(values: Impact) {
    return Object.entries(values ?? {}).flatMap(([key, n]) => {
      if (typeof n !== 'boolean' && !Number.isFinite(n)) return []
      const unit = key.endsWith('Percent') ? '%' : /Mi?B$/i.test(key) ? ' MiB' : ''
      let value = String(n) + unit
      if (typeof n === 'boolean' || key.endsWith('Sustained') || ['enabled', 'archive', 'removePrevious'].includes(key)) value = n ? t('common.yes') : t('common.no')
      else if (n === 0 && (key.endsWith('Limit') || ['webConnections', 'previousWebConnections', 'retentionDays'].includes(key))) value = t('xwhmMonitoring.opsWorkspace.unlimited')
      else if (n === 0 && ['pingPerSecond', 'newConnectionsPerSecond', 'newConnectionsBurst'].includes(key)) value = t('xwhmMonitoring.opsWorkspace.noNewLimit')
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
      <p className="font-medium">{t('xwhmMonitoring.opsWorkspace.modelRecommendation')}</p>
      {advice?.text ? <p dir="auto">{advice.text}</p>
        : <p>{advice?.problem ? problems[advice.problem] : t('xwhmMonitoring.opsWorkspace.recommendationUnavailable')}</p>}
      {advice && !advice.problem && <p className="text-text-2">{advice.action && <>{identifier(advice.action)} · </>}{decisions[advice.decision]}</p>}
      {advice && <p className="text-text-2">{t('xwhmMonitoring.opsWorkspace.provider')} <Bdi>{engines[advice.engine]}</Bdi></p>}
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
      ? t('xwhmMonitoring.opsWorkspace.runEligible') : t('xwhmMonitoring.common.runNow'))
    // A check only reads, so the click runs it. A change shows its effect once before it runs.
    return <Button disabled={inactive(request)} onClick={() => review || p.trigger === 'scheduled' ? void submit(request)
      : setPrompt({ request, title: label, description: effect(p.action) ?? '', target: p.action })}>{label}</Button>
  }
  function executePrompt(review: Review, title: string): Prompt {
    return {
      request: { kind: 'execute', review }, title, target: review.action, destructive: true,
      description: [impactText(review), ...facts(review.impact).map(f => f.label + ' ' + f.value),
        t('xwhmMonitoring.opsWorkspace.expires'), deadline(review.expiresAt)].join(' '),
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
    const label = !policy ? t('common.unknown') : !active ? t('common.disabled')
      : outcome ? outcome[1] : modes[policy.mode]
    return <Card role="region" aria-label="Hermes Agent" className="space-y-4">
      <div className="flex flex-wrap items-center gap-2">
        <h2 className="text-lg font-semibold"><Bdi>Hermes Agent</Bdi></h2>
        <StatusBadge label={label} tone={outcome ? outcome[0] : active ? 'info' : 'neutral'} />
        {last && <span className="text-sm text-text-2">{t('xwhmMonitoring.opsWorkspace.lastReview')} <Bdi>{time(last.at)}</Bdi></span>}
      </div>
      {policy?.granted && policy.mode === 'suggestion' &&
        <p className="text-sm">{modes.suggestion} · {suggestionRule(policy.action)}</p>}
      {policy && active && <div className="space-y-2 text-sm text-text-2">
        <div className="flex flex-wrap items-center gap-2">
          <StatusBadge tone={ready ? 'ok' : 'warn'} label={
            ready ? t('xwhmMonitoring.opsWorkspace.aiProviderConnected')
              : runtime?.state === 'blocked' ? t('xwhmMonitoring.opsWorkspace.checkCurrentReview')
              : runtime?.state === 'revoked' ? t('xwhmMonitoring.opsWorkspace.authorizationUnavailable')
              : t('xwhmMonitoring.opsWorkspace.noAiProvider')
          } />
          {ready && runtime.engine && <span>{t('xwhmMonitoring.opsWorkspace.model')} <Bdi>{runtime.engine.model}</Bdi></span>}
          {typeof sources === 'number' && Number.isSafeInteger(sources) && sources >= 0 &&
            <span>{t('xwhmMonitoring.opsWorkspace.recentDataSources')} <Bdi>{sources}</Bdi></span>}
        </div>
        {ready ? <p>{policy.mode === 'automatic'
          ? t('xwhmMonitoring.opsWorkspace.reviewsRunScheduleEachAction')
          : t('xwhmMonitoring.opsWorkspace.reviewsRunWhenAskPermitted')}</p>
          : <p>{runtime?.state === 'revoked'
            ? t('xwhmMonitoring.opsWorkspace.checkGrantingAdministratorPolicy')
            : runtime?.state === 'blocked' ? t('xwhmMonitoring.opsWorkspace.reviewOpenOutcomeUnconfirmed')
            : t('xwhmMonitoring.opsWorkspace.addProviderKeyServerAssistant')}</p>}
        {ready && policy.mode === 'automatic' && typeof next === 'number' && Number.isSafeInteger(next) &&
          next > now && next <= now + 86400 && <p>{t('xwhmMonitoring.opsWorkspace.eligibleAfter')} <Bdi>{time(next)}</Bdi></p>}
      </div>}
      {last && (advice || last.status === 'completed') ? adviceText(advice)
        : <p className="text-sm text-text-2">
          {active && !last && t('xwhmMonitoring.opsWorkspace.noReviewRecordedYet')}
          {' '}{t('xwhmMonitoring.opsWorkspace.monitoringScheduledRulesWorkWithout')}
        </p>}
      {policy && <div className="flex flex-wrap gap-2">
        {ready && !pending && permitted(report, policy.action) && runButton(policy, t('xwhmMonitoring.opsWorkspace.reviewNow'))}
        {active && runtime?.state === 'unavailable' &&
          <Button variant="primary" onClick={() => goTo('/whm/server/assistant')}>{t('xwhmMonitoring.opsWorkspace.connectProvider')}</Button>}
        <Button onClick={() => navigate('policies', policy.module)}>{t('xwhmMonitoring.opsWorkspace.hermesPolicy')}</Button>
        {suggested && <Button onClick={() => navigate('policies', suggested.module)}>{t('xwhmMonitoring.opsWorkspace.reviewActionPolicy')}</Button>}
        {pending && <Button onClick={() => navigate('approvals')}>{t('xwhmMonitoring.opsWorkspace.viewApprovals')}</Button>}
      </div>}
    </Card>
  }
  const proposalLabel = (enable: boolean) => enable
    ? t('xwhmMonitoring.opsWorkspace.scheduleProposals')
    : t('xwhmMonitoring.opsWorkspace.pauseProposals')
  function openProfile(mode: Mode) {
    if (!scope || locked || mode === scope.profile || redundantProfile(scope, mode)) return
    setPrompt({
      request: { kind: 'policy', scope, mode },
      title: t('xwhmMonitoring.opsWorkspace.applyAll'),
      description: [
        t('xwhmMonitoring.opsWorkspace.changeCurrentprofileProfiles', { currentProfile: currentProfile ? profiles[currentProfile] : mixed, profiles: profiles[mode] }),
        profileNotes[mode],
        t('xwhmMonitoring.opsWorkspace.replacesIndividualExceptionsAcrossAll', { grantsCount: grants.length }),
      ].join(' '),
      destructive: mode === 'automatic',
    })
  }
  function openPolicy(policy: Policy, mode: Mode, scheduleProposals?: boolean) {
    const proposalsOnly = mode === policy.mode && scheduleProposals !== undefined
    const proposalNote = scheduleProposals
      ? t('xwhmMonitoring.opsWorkspace.whenConditionMetProposalEnters')
      : t('xwhmMonitoring.opsWorkspace.scheduledChecksNoLongerQueue')
    const rule = mode === 'denied' ? t('xwhmMonitoring.opsWorkspace.blocksFurtherRuns')
      : mode === 'suggestion' ? suggestionRule(policy.action)
      : mode === 'approval' && policy.trigger === 'condition' ? proposalNote
      : mode === 'approval' ? t('xwhmMonitoring.opsWorkspace.runsWhenRunWhenApprove')
      : policy.trigger === 'request' ? t('xwhmMonitoring.opsWorkspace.requestsRunWithoutQueuedApproval')
      : t('xwhmMonitoring.opsWorkspace.actionRunBackgroundWithoutFurther')
    setPrompt({
      request: { kind: 'policy', policy, mode, scheduleProposals },
      title: proposalsOnly ? proposalLabel(scheduleProposals) : t('xwhmMonitoring.opsWorkspace.changePolicy'),
      description: [
        proposalsOnly ? '' : t('xwhmMonitoring.opsWorkspace.modesModes2', { modes: modes[policy.mode], modes2: modes[mode] }),
        mode === 'suggestion' ? '' : effect(policy.action), rule,
        t('xwhmMonitoring.opsWorkspace.changingPolicyCancelsRelatedApprovals'),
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
            setMessage(t('xwhmMonitoring.opsWorkspace.policiesUpdatedUpdated', { updated }))
            break
          }
          if (result.action !== request.policy.action || result.mode !== request.mode ||
            result.revision !== request.policy.revision + 1 ||
            (request.mode === 'approval' && request.policy.trigger === 'condition' &&
              result.proposalsScheduled !== (request.scheduleProposals ?? false))) throw new Error()
          setMessage(t('xwhmMonitoring.opsWorkspace.policySaved'))
          break
        case 'preview':
        case 'rollback':
          if (!result.preview || result.action !== (request.kind === 'preview' ? request.policy.action : request.entry.rollback)) throw new Error()
          requested = String(result.preview)
          break
        case 'acknowledge':
          if (result.status !== 'acknowledged') throw new Error()
          setMessage(t('xwhmMonitoring.opsWorkspace.anotherAttemptAllowedNoAction'))
          break
        case 'reject':
          if (result.status !== 'rejected') throw new Error()
          setMessage(t('xwhmMonitoring.opsWorkspace.requestRejected'))
          break
        case 'cycle': {
          const { queued, executed, unavailable } = result
          if (![queued, executed, unavailable].every(n => Number.isSafeInteger(n) && Number(n) >= 0)) throw new Error()
          setMessage(t('xwhmMonitoring.opsWorkspace.cycleResult', { queued: Number(queued), executed: Number(executed), unavailable: Number(unavailable) }))
          break
        }
        case 'run':
        case 'execute': {
          const action = request.kind === 'run' ? request.policy.action : request.review.action
          setMessage(result.status === 'completed' ? action === 'rebuild-index' ? t('xwhmMonitoring.opsWorkspace.indexRebuilt')
            : action === 'analyze-logs' ? t('xwhmMonitoring.opsWorkspace.reviewLogCoverageAlertsHistory')
            : action === 'hermes-review' ? t('xwhmMonitoring.opsWorkspace.hermesReviewCompleteCheckApprovals')
            : t('xwhmMonitoring.opsWorkspace.operationCompleted')
            : result.status === 'rolled-back' ? t('xwhmMonitoring.opsWorkspace.previousStateRestored')
            : result.status === 'accepted' ? t('xwhmMonitoring.opsWorkspace.requestAcceptedCheckJobStatus')
            : result.status === 'verify' ? networkChange(action) ? firewallStep : t('xwhmMonitoring.opsWorkspace.commandSentVerifyResult')
            : result.status === 'unavailable' ? t('xwhmMonitoring.opsWorkspace.operationUnavailableCheckEvidence')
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
      if (requested) setPrepared({ id: requested, title: request.kind === 'rollback' ? t('xwhmMonitoring.opsWorkspace.rollBack') : t('xwhmMonitoring.common.runNow') })
    }
  }

  const policies = report.policies.filter(p => !module || p.module === module)
    .sort((a, b) => Number(b.granted) - Number(a.granted))
  const evaluate = t('xwhmMonitoring.opsWorkspace.evaluateRules')
  const policyTable = <div className="space-y-4">
    <Card className="space-y-4">
      <div className="grid min-w-0 items-start gap-4 md:grid-cols-[minmax(0,16rem)_minmax(0,1fr)]">
        <Field label={autonomy}>{({ id }) =>
          <Select id={id} ariaLabel={autonomy} ariaDescribedBy={scopeId} value={currentProfile}
            placeholder={scope ? mixed : grants.length ? t('common.unknown') : t('xwhmMonitoring.opsWorkspace.noGrants')}
            disabled={locked || !scope} onValueChange={value => openProfile(value as Mode)}
            options={Object.entries(profiles).map(([value, label]) => ({
              value, label, disabled: !!scope && redundantProfile(scope, value),
            }))} />
        }</Field>
        <div id={scopeId} className="min-w-0 space-y-2 wrap-anywhere text-sm text-text-2">
          {grants.length ? <>
            <p className="font-medium text-text">{t('xwhmMonitoring.opsWorkspace.grantedActions')} <Bdi>{grants.length}</Bdi></p>
            <p>{scope ? profileNotes[scope.profile] :
              t('xwhmMonitoring.opsWorkspace.refreshCheckCurrentLevelBefore')}</p>
            {scope?.scheduledOnly && <p>{t('xwhmMonitoring.opsWorkspace.onlyScheduledChecksGrantedApproval')}</p>}
          </> : <p>{t('xwhmMonitoring.opsWorkspace.noOperationsGrantedServer')}</p>}
        </div>
      </div>
      <div className="flex flex-wrap gap-2">
        <Button disabled={inactive({ kind: 'cycle' })} onClick={() => setPrompt({
          title: evaluate, request: { kind: 'cycle' }, description: t('xwhmMonitoring.opsWorkspace.evaluateRulesAcrossAllModules'),
        })}>{evaluate}</Button>
        <Button aria-expanded={expanded} aria-controls={detailsId} onClick={() => setExpanded(open => !open)}
          trailingIcon={expanded ? <ChevronUp className="size-4" /> : <ChevronDown className="size-4" />}>
          {t('xwhmMonitoring.opsWorkspace.individualPolicies')}
        </Button>
      </div>
    </Card>
    <div id={detailsId} hidden={!expanded} className="space-y-4">
      <DataTable<Policy> rows={policies} getRowId={p => p.action} scrollRegionLabel={policyTitle}
        getRowLabel={p => [modules[p.module], effect(p.action), modes[p.mode]].join(' ')}
        toolbarExtra={
          <Select value={module} onValueChange={selectModule} ariaLabel={t('xwhmMonitoring.opsWorkspace.module')} className="sm:max-w-56"
            options={[{ value: '', label: t('xwhmMonitoring.opsWorkspace.allModules') },
              ...Object.entries(modules).map(([value, label]) => ({ value, label }))]} />
        }
        columns={[
          { id: 'action', header: t('xwhmMonitoring.opsWorkspace.moduleAction'), mobileRole: 'primary', className: 'md:min-w-44',
            cell: p => <><div className="font-medium">{modules[p.module]}</div>{identifier(p.action)}</> },
          { id: 'effect', header: t('xwhmMonitoring.opsWorkspace.effectTiming'), mobileRole: 'secondary',
            cell: p => <>{p.mode === 'suggestion' && p.action === 'hermes-review' ? null : effect(p.action)}<div className="text-sm text-text-2">
              {p.mode === 'suggestion' ? suggestionRule(p.action)
                : p.mode === 'denied' ? null
                : p.trigger === 'condition' && p.mode === 'approval' && typeof p.proposalsScheduled === 'boolean'
                ? p.proposalsScheduled
                  ? t('xwhmMonitoring.opsWorkspace.proposalsScheduledApprovalRequired')
                  : t('xwhmMonitoring.opsWorkspace.proposalsRequest')
                : triggers[p.trigger === 'scheduled' && p.mode === 'approval' ? 'request' : p.trigger]}
            </div></> },
          { id: 'policy', header: t('xwhmMonitoring.opsWorkspace.policy'), mobileRole: 'metric',
            cell: p => p.granted ? <div className="w-32"><Select value={p.mode} ariaLabel={t('xwhmMonitoring.opsWorkspace.policyFor', { action: p.action })}
              className="[&>span]:whitespace-normal!"
              disabled={locked || !effect(p.action)} onValueChange={value => openPolicy(p, value as Mode)}
              options={Object.entries(modes).map(([value, label]) => ({ value, label }))} /></div>
            : <StatusBadge label={t('xwhmMonitoring.opsWorkspace.notGranted')} /> },
          { id: 'run', header: t('xwhmMonitoring.opsWorkspace.execution'), mobileRole: 'actions', cell: p => {
            if (blocked(report, p.action)) return <Button onClick={() => selectTab('history')}>{t('xwhmMonitoring.opsWorkspace.reviewHistory')}</Button>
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
      <p className="text-sm text-text-2">{t('xwhmMonitoring.opsWorkspace.onlyActionsGrantedServerConfiguration')}</p>
    </div>
  </div>

  function impactText(r: Review) {
    if (!r.rollbackOf) return effect(r.action)
    if (r.action === 'flood-protect') return t('xwhmMonitoring.opsWorkspace.restoresPreviousWebLimitZero') + ' ' + firewallStep
    if (networkChange(r.action)) return t('xwhmMonitoring.opsWorkspace.restoresPreviousRatesOnlyPolicy') + ' ' + firewallStep
    if (r.action === 'quarantine-temp') return t('xwhmMonitoring.opsWorkspace.returnsFileTrashOriginalStaging')
    if (r.action === 'archive-logs') return t('xwhmMonitoring.opsWorkspace.restoresPreviousArchivePolicyExpiration')
    return t('xwhmMonitoring.opsWorkspace.restoresPreviousStateSetting')
  }
  const approvals = <DataTable<Review> rows={pendingReviews} getRowId={r => r.preview} getRowLabel={r => r.action}
    scrollRegionLabel={queueTitle} searchable={pendingReviews.length > 10}
    emptyTitle={t('xwhmMonitoring.opsWorkspace.noPendingApprovals')}
    emptyDescription={t('xwhmMonitoring.opsWorkspace.newRequestsAppearHereUntil')}
    columns={[
      { id: 'action', header: t('xwhmMonitoring.common.action'), mobileRole: 'primary', cell: r => <>
        {identifier(r.action)}
        {r.rollbackOf && rollbackNote(r.rollbackOf)}
      </> },
      { id: 'impact', header: t('xwhmMonitoring.opsWorkspace.impact'), mobileRole: 'secondary', cell: r => <>
        <p>{impactText(r)}</p>{evidence(r.impact)}
      </> },
      { id: 'expiry', header: t('xwhmMonitoring.opsWorkspace.deadline'), mobileRole: 'metric',
        cell: r => <div className="max-w-28 sm:max-w-none">
          <div className="text-sm">{t('xwhmMonitoring.opsWorkspace.expires')}</div><Bdi>{deadline(r.expiresAt)}</Bdi>
        </div> },
      { id: 'decision', header: t('xwhmMonitoring.opsWorkspace.decision'), mobileRole: 'actions', cell: review => {
        if (!review.canApprove) return t('xwhmMonitoring.opsWorkspace.viewOnly')
        if (review.expiresAt <= now) return t('xwhmMonitoring.common.expired')
        const approve = t('xwhmMonitoring.opsWorkspace.approveRun')
        const reject = t('xwhmMonitoring.opsWorkspace.reject')
        return <div className="flex flex-wrap gap-2">
          <Button variant="primary" disabled={!effect(review.action) || inactive({ kind: 'execute', review })}
            onClick={() => setPrompt(executePrompt(review, approve))}>{approve}</Button>
          <Button disabled={inactive({ kind: 'reject', review })} onClick={() => setPrompt({
            request: { kind: 'reject', review }, title: reject, target: review.action,
            description: t('xwhmMonitoring.opsWorkspace.rejectRequestWithoutRunning'),
          })}>{reject}</Button>
        </div>
      } },
    ]} />

  const history = <DataTable<Entry> rows={report.history} getRowId={r => r.id} getRowLabel={r => r.action}
    scrollRegionLabel={historyTitle} searchable={report.history.length > 10}
    emptyTitle={t('xwhmMonitoring.opsWorkspace.noHistoryYet')}
    emptyDescription={t('xwhmMonitoring.opsWorkspace.policyChangesOperationResultsAppear')}
    columns={[
      { id: 'action', header: t('xwhmMonitoring.opsWorkspace.actionTime'), mobileRole: 'primary', cell: e => <>
        {identifier(e.action)}<div className="text-sm text-text-2"><Bdi>{time(e.at)}</Bdi></div>
        {e.rollbackOf && rollbackNote(e.rollbackOf)}
      </> },
      { id: 'metrics', header: t('common.details'), mobileRole: 'secondary', cell: e => <>
        <span>{modes[e.mode as Mode]}</span>
        {e.action === 'analyze-logs' && (e.status === 'unavailable' || (e.status === 'completed' && e.metrics.windowMinutes === 60))
          ? <OpsLogReview locale={locale} entry={e} />
          : evidence(e.metrics)}
        {e.action === 'hermes-review' && (e.status === 'completed' || e.advice) && adviceText(recommendation(e, report.policies))}
        {networkChange(e.action) && unresolved(e) && <p className="text-sm">{firewallStep}</p>}
      </> },
      { id: 'status', header: t('xwhmMonitoring.common.outcome'), mobileRole: 'metric', cell: e => {
        if (e.action === 'analyze-logs' && e.status === 'completed' && e.metrics.windowMinutes === 60) {
          if (typeof e.metrics.alerts === 'number' && e.metrics.alerts > 0) {
            return <StatusBadge label={t('xwhmMonitoring.opsWorkspace.needsReview')} tone="warn" />
          }
          if (e.metrics.sourcesComplete !== 3) {
            return <StatusBadge label={t('xwhmMonitoring.opsWorkspace.partialResults')} tone="warn" />
          }
        }
        const [tone, label] = statuses[e.status] ?? ['warn', t('common.unknown')]
        return <StatusBadge label={label} tone={tone} />
      } },
      { id: 'review', header: t('xwhmMonitoring.opsWorkspace.review'), mobileRole: 'actions', cell: entry => {
        if (unresolved(entry)) {
          const request: Request = { kind: 'acknowledge', entry }
          const title = t('xwhmMonitoring.opsWorkspace.acknowledgeOutcome')
          return <div className="space-y-2">
            {networkChange(entry.action) && !report.simulation &&
              <Link to="/whm/security/flood" className="inline-flex min-h-11 items-center font-medium text-accent underline underline-offset-2">
                {t('xwhmMonitoring.opsWorkspace.reviewFloodProtection')}
              </Link>}
            <Button disabled={inactive(request)} onClick={() => setPrompt({
              request, title, target: entry.action,
              description: [
                t('xwhmMonitoring.opsWorkspace.iCheckedOutcomeExternallyAllow'),
                networkChange(entry.action) ? t('xwhmMonitoring.opsWorkspace.acknowledgeOnlyAfterConfirmationExpiry') : '',
              ].join(' '),
            })}>{title}</Button>
          </div>
        }
        const previous = previousPolicy(report, entry)
        if (previous) return <Button disabled={locked} onClick={() => openPolicy(previous.policy, previous.mode, previous.scheduleProposals)}>
          {t('xwhmMonitoring.opsWorkspace.restorePolicy')}</Button>
        return entry.rollback && entry.rollback !== 'policy' &&
          <Button disabled={inactive({ kind: 'rollback', entry })} onClick={() => void submit({ kind: 'rollback', entry })}>
            {t('xwhmMonitoring.opsWorkspace.rollBack')}</Button>
      } },
    ]} />

  const ready = prepared && report.pending.find(r => r.preview === prepared.id && payload(report, { kind: 'execute', review: r }, now))
  const shown = prompt ?? (ready ? executePrompt(ready, prepared.title) : null)
  return <div ref={workspace} className="space-y-4">
    {message && <p role="status">{message}</p>}
    <Tabs
      value={tab} onValueChange={value => { selectTab(value); setMessage('') }} items={[
      { value: 'summary', label: t('xwhmMonitoring.common.summary'), content: children(hermesPanel()) },
      { value: 'policies', label: policyTitle, content: policyTable },
      { value: 'approvals', label: queueTitle + (pendingReviews.length ? ' (' + pendingReviews.length + ')' : ''), content: approvals },
      { value: 'history', label: historyTitle, content: history },
    ]} />
    {shown && <ConfirmDialog open onOpenChange={open => { if (!open) { setPrompt(null); setPrepared(null) } }}
      title={shown.title} description={shown.description} targetLabel={shown.target}
      confirmLabel={shown.title} destructive={shown.destructive} onConfirm={() => submit(shown.request)} />}
  </div>
}
