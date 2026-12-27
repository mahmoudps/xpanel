import { Check, CheckCheck, Play } from 'lucide-react'
import { Fragment, useMemo, useState, type ReactNode } from 'react'
import { Bdi, DateCell } from '../../components/Bdi.tsx'
import { Button } from '../../components/Button.tsx'
import { DataTable, type DataTableColumn, type RowAction } from '../../components/DataTable.tsx'
import { Drawer } from '../../components/Drawer.tsx'
import { Select } from '../../components/Select.tsx'
import { StatusBadge } from '../../components/StatusBadge.tsx'
import { useToast } from '../../components/Toast.tsx'
import { ApiError, apiGet, apiPost } from '../../lib/api-client.ts'
import { formatDateTime, formatNumber } from '../../lib/formatters.ts'
import { useI18n } from '../../lib/i18n.tsx'
import { ruleTitle, severityTone, stateTone } from './labels.ts'
import type { AlertingScope, AlertItem, AlertsView } from './types.ts'

type Filter = 'open' | 'resolved' | 'all'

export function InboxTab({ base, scope, view, onChanged }: {
  readonly base: string
  readonly scope: AlertingScope
  readonly view: AlertsView
  readonly onChanged: () => void
}) {
  const { locale, t } = useI18n()
  const { pushToast } = useToast()
  const [filter, setFilter] = useState<Filter>('open')
  const [selectedId, setSelectedId] = useState<string | null>(null)
  const [busy, setBusy] = useState<string | null>(null)

  const rows = useMemo(() => view.alerts.filter(a =>
    filter === 'all' || (filter === 'open' ? a.state !== 'resolved' : a.state === 'resolved')), [filter, view.alerts])
  const selected = view.alerts.find(a => a.id === selectedId) ?? null

  const act = async (alert: AlertItem, action: 'acknowledge' | 'resolve') => {
    setBusy(`${alert.id}:${action}`)
    try {
      await apiPost(`${base}/alerts/${encodeURIComponent(alert.id)}/${action}`)
      pushToast({ tone: 'ok', title: t(action === 'acknowledge' ? 'alerting.inbox.acknowledgedToast' : 'alerting.inbox.resolvedToast') })
      onChanged()
    } catch (err) {
      pushToast({
        tone: err instanceof ApiError && err.unknownOutcome ? 'warn' : 'bad',
        title: t('alerting.inbox.actionFailed'),
        description: err instanceof ApiError ? err.message : t('states.errorDefaultBody'),
      })
    } finally {
      setBusy(null)
    }
  }

  // The subject names what stopped as its log is named: `app:shop`, `container:redis`.
  const start = async (alert: AlertItem) => {
    const [kind, name] = alert.subject.split(':')
    setBusy(`${alert.id}:start`)
    try {
      const { revision } = await apiGet<{ revision: string }>('/api/account/runtime')
      await apiPost('/api/account/runtime', { op: `${kind}.start`, expectedRevision: revision, name })
      pushToast({ tone: 'ok', title: t('alerting.inbox.startedToast'), description: t('alerting.inbox.startedBody') })
      onChanged()
    } catch (err) {
      pushToast({
        tone: err instanceof ApiError && err.unknownOutcome ? 'warn' : 'bad',
        title: t('alerting.inbox.startFailed'),
        description: err instanceof ApiError ? err.message : t('states.errorDefaultBody'),
      })
    } finally {
      setBusy(null)
    }
  }

  const rowActions: readonly RowAction<AlertItem>[] = [
    {
      id: 'start',
      action: a => scope === 'account' && a.rule === 'account-app' && a.state !== 'resolved' && (
        <Button size="sm" leadingIcon={<Play className="size-4" aria-hidden="true" />}
          loading={busy === `${a.id}:start`} disabled={busy !== null}
          onClick={() => void start(a)}>
          {t('alerting.inbox.start')}
        </Button>
      ),
    },
    {
      id: 'acknowledge',
      action: a => a.state === 'firing' && (
        <Button size="sm" variant="secondary" leadingIcon={<Check className="size-4" aria-hidden="true" />}
          loading={busy === `${a.id}:acknowledge`} disabled={busy !== null}
          onClick={() => void act(a, 'acknowledge')}>
          {t('alerting.inbox.acknowledge')}
        </Button>
      ),
    },
    {
      id: 'resolve',
      action: a => a.state !== 'resolved' && (
        <Button size="sm" variant="ghost" leadingIcon={<CheckCheck className="size-4" aria-hidden="true" />}
          loading={busy === `${a.id}:resolve`} disabled={busy !== null}
          onClick={() => void act(a, 'resolve')}>
          {t('alerting.inbox.resolve')}
        </Button>
      ),
    },
  ]

  const columns: DataTableColumn<AlertItem>[] = [
    {
      id: 'alert',
      header: t('alerting.inbox.colAlert'),
      mobileRole: 'primary',
      sortValue: a => ruleTitle(t, a.rule),
      cell: a => (
        <div className="flex min-w-0 flex-col gap-1">
          <button type="button" className="text-start font-medium underline-offset-2 hover:underline focus-visible:underline max-sm:-my-3 max-sm:py-3"
            onClick={() => setSelectedId(a.id)}>
            {ruleTitle(t, a.rule)}
          </button>
          <span className="text-sm text-muted">
            {a.account ? <Bdi>{a.account.username}</Bdi> : null}
            {a.account && a.subject ? ' · ' : null}
            {a.subject ? <Bdi>{a.subject}</Bdi> : null}
          </span>
        </div>
      ),
    },
    {
      id: 'severity',
      header: t('alerting.inbox.colSeverity'),
      mobileRole: 'secondary',
      sortValue: a => ['info', 'warning', 'critical'].indexOf(a.severity),
      cell: a => <StatusBadge tone={severityTone[a.severity]} label={t(`alerting.severity.${a.severity}`)} />,
    },
    {
      id: 'state',
      header: t('alerting.inbox.colState'),
      sortValue: a => a.state,
      cell: a => <StatusBadge tone={stateTone[a.state]} label={t(`alerting.state.${a.state}`)} />,
    },
    {
      id: 'count',
      header: t('alerting.inbox.colCount'),
      numeric: true,
      align: 'end',
      mobileRole: 'metric',
      sortValue: a => a.count,
      cell: a => formatNumber(a.count, locale),
    },
    {
      id: 'lastSeen',
      header: t('alerting.inbox.colLastSeen'),
      sortValue: a => a.lastSeenAt,
      cell: a => <DateCell>{formatDateTime(a.lastSeenAt, locale)}</DateCell>,
    },
  ]

  const filters = [
    { value: 'open', label: t('alerting.inbox.filterOpen') },
    { value: 'resolved', label: t('alerting.inbox.filterResolved') },
    { value: 'all', label: t('alerting.inbox.filterAll') },
  ]

  return (
    <>
      <DataTable
        rows={rows}
        columns={columns}
        rowActions={rowActions}
        getRowId={a => a.id}
        getRowLabel={a => ruleTitle(t, a.rule)}
        searchable
        searchPlaceholder={t('alerting.inbox.search')}
        searchMatcher={(a, q) => [ruleTitle(t, a.rule), a.subject, a.account?.username ?? '']
          .some(s => s.toLowerCase().includes(q.toLowerCase()))}
        toolbarExtra={
          <Select value={filter} onValueChange={v => setFilter(v as Filter)} options={filters}
            ariaLabel={t('alerting.inbox.filterLabel')} />
        }
        scrollRegionLabel={t('alerting.tabs.inbox')}
        emptyTitle={t(filter === 'open' ? 'alerting.inbox.emptyOpenTitle' : 'alerting.inbox.emptyTitle')}
        emptyDescription={t(filter === 'open' ? 'alerting.inbox.emptyOpenBody' : 'alerting.inbox.emptyBody')}
      />
      <Drawer
        open={selected !== null}
        onOpenChange={open => { if (!open) setSelectedId(null) }}
        title={selected ? ruleTitle(t, selected.rule) : ''}
        description={selected ? t(`alerting.category.${selected.category}`) : undefined}
        footer={selected && selected.state !== 'resolved' ? rowActions.map(({ id, action }) => <Fragment key={id}>{action(selected)}</Fragment>) : undefined}
      >
        {selected ? <AlertDetail alert={selected} /> : null}
      </Drawer>
    </>
  )
}

