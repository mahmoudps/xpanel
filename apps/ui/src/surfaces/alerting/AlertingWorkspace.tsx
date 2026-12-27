import { Play } from 'lucide-react'
import { useState } from 'react'
import { Bdi } from '../../components/Bdi.tsx'
import { ErrorState } from '../../components/ErrorState.tsx'
import { LiveReadState } from '../../components/LiveReadState.tsx'
import { PageHeader } from '../../components/PageHeader.tsx'
import type { BreadcrumbItem } from '../../components/PageHeader.tsx'
import { Skeleton, TableSkeleton } from '../../components/Skeleton.tsx'
import { StatusBadge } from '../../components/StatusBadge.tsx'
import { Tabs } from '../../components/Tabs.tsx'
import { useToast } from '../../components/Toast.tsx'
import { ApiError, apiGet, apiPost } from '../../lib/api-client.ts'
import { formatDateTime, formatNumber } from '../../lib/formatters.ts'
import { useI18n } from '../../lib/i18n.tsx'
import { useLiveResource } from '../../lib/live-resource.ts'
import { ChannelsTab } from './ChannelsTab.tsx'
import { DeliveriesTab } from './DeliveriesTab.tsx'
import { InboxTab } from './InboxTab.tsx'
import { QuietHoursTab } from './QuietHoursTab.tsx'
import { RulesTab } from './RulesTab.tsx'
import type { AlertingScope, AlertPolicy, AlertsView, ChannelsView, DeliveriesView, RulesView } from './types.ts'

interface Workspace {
  readonly alerts: AlertsView
  readonly rules: RulesView
  readonly policy: AlertPolicy
  readonly channels: ChannelsView
  readonly deliveries: DeliveriesView
}

/** The one alerting screen: xWHM shows it to root and resellers, xPanel to account owners. */
export function AlertingWorkspace({ scope, title, breadcrumbs }: {
  readonly scope: AlertingScope
  readonly title: string
  readonly breadcrumbs: readonly BreadcrumbItem[]
}) {
  const { locale, t } = useI18n()
  const { pushToast } = useToast()
  const base = scope === 'account' ? '/api/account/alerting' : '/api/alerting'
  const [tab, setTab] = useState('inbox')
  const [evaluating, setEvaluating] = useState(false)

  const { data, loading, error, stale, reload } = useLiveResource<Workspace>(async () => {
    const [alerts, rules, policy, channels, deliveries] = await Promise.all([
      apiGet<AlertsView>(`${base}/alerts`),
      apiGet<RulesView>(`${base}/rules`),
      apiGet<{ policy: AlertPolicy }>(`${base}/policy`),
      apiGet<ChannelsView>(`${base}/channels`),
      apiGet<DeliveriesView>(`${base}/deliveries`),
    ])
    return { alerts, rules, policy: policy.policy, channels, deliveries }
  }, { topics: ['alert.changed'], deps: [base] })

  const changed = () => { void reload() }

  const evaluate = async () => {
    setEvaluating(true)
    try {
      await apiPost(`${base}/evaluate`)
      pushToast({ tone: 'ok', title: t('alerting.evaluated') })
      await reload()
    } catch (err) {
      pushToast({
        tone: err instanceof ApiError && err.unknownOutcome ? 'warn' : 'bad',
        title: t('alerting.evaluateFailed'),
        description: err instanceof ApiError ? err.message : t('states.errorDefaultBody'),
      })
    } finally {
      setEvaluating(false)
    }
  }

  // The state sits on the title row, so the inbox table starts on the first screen.
  const ready = data?.channels.channels.filter(c => c.enabled && c.configured).length ?? 0
  const header = (
    <PageHeader
      title={title}
      breadcrumbs={breadcrumbs}
      statusPill={data ? (
        <>
          <LiveReadState state="verified" />
          {ready === 0 ? <StatusBadge tone="warn" label={t('alerting.noChannel')} /> : null}
          <span className="text-[13px] leading-(--ds-lh-13) text-text-2">
            {data.alerts.evaluatedAt
              ? <>{t('alerting.lastCheck')} <Bdi>{formatDateTime(data.alerts.evaluatedAt, locale)}</Bdi></>
              : t('alerting.notChecked')}
          </span>
        </>
      ) : error ? <LiveReadState state="unavailable" /> : undefined}
      primaryAction={data?.rules.editable ? {
        label: t('alerting.evaluate'),
        icon: <Play className="size-4" aria-hidden="true" />,
        disabled: evaluating,
        onClick: () => { void evaluate() },
      } : undefined}
    />
  )

  if (loading && !data) {
    return (
      <div className="space-y-4">
        {header}
        <Skeleton heightClass="h-24" />
        <TableSkeleton rows={6} />
      </div>
    )
  }
  if (!data) {
    return (
      <div className="space-y-4">
        {header}
        <ErrorState title={t('alerting.loadFailed')} message={error?.message ?? t('states.errorDefaultBody')}
          unknownOutcome={error instanceof ApiError && error.unknownOutcome} onRetry={changed} />
      </div>
    )
  }

  return (
    <div className="space-y-4">
      {header}
      {stale ? <ErrorState tone="warn" title={t('alerting.staleTitle')} message={t('alerting.staleBody')} onRetry={changed} /> : null}
      <Tabs
        value={tab}
        onValueChange={setTab}
        items={[
          {
            value: 'inbox',
            label: t('alerting.tabs.inboxCount', { count: formatNumber(data.alerts.counts.firing + data.alerts.counts.acknowledged, locale) }),
            content: <InboxTab base={base} scope={scope} view={data.alerts} onChanged={changed} />,
          },
          { value: 'rules', label: t('alerting.tabs.rules'), content: <RulesTab base={base} view={data.rules} onChanged={changed} /> },
          {
            value: 'channels',
            label: t('alerting.tabs.channels'),
            content: <ChannelsTab base={base} scope={scope} view={data.channels} onChanged={changed} />,
          },
          { value: 'deliveries', label: t('alerting.tabs.deliveries'), content: <DeliveriesTab view={data.deliveries} /> },
          {
            value: 'quiet',
            label: t('alerting.tabs.quiet'),
            content: <QuietHoursTab base={base} scope={scope} policy={data.policy} catalog={data.rules.catalog} onChanged={changed} />,
          },
        ]}
      />
    </div>
  )
}
