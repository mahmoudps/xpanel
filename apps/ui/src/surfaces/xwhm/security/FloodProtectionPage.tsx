import { useEffect, useMemo, useRef, useState } from 'react'
import { CheckCircle2, RefreshCw, RotateCcw, ShieldCheck } from 'lucide-react'
import {
  Bdi, Button, Card, CardBody, CardFooter, Dialog, Field, Form, Input, LiveFormNotice, RunningBadge, StatusBadge, Switch,
  useToast,
} from '../../../components/index.ts'
import { apiGet } from '../../../lib/api-client.ts'
import { formatDeadline } from '../../../lib/formatters.ts'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import { confirmChange, useConfirmationWindow } from './firewall-confirmation.ts'
import {
  floodDraft, floodPath, floodRunning, hasFloodState, limitNames, needsNetworkReview, requestFloodChange, validateLimits,
  trafficChange, type Adjustment, type FloodChange, type FloodPolicy, type FloodResponse, type LimitName,
} from './flood-policy.ts'
import { describeApiError, useSecurityText } from './i18n.ts'
import { SecurityPageShell } from './shared.tsx'
import { TrafficEvidence } from './TrafficEvidence.tsx'
import type { WorkspacePageProps } from './types.ts'
import './messages.ts'

interface Review {
  change: FloodChange
  proposed: FloodResponse
}