function AlertDetail({ alert }: { readonly alert: AlertItem }) {
  const { locale, t } = useI18n()
  const at = (v: string | null) => v ? <Bdi>{formatDateTime(v, locale)}</Bdi> : '—'
  const facts: { readonly id: string; readonly label: string; readonly value: ReactNode }[] = [
    { id: 'severity', label: t('alerting.inbox.colSeverity'), value: <StatusBadge tone={severityTone[alert.severity]} label={t(`alerting.severity.${alert.severity}`)} /> },
    { id: 'state', label: t('alerting.inbox.colState'), value: <StatusBadge tone={stateTone[alert.state]} label={t(`alerting.state.${alert.state}`)} /> },
    { id: 'opened', label: t('alerting.detail.opened'), value: at(alert.openedAt) },
    { id: 'lastSeen', label: t('alerting.inbox.colLastSeen'), value: at(alert.lastSeenAt) },
    { id: 'count', label: t('alerting.inbox.colCount'), value: formatNumber(alert.count, locale) },
  ]
  if (alert.account) facts.push({ id: 'account', label: t('alerting.detail.account'), value: <Bdi>{alert.account.username}</Bdi> })
  if (alert.subject) facts.push({ id: 'subject', label: t('alerting.detail.subject'), value: <Bdi>{alert.subject}</Bdi> })
  if (alert.value !== null) {
    facts.push({ id: 'value', label: t('alerting.detail.measured'), value: <Bdi>{formatNumber(alert.value, locale)}</Bdi> })
  }
  if (alert.threshold !== null) {
    facts.push({ id: 'threshold', label: t('alerting.detail.threshold'), value: <Bdi>{formatNumber(alert.threshold, locale)}</Bdi> })
  }
  return (
    <div className="flex flex-col gap-6">
      <dl className="grid grid-cols-1 gap-4 sm:grid-cols-2">
        {facts.map(f => (
          <div key={f.id} className="flex flex-col gap-2">
            <dt className="text-sm text-muted">{f.label}</dt>
            <dd>{f.value}</dd>
          </div>
        ))}
      </dl>
      {alert.matches.length > 0 ? (
        <section className="flex flex-col gap-2" aria-labelledby="alert-matches">
          <h3 id="alert-matches" className="text-sm font-semibold">{t('alerting.detail.matches')}</h3>
          <ul className="flex flex-wrap gap-2">
            {alert.matches.map(m => (
              <li key={m}><code className="ds-badge"><Bdi>{m}</Bdi></code></li>
            ))}
          </ul>
        </section>
      ) : null}
      {alert.evidence ? (
        <section className="flex flex-col gap-2" aria-labelledby="alert-evidence">
          <h3 id="alert-evidence" className="text-sm font-semibold">{t('alerting.detail.evidence')}</h3>
          <p className="break-words"><Bdi>{alert.evidence}</Bdi></p>
        </section>
      ) : null}
      <ul className="flex flex-col gap-2 text-sm text-muted">
        {alert.acknowledgedAt ? (
          <li>{t('alerting.detail.acknowledgedBy', { at: formatDateTime(alert.acknowledgedAt, locale), by: alert.acknowledgedBy ?? '—' })}</li>
        ) : null}
        {alert.resolvedAt ? (
          <li>{t('alerting.detail.resolvedBy', { at: formatDateTime(alert.resolvedAt, locale), by: alert.resolvedBy === 'auto' ? t('alerting.detail.auto') : alert.resolvedBy ?? '—' })}</li>
        ) : null}
        {alert.reopened > 0 ? <li>{t('alerting.detail.reopened', { count: alert.reopened })}</li> : null}
      </ul>
      <p className="text-sm text-muted">
        {t('alerting.detail.id')} <Bdi><code>{alert.id}</code></Bdi>
      </p>
    </div>
  )
}