export function FloodProtectionPage(props: WorkspacePageProps) {
  const { locale, t, formatNum, formatDur } = useSecurityText()
  const { pushToast } = useToast()
  const unavailable = t('xwhmSecurity.floodProtection.couldNotVerifyCurrentFlood')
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
    pingPerSecond: t('xwhmSecurity.floodProtection.icmpEchoRequestsPerSecond'),
    udpPacketsPerSecond: t('xwhmSecurity.floodProtection.udpPacketsPerSecond'),
    connectionsPerAddress: t('xwhmSecurity.floodProtection.concurrentTcpConnections'),
    newConnectionsPerSecond: t('xwhmSecurity.floodProtection.newTcpConnectionsPerSecond'),
    newConnectionsBurst: t('xwhmSecurity.floodProtection.extraTcpConnectionsBurst'),
    webConnectionsPerAddress: t('xwhmSecurity.floodProtection.concurrentWebConnections'),
    webRequestsPerSecond: t('xwhmSecurity.floodProtection.webRequestsPerSecond'),
    webRequestBurst: t('xwhmSecurity.floodProtection.extraRequestsBurst'),
  }
  const errorsText = {
    range: t('xwhmSecurity.floodProtection.enterWholeNumber1100000'),
    burst: t('xwhmSecurity.floodProtection.enterWholeNumber0100000'),
    rate: t('xwhmSecurity.floodProtection.setRatePerSecondEnable'),
  }
  const display = (limits: FloodPolicy, key: LimitName) => {
    if (!limits.enabled) return t('xwhmSecurity.floodProtection.off')
    return limits[key] === null ? t('xwhmSecurity.floodProtection.noLimit') : <Bdi>{formatNum(limits[key])}</Bdi>
  }
  const warning = t('xwhmSecurity.floodProtection.peopleBehindProxyNatMay')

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

  const uncertain = t('xwhmSecurity.floodProtection.outcomeCouldNotVerifiedCheck')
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
        pushToast({ tone: 'ok', title: t('xwhmSecurity.floodProtection.floodLimitsConfirmed') })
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
              {t('xwhmSecurity.floodProtection.configuredLimit')} {display(data.effective, key)}
            </span>}
          </>
        )}
      </Field>
    )
  }
  const currentReview = review && data && !stale && !pending && review.change.expectedRevision === data.revision ? review : null
  const expired = currentReview && data && !sameProposal(currentReview.change, data, now)
  const status = !data || stale ? t('xwhmSecurity.common.unverified')
    : pending?.kind === 'flood' ? t('xwhmSecurity.floodProtection.awaitingConfirmation')
    : null
  const reviewLabel = t('xwhmSecurity.floodProtection.reviewChanges')
  return (
    <SecurityPageShell
      {...props}
      statusPill={!data || status
        ? <StatusBadge tone="warn" label={status ?? unavailable} />
        : <RunningBadge
            state={floodRunning(data)}
            running={t('xwhmSecurity.floodProtection.enabled')}
            off={t('xwhmSecurity.floodProtection.disabled')}
          />}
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
          label: t('xwhmSecurity.floodProtection.reviewDefaults'),
          icon: <RotateCcw className="size-4" aria-hidden="true" />,
          disabled: locked,
          onSelect: () => void preview(true),
        },
        {
          id: 'refresh',
          label: t('common.refresh'),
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
              ? t('xwhmSecurity.floodProtection.firewallRuleChangeNeedsConfirmation')
              : canConfirm ? t('xwhmSecurity.floodProtection.checkAccessPanelHostedSites') : notice}</p>
            <p data-ds-ts="true">
              {t('xwhmSecurity.floodProtection.automaticRollbackUnlessConfirmed')} <Bdi>{formatDeadline(pending.deadline, locale)}</Bdi>
            </p>
          </div>
          {pending.kind === 'rules' ? (
            <a className="ds-btn ds-btn--secondary" href="/whm/security/firewall">{t('xwhmSecurity.floodProtection.reviewFirewallRules')}</a>
          ) : canConfirm && (
            <Button variant="primary" loading={busy} onClick={() => void confirm()} leadingIcon={<CheckCircle2 className="size-4" />}>
              {t('xwhmSecurity.common.confirmConnectivity')}
            </Button>
          )}
        </div>
      )}
      {data && (
        <Form onSubmit={event => { event.preventDefault(); void preview(false) }}>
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
                  label={t('xwhmSecurity.floodProtection.enableFloodProtection')}
                  description={t('xwhmSecurity.floodProtection.limitsApplyPerSourceAddress')}
                />
                <Switch
                  checked={form.values.adaptive}
                  disabled={locked}
                  onCheckedChange={value => form.set('adaptive', value)}
                  label={t('xwhmSecurity.floodProtection.adaptiveLimits')}
                  description={t('xwhmSecurity.floodProtection.useServerDefaultsEmptyFields')}
                />
              </div>

              {noLimits && touched.length === limitNames.length && (
                <p role="alert" className="text-[14px] text-bad">
                  {t('xwhmSecurity.floodProtection.setLimitEnableAdaptiveLimits')}
                </p>
              )}
              <fieldset className="min-w-0 space-y-4">
                <legend className="font-semibold">{t('xwhmSecurity.floodProtection.networkTransportL3L4')}</legend>
                {!stale && needsNetworkReview(data) && (
                  <p className="text-sm font-medium" role="status">{t('xwhmSecurity.floodProtection.someSavedNetworkLimitsInactive')}</p>
                )}
                <p className="text-[13px] text-muted">{t('xwhmSecurity.floodProtection.icmpEchoUdpPorts53')}</p>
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
                <legend className="font-semibold">{t('xwhmSecurity.floodProtection.hostedWebsitesL7')}</legend>
                <p className="text-[13px] text-muted">{t('xwhmSecurity.floodProtection.nginxReturnsHttp429Excess')}</p>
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
        </Form>
      )}

      <Dialog
        open={Boolean(currentReview)}
        onOpenChange={open => { if (!open && !busy) setReview(null) }}
        title={currentReview?.change.policy ? t('xwhmSecurity.floodProtection.reviewFloodLimits') : t('xwhmSecurity.floodProtection.restoreServerDefaults')}
        description={warning}
        footer={
          <>
            <Button disabled={busy} onClick={() => setReview(null)}>{t('common.cancel')}</Button>
            <Button variant="primary" loading={busy} disabled={!currentReview || !!expired} onClick={() => void apply()}>
              {t('xwhmSecurity.floodProtection.applyChange')}
            </Button>
          </>
        }
      >
        {currentReview && data && (
          <div className="space-y-4">
            {expired && <p role="alert" className="text-sm text-bad">{t('xwhmSecurity.floodProtection.trafficChangedSampleExpiredClose')}</p>}
            <p className="text-[14px]">{t('xwhmSecurity.floodProtection.confirmConnectivityXwhmSessionWithin', { duration: formatDur(currentReview.proposed.confirmWindowSeconds) })}</p>
            <p className="font-medium">{!currentReview.proposed.effective.enabled
              ? t('xwhmSecurity.floodProtection.protectionOff')
              : currentReview.proposed.effective.adaptive
                ? t('xwhmSecurity.floodProtection.protectionUseAdaptiveLimits')
                : t('xwhmSecurity.floodProtection.protectionUseCustomLimitsOnly')}</p>
            <dl className="grid gap-4 sm:grid-cols-2">
              {limitNames.map(key => (
                <div key={key} className="grid gap-2 text-[13px]">
                  <dt className="font-semibold">{labels[key]}</dt>
                  <dd>{t('xwhmSecurity.floodProtection.current')} {display(data.effective, key)} · {t('xwhmSecurity.floodProtection.proposed')} {display(currentReview.proposed.effective, key)}</dd>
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
