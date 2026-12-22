import { RefreshCw, ShieldAlert, Wrench } from 'lucide-react'
import { useMemo, useState } from 'react'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { Card, CardBody, CardHeader } from '../../../components/Card.tsx'
import { ConfirmDialog } from '../../../components/ConfirmDialog.tsx'
import { DataTable, type DataTableColumn } from '../../../components/DataTable.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { Field } from '../../../components/Field.tsx'
import { Input } from '../../../components/Input.tsx'
import { LiveFormNotice } from '../../../components/LiveFormNotice.tsx'
import { LiveReadState } from '../../../components/LiveReadState.tsx'
import { PageHeader } from '../../../components/PageHeader.tsx'
import { Select } from '../../../components/Select.tsx'
import { TableSkeleton } from '../../../components/Skeleton.tsx'
import { StatStrip, type StatItem } from '../../../components/StatStrip.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { Tabs } from '../../../components/Tabs.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { apiGet, apiPost, apiPut } from '../../../lib/api-client.ts'
import { formatBytes, formatDuration, formatNumber, toAsciiDigits } from '../../../lib/formatters.ts'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import type { CapabilityState } from '../../../lib/types.ts'
import {
  ApiErrorBanner,
  DriftBadge,
  FactGrid,
  parseActionFailure,
  parseApiFailure,
  stateTone,
  Tech,
  TimestampCell,
  useWhmPageMeta,
  type ParsedApiFailure,
  type WorkspacePageProps,
} from './shared.tsx'
import { stateLabel } from '../../../lib/state-labels.ts'
import { translate } from '../../../lib/i18n.tsx'
import './messages.ts'

interface OverviewAccountRow {
  readonly account: string
  readonly owner: string | null
  readonly status: string
  readonly databases: number
  readonly trashedDatabases: number
  readonly users: number
  readonly grants: number
  readonly observedSizeBytes: number | null
}

interface OverviewDatabaseRow {
  readonly name: string
  readonly account: string | null
  readonly trashed: boolean | null
  readonly sizeBytes: number | null
  readonly tables: number | null
  readonly drift: string
}

interface OverviewPayload {
  readonly observed: {
    readonly state: 'read' | 'partial' | 'unavailable'
    readonly observedAt: string | null
    readonly version: string | null
    readonly status: Record<string, number> | null
    readonly schemaCount: number | null
    readonly totalSizeBytes: number | null
  }
  readonly saved: {
    readonly accounts: readonly OverviewAccountRow[]
    readonly totals: {
      readonly accounts: number
      readonly databases: number
      readonly trashedDatabases: number
      /** Databases of the accounts in the Trash, which the rows leave out. */
      readonly trashedAccountDatabases: number
      readonly users: number
      readonly grants: number
    }
  }
  readonly databases: readonly OverviewDatabaseRow[]
  readonly drift: { readonly savedOnly: number; readonly serverOnly: number } | null
}

interface MaintenanceTableRow {
  readonly name: string
  readonly engine: string | null
  readonly result: string
  readonly message: string | null
}

interface QuotaRow {
  readonly database: string
  readonly account: string
  readonly sizeBytes: number | null
  readonly limitMb: number | null
  readonly locked: boolean
}

interface QuotaPayload {
  readonly revision: string
  readonly rows: readonly QuotaRow[]
}

export function DatabasesPage(props: WorkspacePageProps) {
  const { locale, t, pageTitle, breadcrumbs } = useWhmPageMeta(props)
  const { pushToast } = useToast()

  const [busy, setBusy] = useState(false)
  const [actionError, setError] = useState<ParsedApiFailure | null>(null)
  const [driftFilter, setDriftFilter] = useState('')

  // Maintenance state
  const [chosenMaintDb, setMaintDb] = useState('')
  const [maintAction, setMaintAction] = useState<'check' | 'repair'>('check')
  const [maintRows, setMaintRows] = useState<readonly MaintenanceTableRow[]>([])
  const [maintObservedAt, setMaintObservedAt] = useState<string | null>(null)

  // Map tool state
  const [mapAccount, setMapAccount] = useState('')
  const [mapDatabases, setMapDatabases] = useState('')
  const [mapUsers, setMapUsers] = useState('')

  // Quota form state
  const [chosenQuotaDb, setQuotaDb] = useState('')
  const [quotaLimitMb, setQuotaLimitMb] = useState('')

  const [confirmRepair, setConfirmRepair] = useState(false)

  const { data, loading, error: loadError, reload } = useLiveResource(
    async (signal) => {
      const [ov, qt] = await Promise.allSettled([
        apiGet<OverviewPayload>('/api/server/databases/overview', { signal }),
        apiGet<QuotaPayload>('/api/server/databases/quota', { signal }),
      ])
      if (ov.status === 'rejected') throw ov.reason
      return {
        overview: ov.value,
        quotaData: qt.status === 'fulfilled' ? qt.value : null,
        quotaFailure: qt.status === 'rejected' ? (qt.reason as unknown) : null,
      }
    },
    { topics: ['state', 'job', 'host:services'] },
  )
  const overview = data?.overview ?? null
  const quotaData = data?.quotaData ?? null
  const quotaError = data?.quotaFailure ? parseApiFailure(data.quotaFailure, locale) : null
  const error = actionError ?? (loadError ? parseApiFailure(loadError, locale) : null)
  const load = async () => {
    setError(null)
    await reload()
  }
  const quotaRows = quotaData?.rows ?? []
  const quotaDb = quotaRows.some(r => r.database === chosenQuotaDb) ? chosenQuotaDb : (quotaRows[0]?.database ?? '')
  const serverDbNames = (overview?.databases ?? []).filter(d => d.sizeBytes !== null).map(d => d.name)
  const maintDb = serverDbNames.includes(chosenMaintDb) ? chosenMaintDb : (serverDbNames[0] ?? '')

  const filteredDatabases = useMemo(() => {
    if (!overview) return []
    if (!driftFilter) return overview.databases
    return overview.databases.filter(row => row.drift === driftFilter)
  }, [overview, driftFilter])

  const capState: CapabilityState = useMemo(() => {
    if (!overview) return error ? 'unavailable' : 'verified'
    if (overview.observed.state === 'unavailable') return 'host-gated'
    return 'verified'
  }, [overview, error])

  const stats = useMemo<StatItem[]>(() => {
    const totals = overview?.saved.totals
    const obs = overview?.observed
    return [
      {
        id: 'total-dbs',
        label: translate(locale, 'xwhmSoftware.dbOverview.savedDatabases'),
        value: totals ? formatNumber(totals.databases, locale) : '—',
        helper: totals
          ? totals.trashedAccountDatabases > 0
            ? translate(locale, 'xwhmSoftware.dbOverview.trashedAndHeldTrash', {
                trashed: formatNumber(totals.trashedDatabases, locale),
                held: formatNumber(totals.trashedAccountDatabases, locale),
              })
            : translate(locale, 'xwhmSoftware.dbOverview.trashedTrash', { trashed: formatNumber(totals.trashedDatabases, locale) })
          : undefined,
      },
      {
        id: 'schemas',
        label: translate(locale, 'xwhmSoftware.dbOverview.observedSchemas'),
        value: obs?.schemaCount !== null && obs?.schemaCount !== undefined ? formatNumber(obs.schemaCount, locale) : '—',
        helper: obs?.totalSizeBytes !== null && obs?.totalSizeBytes !== undefined ? formatBytes(obs.totalSizeBytes, locale) : undefined,
      },
      {
        id: 'users',
        label: translate(locale, 'xwhmSoftware.dbOverview.usersGrants'),
        value: totals ? formatNumber(totals.users, locale) : '—',
        helper: totals
          ? translate(locale, 'xwhmSoftware.dbOverview.grantsGrantsAcrossAccountsAccounts', {
              grants: formatNumber(totals.grants, locale),
              accounts: formatNumber((overview?.saved.accounts ?? []).filter(account => account.grants > 0).length, locale),
            })
          : undefined,
      },
      {
        id: 'drift',
        label: translate(locale, 'xwhmSoftware.dbOverview.schemaDrift'),
        value: overview?.drift
          ? formatNumber(overview.drift.savedOnly + overview.drift.serverOnly, locale)
          : '—',
        badge: overview?.drift
          ? {
              tone: overview.drift.savedOnly + overview.drift.serverOnly === 0 ? 'ok' : 'warn',
              label:
                overview.drift.savedOnly + overview.drift.serverOnly === 0
                  ? translate(locale, 'xwhmSoftware.common.sync')
                  : translate(locale, 'xwhmSoftware.dbOverview.reviewDrift'),
            }
          : undefined,
      },
    ]
  }, [overview, locale])

  const dbColumns = useMemo<DataTableColumn<OverviewDatabaseRow>[]>(() => [
    {
      id: 'name',
      header: translate(locale, 'xwhmSoftware.common.database'),
      cell: row => <Tech>{row.name}</Tech>,
      sortValue: row => row.name,
      mobileRole: 'primary',
    },
    {
      id: 'account',
      header: translate(locale, 'xwhmSoftware.common.account'),
      cell: row => (row.account ? <Tech>{row.account}</Tech> : <span className="text-muted">—</span>),
      sortValue: row => row.account ?? '',
      mobileRole: 'secondary',
    },
    {
      id: 'size',
      header: translate(locale, 'xwhmSoftware.common.size'),
      numeric: true,
      cell: row => (row.sizeBytes !== null ? <Bdi className="tabular-nums">{formatBytes(row.sizeBytes, locale)}</Bdi> : <span className="text-muted">—</span>),
      sortValue: row => row.sizeBytes ?? -1,
      mobileRole: 'metric',
    },
    {
      id: 'tables',
      header: translate(locale, 'xwhmSoftware.dbOverview.tables'),
      numeric: true,
      cell: row => (row.tables !== null ? <Bdi className="tabular-nums">{formatNumber(row.tables, locale)}</Bdi> : <span className="text-muted">—</span>),
      sortValue: row => row.tables ?? -1,
    },
    {
      id: 'trashed',
      header: translate(locale, 'xwhmSoftware.dbOverview.savedState'),
      cell: row =>
        row.trashed === null ? (
          <span className="text-muted">—</span>
        ) : row.trashed ? (
          <StatusBadge tone="warn" label={translate(locale, 'xwhmSoftware.dbOverview.trash')} />
        ) : (
          <StatusBadge tone="ok" label={translate(locale, 'common.active')} />
        ),
    },
    {
      id: 'drift',
      header: translate(locale, 'xwhmSoftware.dbOverview.drift'),
      cell: row => <DriftBadge drift={row.drift} locale={locale} />,
      sortValue: row => row.drift,
    },
  ], [locale])

  const accountColumns = useMemo<DataTableColumn<OverviewAccountRow>[]>(() => [
    {
      id: 'account',
      header: translate(locale, 'xwhmSoftware.common.account'),
      cell: row => <Tech>{row.account}</Tech>,
      sortValue: row => row.account,
      mobileRole: 'primary',
    },
    {
      id: 'owner',
      header: translate(locale, 'xwhmSoftware.dbOverview.owner'),
      cell: row => (row.owner ? <Tech>{row.owner}</Tech> : <span className="text-muted">root</span>),
      mobileRole: 'secondary',
    },
    {
      id: 'databases',
      header: translate(locale, 'xwhmSoftware.dbOverview.databases'),
      numeric: true,
      cell: row => <Bdi className="tabular-nums">{formatNumber(row.databases, locale)}</Bdi>,
      sortValue: row => row.databases,
      mobileRole: 'metric',
    },
    {
      id: 'users',
      header: translate(locale, 'xwhmSoftware.common.users'),
      numeric: true,
      cell: row => <Bdi className="tabular-nums">{formatNumber(row.users, locale)}</Bdi>,
      sortValue: row => row.users,
    },
    {
      id: 'grants',
      header: translate(locale, 'xwhmSoftware.dbOverview.grants'),
      numeric: true,
      cell: row => <Bdi className="tabular-nums">{formatNumber(row.grants, locale)}</Bdi>,
      sortValue: row => row.grants,
    },
    {
      id: 'size',
      header: translate(locale, 'xwhmSoftware.dbOverview.observedSize'),
      numeric: true,
      cell: row => (row.observedSizeBytes !== null ? <Bdi className="tabular-nums">{formatBytes(row.observedSizeBytes, locale)}</Bdi> : <span className="text-muted">—</span>),
      sortValue: row => row.observedSizeBytes ?? -1,
    },
  ], [locale])

  const maintColumns = useMemo<DataTableColumn<MaintenanceTableRow>[]>(() => [
    {
      id: 'name',
      header: translate(locale, 'xwhmSoftware.dbOverview.table'),
      cell: row => <Tech>{row.name}</Tech>,
      sortValue: row => row.name,
      mobileRole: 'primary',
    },
    {
      id: 'engine',
      header: translate(locale, 'xwhmSoftware.common.engine'),
      cell: row => (row.engine ? <Tech>{row.engine}</Tech> : <span className="text-muted">—</span>),
      mobileRole: 'secondary',
    },
    {
      id: 'result',
      header: translate(locale, 'xwhmSoftware.dbOverview.result'),
      cell: row => <StatusBadge tone={stateTone(row.result)} label={stateLabel(locale, row.result)} />,
      mobileRole: 'metric',
    },
    {
      id: 'message',
      header: translate(locale, 'xwhmSoftware.common.message'),
      cell: row => row.message ?? <span className="text-muted">—</span>,
    },
  ], [locale])

  const quotaColumns = useMemo<DataTableColumn<QuotaRow>[]>(() => [
    {
      id: 'database',
      header: translate(locale, 'xwhmSoftware.common.database'),
      cell: row => <Tech>{row.database}</Tech>,
      sortValue: row => row.database,
      mobileRole: 'primary',
    },
    {
      id: 'account',
      header: translate(locale, 'xwhmSoftware.common.account'),
      cell: row => <Tech>{row.account}</Tech>,
      sortValue: row => row.account,
      mobileRole: 'secondary',
    },
    {
      id: 'size',
      header: translate(locale, 'xwhmSoftware.common.size'),
      numeric: true,
      cell: row => (row.sizeBytes !== null ? <Bdi className="tabular-nums">{formatBytes(row.sizeBytes, locale)}</Bdi> : <span className="text-muted">{t('states.notMeasured')}</span>),
      sortValue: row => row.sizeBytes ?? -1,
      mobileRole: 'metric',
    },
    {
      id: 'limit',
      header: translate(locale, 'xwhmSoftware.dbOverview.limit'),
      numeric: true,
      cell: row =>
        row.limitMb === null
          ? translate(locale, 'xwhmSoftware.dbOverview.noLimit')
          : <Bdi className="tabular-nums">{formatBytes(row.limitMb * 1048576, locale)}</Bdi>,
    },
    {
      id: 'state',
      header: translate(locale, 'xwhmSoftware.common.state'),
      cell: row =>
        row.locked ? (
          <StatusBadge tone="bad" label={translate(locale, 'xwhmSoftware.dbOverview.writesBlocked')} />
        ) : row.limitMb === null ? (
          <span className="text-muted">—</span>
        ) : row.sizeBytes === null ? (
          <span className="text-muted">{t('states.notMeasured')}</span>
        ) : (
          <StatusBadge tone="ok" label={translate(locale, 'xwhmSoftware.dbOverview.withinLimit')} />
        ),
    },
  ], [locale, t])

  const runMaintenance = async () => {
    if (!maintDb) return
    setBusy(true)
    setError(null)
    try {
      const report = await apiPost<{ observedAt: string; tables: readonly MaintenanceTableRow[] }>(
        '/api/server/databases/maintenance',
        { database: maintDb, action: maintAction },
      )
      setMaintRows(report.tables)
      setMaintObservedAt(report.observedAt)
      pushToast({
        title: translate(locale, 'xwhmSoftware.dbOverview.completedActionDb', {
          action: maintAction,
          db: maintDb,
        }),
        tone: 'ok',
      })
    } catch (err) {
      setError(parseActionFailure(err, locale, translate(locale, 'xwhmSoftware.dbOverview.runOperation')))
    } finally {
      setBusy(false)
    }
  }

  const submitMap = async () => {
    const databases = mapDatabases.split(/[\s,]+/).map(s => s.trim()).filter(Boolean)
    const users = mapUsers.split(/[\s,]+/).map(s => s.trim()).filter(Boolean)
    if (!mapAccount.trim() || databases.length + users.length === 0) return
    setBusy(true)
    setError(null)
    try {
      const res = await apiPost<{ account: string }>('/api/server/databases/ownership', {
        account: mapAccount.trim(),
        databases,
        users,
      })
      setMapDatabases('')
      setMapUsers('')
      pushToast({
        title: translate(locale, 'xwhmSoftware.dbOverview.assignedObjectsAccount', { account: res.account }),
        tone: 'ok',
      })
      await load()
    } catch (err) {
      setError(parseActionFailure(err, locale, translate(locale, 'xwhmSoftware.dbOverview.assignAccount')))
    } finally {
      setBusy(false)
    }
  }

  const updateQuota = async (limitMb: number | null) => {
    if (!quotaData || !quotaDb) return
    setBusy(true)
    setError(null)
    try {
      await apiPut<QuotaPayload>('/api/server/databases/quota', {
        database: quotaDb,
        limitMb,
        expectedRevision: quotaData.revision,
      })
      await reload()
      pushToast({ title: translate(locale, 'xwhmSoftware.dbOverview.databaseQuotaUpdated'), tone: 'ok' })
    } catch (err) {
      setError(parseActionFailure(err, locale, translate(locale, limitMb === null ? 'xwhmSoftware.dbOverview.removeLimit' : 'xwhmSoftware.dbOverview.saveLimit')))
    } finally {
      setBusy(false)
    }
  }

  const serverDatabases = overview?.databases.filter(d => d.sizeBytes !== null) ?? []

  return (
    <div className="space-y-4">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={<LiveReadState state={capState} />}
        primaryAction={{
          label: translate(locale, 'common.refresh'),
          icon: <RefreshCw className="size-4" />,
          disabled: loading || busy,
          onClick: () => void load(),
        }}
      />

      <ApiErrorBanner error={error} onRetry={() => void load()} locale={locale} />

      {loading && !overview ? (
        <TableSkeleton rows={6} columns={5} />
      ) : (
        <Tabs
          items={[
            {
              value: 'databases',
              label: translate(locale, 'xwhmSoftware.dbOverview.databasesDrift'),
              content: (
                <div className="space-y-4">
                  <DataTable
                    rows={filteredDatabases}
                    columns={dbColumns}
                    getRowId={r => `${r.name}-${r.account ?? 'server'}`}
                    getRowLabel={r => r.name}
                    searchMatcher={(r, q) =>
                      r.name.toLowerCase().includes(q) || (r.account?.toLowerCase().includes(q) ?? false)
                    }
                    emptyTitle={translate(locale, 'xwhmSoftware.dbOverview.noDatabasesFound')}
                    toolbarExtra={
                      <Select
                        ariaLabel={translate(locale, 'xwhmSoftware.dbOverview.filterDrift')}
                        value={driftFilter}
                        onValueChange={setDriftFilter}
                        className="w-44"
                        options={[
                          { value: '', label: translate(locale, 'xwhmSoftware.dbOverview.allDriftStates') },
                          { value: 'in-sync', label: translate(locale, 'xwhmSoftware.common.sync') },
                          { value: 'saved-only', label: translate(locale, 'xwhmSoftware.common.savedOnly') },
                          { value: 'server-only', label: translate(locale, 'xwhmSoftware.common.serverOnly') },
                          { value: 'system', label: translate(locale, 'xwhmSoftware.common.system') },
                          { value: 'unverified', label: translate(locale, 'xwhmSoftware.common.unverified') },
                        ]}
                      />
                    }
                  />
                  <StatStrip items={stats} />
                </div>
              ),
            },
            {
              value: 'accounts',
              label: translate(locale, 'xwhmSoftware.dbOverview.account'),
              content: (
                <DataTable
                  rows={overview?.saved.accounts ?? []}
                  columns={accountColumns}
                  getRowId={r => r.account}
                  getRowLabel={r => r.account}
                  searchMatcher={(r, q) =>
                    r.account.toLowerCase().includes(q) || (r.owner?.toLowerCase().includes(q) ?? false)
                  }
                />
              ),
            },
            {
              value: 'maintenance',
              label: translate(locale, 'xwhmSoftware.dbOverview.checkRepair'),
              content: (
                <div className="space-y-4">
                  <Card>
                    <CardHeader title={translate(locale, 'xwhmSoftware.dbOverview.databaseTableMaintenance')} />
                    <CardBody className="space-y-4">
                      <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
                        <Field label={translate(locale, 'xwhmSoftware.common.database')}>
                          {({ id }) => (
                            <Select
                              id={id}
                              value={maintDb}
                              onValueChange={setMaintDb}
                              disabled={busy || serverDatabases.length === 0}
                              options={serverDatabases.map(d => ({ value: d.name, label: d.name }))}
                            />
                          )}
                        </Field>
                        <Field label={translate(locale, 'xwhmSoftware.dbOverview.operation')}>
                          {({ id }) => (
                            <Select
                              id={id}
                              value={maintAction}
                              onValueChange={v => setMaintAction(v as 'check' | 'repair')}
                              disabled={busy}
                              options={[
                                { value: 'check', label: translate(locale, 'xwhmSoftware.dbOverview.checkTable') },
                                { value: 'repair', label: translate(locale, 'xwhmSoftware.dbOverview.repairTable') },
                              ]}
                            />
                          )}
                        </Field>
                      </div>
                      <div className="flex items-center justify-between gap-4">
                        <div className="text-[13px] leading-[20px] text-muted">
                          {maintObservedAt ? <TimestampCell value={maintObservedAt} locale={locale} /> : null}
                        </div>
                        <Button
                          size="sm"
                          variant="primary"
                          leadingIcon={<Wrench className="size-4" />}
                          disabled={busy || !maintDb}
                          onClick={() => {
                            if (maintAction === 'repair') setConfirmRepair(true)
                            else void runMaintenance()
                          }}
                        >
                          {translate(locale, 'xwhmSoftware.dbOverview.runOperation')}
                        </Button>
                      </div>
                    </CardBody>
                  </Card>

                  <DataTable
                    rows={maintRows}
                    columns={maintColumns}
                    getRowId={r => r.name}
                    getRowLabel={r => r.name}
                    emptyTitle={translate(locale, 'xwhmSoftware.dbOverview.noMaintenanceReportYet')}
                    emptyDescription={translate(locale, 'xwhmSoftware.dbOverview.selectObservedDatabaseRunCheck')}
                  />
                </div>
              ),
            },
            {
              value: 'ownership',
              label: translate(locale, 'xwhmSoftware.dbOverview.ownershipMap'),
              content: (
                <Card>
                  <CardHeader
                    title={translate(locale, 'xwhmSoftware.dbOverview.assignUnownedObjectsAccount')}
                    subtitle={translate(locale, 'xwhmSoftware.dbOverview.onlyDatabasesUsersNoAccount')}
                  />
                  <CardBody className="space-y-4">
                    <div className="grid grid-cols-1 sm:grid-cols-3 gap-4">
                      <Field label={translate(locale, 'xwhmSoftware.dbOverview.accountUsername')}>
                        {({ id }) => <Input id={id} technicalLtr value={mapAccount} onChange={e => setMapAccount(e.target.value)} disabled={busy} />}
                      </Field>
                      <Field label={translate(locale, 'xwhmSoftware.dbOverview.databasesCommaseparated')}>
                        {({ id }) => <Input id={id} technicalLtr value={mapDatabases} onChange={e => setMapDatabases(e.target.value)} disabled={busy} />}
                      </Field>
                      <Field label={translate(locale, 'xwhmSoftware.dbOverview.databaseUsersCommaseparated')}>
                        {({ id }) => <Input id={id} technicalLtr value={mapUsers} onChange={e => setMapUsers(e.target.value)} disabled={busy} />}
                      </Field>
                    </div>
                    <Button
                      size="sm"
                      variant="primary"
                      disabled={busy || !mapAccount.trim() || (!mapDatabases.trim() && !mapUsers.trim())}
                      onClick={() => void submitMap()}
                    >
                      {translate(locale, 'xwhmSoftware.dbOverview.assignAccount')}
                    </Button>
                  </CardBody>
                </Card>
              ),
            },
            {
              value: 'quotas',
              label: translate(locale, 'xwhmSoftware.dbOverview.sizeQuotas'),
              content: quotaError ? (
                <ErrorState
                  tone="warn"
                  title={t('states.partialDataTitle')}
                  message={quotaError.message}
                  unknownOutcome={quotaError.unknownOutcome}
                  onRetry={() => void load()}
                />
              ) : (
                <div className="space-y-4">
                  <Card>
                    <CardHeader title={translate(locale, 'xwhmSoftware.dbOverview.databaseSizeLimit')} />
                    <CardBody className="flex flex-wrap items-end gap-4">
                      <Field label={translate(locale, 'xwhmSoftware.common.database')} className="min-w-[220px]">
                        {({ id }) => (
                          <Select
                            id={id}
                            value={quotaDb}
                            onValueChange={setQuotaDb}
                            disabled={busy || !quotaData?.rows.length}
                            options={(quotaData?.rows ?? []).map(r => ({ value: r.database, label: r.database }))}
                          />
                        )}
                      </Field>
                      <Field label={translate(locale, 'xwhmSoftware.dbOverview.limitMib')} className="w-40">
                        {({ id }) => (
                          <Input
                            id={id}
                            type="number"
                            technicalLtr
                            value={quotaLimitMb}
                            onChange={e => setQuotaLimitMb(e.target.value)}
                            disabled={busy || !quotaDb}
                          />
                        )}
                      </Field>
                      <Button
                        size="sm"
                        variant="primary"
                        disabled={busy || !quotaDb || !quotaLimitMb.trim()}
                        onClick={() => void updateQuota(Number(quotaLimitMb))}
                      >
                        {translate(locale, 'xwhmSoftware.dbOverview.saveLimit')}
                      </Button>
                      <Button
                        size="sm"
                        variant="secondary"
                        disabled={busy || !quotaDb}
                        onClick={() => void updateQuota(null)}
                      >
                        {translate(locale, 'xwhmSoftware.dbOverview.removeLimit')}
                      </Button>
                    </CardBody>
                  </Card>

                  <DataTable
                    rows={quotaData?.rows ?? []}
                    columns={quotaColumns}
                    getRowId={r => r.database}
                    getRowLabel={r => r.database}
                  />
                </div>
              ),
            },
          ]}
        />
      )}

      <ConfirmDialog
        reversible={false}
        open={confirmRepair}
        onOpenChange={setConfirmRepair}
        title={translate(locale, 'xwhmSoftware.dbOverview.runRepairTable')}
        description={translate(locale, 'xwhmSoftware.dbOverview.tablesLockedTheirFilesRewritten')}
        targetLabel={maintDb}
        destructive
        confirmLabel={translate(locale, 'xwhmSoftware.dbOverview.repairTables')}
        onConfirm={runMaintenance}
      />
    </div>
  )
}

interface DbUserRow {
  readonly user: string
  readonly host: string
  readonly account: string | null
  readonly role: boolean | null
  readonly grants: readonly { readonly database: string; readonly privileges: readonly string[] }[] | null
  readonly drift: string
}

interface DbUsersPayload {
  readonly observed: { readonly state: 'read' | 'partial' | 'unavailable'; readonly observedAt: string | null }
  readonly users: readonly DbUserRow[]
  /** Users of the accounts in the Trash, which the rows leave out. */
  readonly trashedAccountUsers: number
}

interface AccessHostsPayload {
  readonly revision: string
  readonly hosts: readonly { readonly host: string; readonly comment: string; readonly createdAt?: string }[]
}

export function DatabaseUsersPage(props: WorkspacePageProps) {
  const { locale, t, pageTitle, breadcrumbs } = useWhmPageMeta(props)
  const { pushToast } = useToast()

  const [busy, setBusy] = useState(false)
  const [actionError, setError] = useState<ParsedApiFailure | null>(null)
  const [driftFilter, setDriftFilter] = useState('')
  const [confirmPush, setConfirmPush] = useState(false)

  const { data: loaded, loading, error: loadError, reload } = useLiveResource(
    async (signal) => {
      const [usersRes, hostsRes] = await Promise.allSettled([
        apiGet<DbUsersPayload>('/api/server/databases/users', { signal }),
        apiGet<AccessHostsPayload>('/api/server/databases/access-hosts', { signal }),
      ])
      if (usersRes.status === 'rejected') throw usersRes.reason
      return {
        users: usersRes.value,
        hosts: hostsRes.status === 'fulfilled' ? hostsRes.value : null,
        hostsFailure: hostsRes.status === 'rejected' ? (hostsRes.reason as unknown) : null,
      }
    },
  )
  const data = loaded?.users ?? null
  const hostsData = loaded?.hosts ?? null
  const hostsError = loaded?.hostsFailure ? parseApiFailure(loaded.hostsFailure, locale) : null
  const error = actionError ?? (loadError ? parseApiFailure(loadError, locale) : null)
  const load = async () => {
    setError(null)
    await reload()
  }

  const savedHosts = useMemo(
    () => (hostsData ? { hostsText: hostsData.hosts.map(h => h.host).join('\n'), revision: hostsData.revision } : null),
    [hostsData],
  )
  const hostsForm = useLiveForm(savedHosts, { hostsText: '', revision: '' })
  const hostsText = hostsForm.values.hostsText
  const setHostsText = (value: string) => hostsForm.set('hostsText', value)

  const filteredUsers = useMemo(() => {
    if (!data) return []
    if (!driftFilter) return data.users
    return data.users.filter(u => u.drift === driftFilter)
  }, [data, driftFilter])

  const columns = useMemo<DataTableColumn<DbUserRow>[]>(() => [
    {
      id: 'user',
      header: translate(locale, 'xwhmSoftware.common.user'),
      cell: row => <Tech>{row.user}</Tech>,
      sortValue: row => row.user,
      mobileRole: 'primary',
    },
    {
      id: 'host',
      header: translate(locale, 'xwhmSoftware.dbOverview.host'),
      cell: row => <Tech>{row.host}</Tech>,
      sortValue: row => row.host,
      mobileRole: 'secondary',
    },
    {
      id: 'account',
      header: translate(locale, 'xwhmSoftware.common.account'),
      cell: row => (row.account ? <Tech>{row.account}</Tech> : <span className="text-muted">—</span>),
      sortValue: row => row.account ?? '',
    },
    {
      id: 'grants',
      header: translate(locale, 'xwhmSoftware.dbOverview.grants'),
      cell: row =>
        row.grants && row.grants.length > 0 ? (
          <div className="space-y-1">
            {row.grants.slice(0, 3).map(g => (
              <div key={g.database} className="text-[13px] leading-[20px]" title={g.privileges.join(', ')}>
                {g.database === '*' ? translate(locale, 'xwhmSoftware.common.allDatabases') : <Tech>{g.database}</Tech>}
              </div>
            ))}
            {row.grants.length > 3 && (
              <span className="text-[12px] text-muted">
                {translate(locale, 'xwhmSoftware.dbOverview.nMore', { n: formatNumber(row.grants.length - 3, locale) })}
              </span>
            )}
          </div>
        ) : (
          <span className="text-muted">—</span>
        ),
    },
    {
      id: 'drift',
      header: translate(locale, 'xwhmSoftware.dbOverview.drift'),
      cell: row => <DriftBadge drift={row.drift} locale={locale} />,
      sortValue: row => row.drift,
      mobileRole: 'metric',
    },
  ], [locale])

  const saveHosts = async () => {
    if (!hostsData) return
    setBusy(true)
    setError(null)
    try {
      const uniqueHosts = [...new Set(hostsText.split('\n').map(l => l.trim()).filter(Boolean))]
      const payload = uniqueHosts.map(host => ({
        host,
        comment: hostsData.hosts.find(h => h.host === host)?.comment ?? '',
      }))
      await apiPut<AccessHostsPayload>('/api/server/databases/access-hosts', {
        hosts: payload,
        expectedRevision: hostsForm.values.revision,
      })
      hostsForm.markSaved()
      await reload()
      pushToast({ title: translate(locale, 'xwhmSoftware.dbOverview.accessHostsSaved'), tone: 'ok' })
    } catch (err) {
      setError(parseActionFailure(err, locale, translate(locale, 'xwhmSoftware.dbOverview.saveList')))
    } finally {
      setBusy(false)
    }
  }

  const pushHosts = async () => {
    setBusy(true)
    setError(null)
    try {
      const report = await apiPost<{ accounts: readonly { state: string }[]; pending: readonly string[] }>(
        '/api/server/databases/access-hosts/push',
        {},
      )
      const applied = report.accounts.filter(a => a.state === 'applied').length
      const failed = report.accounts.filter(a => a.state === 'failed').length
      pushToast({
        title: translate(locale, 'xwhmSoftware.dbOverview.appliedAppliedFailedFailed', {
          applied: formatNumber(applied, locale),
          failed: formatNumber(failed, locale),
        }),
        tone: failed > 0 || report.pending.length > 0 ? 'warn' : 'ok',
      })
    } catch (err) {
      setError(parseActionFailure(err, locale, translate(locale, 'xwhmSoftware.dbOverview.pushHosts')))
    } finally {
      setBusy(false)
    }
  }

  return (
    <div className="space-y-4">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={
          <LiveReadState
            state={data?.observed.state === 'unavailable' ? 'host-gated' : 'verified'}
          />
        }
        primaryAction={{
          label: translate(locale, 'common.refresh'),
          icon: <RefreshCw className="size-4" />,
          disabled: loading || busy,
          onClick: () => void load(),
        }}
      />

      <ApiErrorBanner error={error} onRetry={() => void load()} locale={locale} />

      {loading && !data ? (
        <TableSkeleton rows={6} columns={5} />
      ) : (
        <Tabs
          items={[
            {
              value: 'users',
              label: translate(locale, 'xwhmSoftware.dbOverview.databaseUsers'),
              content: (
                <div className="grid gap-4">
                  {data && data.trashedAccountUsers > 0 && (
                    <p className="text-[13px] leading-[20px] text-muted">
                      {translate(locale, 'xwhmSoftware.dbOverview.usersHeldTrash', { count: formatNumber(data.trashedAccountUsers, locale) })}
                    </p>
                  )}
                  <DataTable
                    rows={filteredUsers}
                    columns={columns}
                    getRowId={r => `${r.user}@${r.host}`}
                    getRowLabel={r => `${r.user}@${r.host}`}
                    searchMatcher={(r, q) =>
                      r.user.toLowerCase().includes(q) ||
                      r.host.toLowerCase().includes(q) ||
                      (r.account?.toLowerCase().includes(q) ?? false)
                    }
                    toolbarExtra={
                      <Select
                        ariaLabel={translate(locale, 'xwhmSoftware.dbOverview.filterDrift')}
                        value={driftFilter}
                        onValueChange={setDriftFilter}
                        className="w-44"
                        options={[
                          { value: '', label: translate(locale, 'xwhmSoftware.dbOverview.allStates') },
                          { value: 'in-sync', label: translate(locale, 'xwhmSoftware.common.sync') },
                          { value: 'grants-differ', label: translate(locale, 'xwhmSoftware.common.grantsDiffer') },
                          { value: 'saved-only', label: translate(locale, 'xwhmSoftware.common.savedOnly') },
                          { value: 'server-only', label: translate(locale, 'xwhmSoftware.common.serverOnly') },
                          { value: 'system', label: translate(locale, 'xwhmSoftware.common.system') },
                          { value: 'unverified', label: translate(locale, 'xwhmSoftware.common.unverified') },
                        ]}
                      />
                    }
                  />
                </div>
              ),
            },
            {
              value: 'hosts',
              label: translate(locale, 'xwhmSoftware.dbOverview.additionalAccessHosts'),
              content: hostsError ? (
                <ErrorState
                  tone="warn"
                  title={t('states.partialDataTitle')}
                  message={hostsError.message}
                  unknownOutcome={hostsError.unknownOutcome}
                  onRetry={() => void load()}
                />
              ) : (
                <Card>
                  <CardHeader
                    title={translate(locale, 'xwhmSoftware.dbOverview.globalDatabaseAccessHosts')}
                    subtitle={translate(locale, 'xwhmSoftware.dbOverview.enterExactIpAddressesIpv4')}
                  />
                  <CardBody className="space-y-4">
                    <LiveFormNotice form={hostsForm} />
                    <Field label={translate(locale, 'xwhmSoftware.dbOverview.allowedHostsOnePerLine')}>
                      {({ id }) => (
                        <textarea
                          id={id}
                          dir="ltr"
                          rows={6}
                          value={hostsText}
                          onChange={e => setHostsText(e.target.value)}
                          disabled={busy || !hostsData}
                          className="ds-input font-mono text-[13px] leading-[20px]"
                        />
                      )}
                    </Field>
                    <div className="flex flex-wrap gap-2">
                      <Button size="sm" variant="primary" disabled={busy || !hostsData} onClick={() => void saveHosts()}>
                        {translate(locale, 'xwhmSoftware.dbOverview.saveList')}
                      </Button>
                      <Button
                        size="sm"
                        variant="secondary"
                        disabled={busy || !hostsData || hostsData.hosts.length === 0}
                        onClick={() => setConfirmPush(true)}
                      >
                        {translate(locale, 'xwhmSoftware.dbOverview.pushAllAccounts')}
                      </Button>
                    </div>
                  </CardBody>
                </Card>
              ),
            },
          ]}
        />
      )}

      <ConfirmDialog
        targetLabel={hostsText.split('\n').map(line => line.trim()).filter(Boolean).join('\n')}
        reversible={false}
        open={confirmPush}
        onOpenChange={setConfirmPush}
        title={translate(locale, 'xwhmSoftware.dbOverview.pushAccessHostsEveryAccount')}
        description={translate(locale, 'xwhmSoftware.dbOverview.everyActiveAccountDatabaseUser')}
        destructive
        confirmLabel={translate(locale, 'xwhmSoftware.dbOverview.pushHosts')}
        onConfirm={pushHosts}
      />
    </div>
  )
}

interface DbProcessRow {
  readonly id: number
  readonly user: string
  readonly host: string
  readonly db: string | null
  readonly command: string
  readonly timeSeconds: number
  readonly threadState: string
  readonly protected: boolean
  readonly protectedReason: string | null
  readonly account: string | null
}

interface DbProcessesPayload {
  readonly observed: { readonly state: 'read' | 'partial' | 'unavailable'; readonly observedAt: string | null }
  readonly processes: readonly DbProcessRow[] | null
}

export function DatabaseProcessesPage(props: WorkspacePageProps) {
  const { locale, pageTitle, breadcrumbs } = useWhmPageMeta(props)
  const { pushToast } = useToast()

  const [busy, setBusy] = useState(false)
  const [actionError, setError] = useState<ParsedApiFailure | null>(null)
  const [killTarget, setKillTarget] = useState<{ row: DbProcessRow; mode: 'query' | 'connection' } | null>(null)

  // The session list changes with server load, so it refetches on each host metrics sample too.
  const { data, loading, error: loadError, reload } = useLiveResource(
    (signal) => apiGet<DbProcessesPayload>('/api/server/databases/processes', { signal }),
    { topics: ['state', 'job', 'host:metrics'] },
  )
  const error = actionError ?? (loadError ? parseApiFailure(loadError, locale) : null)
  const load = async () => {
    setError(null)
    await reload()
  }

  const executeKill = async () => {
    if (!killTarget) return
    const { row, mode } = killTarget
    setBusy(true)
    setError(null)
    try {
      const res = await apiPost<{ outcome: 'confirmed' | 'attempted'; after: string }>(
        '/api/server/databases/processes/kill',
        { id: row.id, mode, user: row.user, db: row.db },
      )
      pushToast({
        title:
          res.outcome === 'confirmed'
            ? translate(locale, 'xwhmSoftware.dbOverview.threadIdTerminatedAfter', { id: row.id, after: res.after })
            : translate(locale, 'xwhmSoftware.dbOverview.killAttemptedThreadIdRefresh', { id: row.id }),
        tone: res.outcome === 'confirmed' ? 'ok' : 'warn',
      })
      await load()
    } catch (err) {
      setError(parseActionFailure(err, locale, translate(locale, mode === 'query' ? 'xwhmSoftware.dbOverview.killQuery' : 'xwhmSoftware.dbOverview.killConnection')))
    } finally {
      setBusy(false)
    }
  }

  const columns = useMemo<DataTableColumn<DbProcessRow>[]>(() => [
    {
      id: 'id',
      header: translate(locale, 'xwhmSoftware.common.id'),
      numeric: true,
      cell: row => <Bdi className="font-mono tabular-nums">{toAsciiDigits(String(row.id))}</Bdi>,
      sortValue: row => row.id,
      mobileRole: 'primary',
    },
    {
      id: 'user',
      header: translate(locale, 'xwhmSoftware.common.user'),
      cell: row => (
        <div className="space-y-0.5">
          <div><Tech>{row.user}</Tech></div>
          <div className="text-[12px] text-muted"><Tech>{row.host}</Tech></div>
        </div>
      ),
      sortValue: row => row.user,
      mobileRole: 'secondary',
    },
    {
      id: 'account',
      header: translate(locale, 'xwhmSoftware.common.account'),
      cell: row => (row.account ? <Tech>{row.account}</Tech> : <span className="text-muted">—</span>),
    },
    {
      id: 'db',
      header: translate(locale, 'xwhmSoftware.dbOverview.database'),
      cell: row => (row.db ? <Tech>{row.db}</Tech> : <span className="text-muted">—</span>),
      sortValue: row => row.db ?? '',
    },
    {
      id: 'command',
      header: translate(locale, 'xwhmSoftware.dbOverview.commandState'),
      cell: row => (
        <div className="space-y-0.5">
          <div><Tech>{row.command}</Tech></div>
          {row.threadState && <div className="text-[12px] text-muted">{row.threadState}</div>}
        </div>
      ),
    },
    {
      id: 'time',
      header: translate(locale, 'xwhmSoftware.dbOverview.duration'),
      numeric: true,
      cell: row => <Bdi className="tabular-nums">{formatDuration(row.timeSeconds, locale)}</Bdi>,
      sortValue: row => row.timeSeconds,
      mobileRole: 'metric',
    },
    {
      id: 'actions',
      header: translate(locale, 'xwhmSoftware.common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: row =>
        row.protected ? (
          <StatusBadge
            tone="info"
            icon={<ShieldAlert className="size-3.5" aria-hidden="true" />}
            label={row.protectedReason ? translate(locale, 'xwhmSoftware.dbOverview.systemThreadProtected') : translate(locale, 'xwhmSoftware.dbOverview.protected')}
          />
        ) : (
          <div className="flex flex-wrap justify-end gap-2">
            <Button
              size="sm"
              variant="secondary"
              disabled={busy}
              onClick={() => setKillTarget({ row, mode: 'query' })}
            >
              {translate(locale, 'xwhmSoftware.dbOverview.killQuery')}
            </Button>
            <Button
              size="sm"
              variant="danger"
              disabled={busy}
              onClick={() => setKillTarget({ row, mode: 'connection' })}
            >
              {translate(locale, 'xwhmSoftware.dbOverview.killConnection')}
            </Button>
          </div>
        ),
    },
  ], [busy, locale])

  return (
    <div className="space-y-4">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={
          <LiveReadState
            state={data?.observed.state === 'unavailable' ? 'host-gated' : 'verified'}
          />
        }
        primaryAction={{
          label: translate(locale, 'common.refresh'),
          icon: <RefreshCw className="size-4" />,
          disabled: loading || busy,
          onClick: () => void load(),
        }}
      />

      <ApiErrorBanner error={error} onRetry={() => void load()} locale={locale} />

      {loading && !data ? (
        <TableSkeleton rows={6} columns={6} />
      ) : (
        <div className="space-y-4">
          {data?.observed.observedAt && (
            <Card>
              <FactGrid
                columns={3}
                items={[
                  {
                    id: 'observedAt',
                    label: translate(locale, 'xwhmSoftware.common.observed'),
                    value: <TimestampCell value={data.observed.observedAt} locale={locale} />,
                  },
                  {
                    id: 'count',
                    label: translate(locale, 'xwhmSoftware.dbOverview.activeThreads'),
                    value: formatNumber(data.processes?.length ?? 0, locale),
                  },
                  {
                    id: 'privacy',
                    label: translate(locale, 'xwhmSoftware.dbOverview.queryTextPolicy'),
                    value: translate(locale, 'xwhmSoftware.dbOverview.hiddenPrivacy'),
                  },
                ]}
              />
            </Card>
          )}

          <DataTable
            rows={data?.processes ?? []}
            columns={columns}
            getRowId={r => String(r.id)}
            getRowLabel={r => `${r.id} (${r.user})`}
            searchMatcher={(r, q) =>
              String(r.id).includes(q) ||
              r.user.toLowerCase().includes(q) ||
              (r.db?.toLowerCase().includes(q) ?? false) ||
              (r.account?.toLowerCase().includes(q) ?? false)
            }
            emptyTitle={translate(locale, 'xwhmSoftware.dbOverview.noActiveProcesses')}
            emptyDescription={translate(locale, 'xwhmSoftware.dbOverview.noMariadbClientThreadsReported')}
          />
        </div>
      )}

      <ConfirmDialog
        reversible={false}
        open={killTarget !== null}
        onOpenChange={open => {
          if (!open) setKillTarget(null)
        }}
        title={
          killTarget?.mode === 'query'
            ? translate(locale, 'xwhmSoftware.dbOverview.terminateRunningQuery')
            : translate(locale, 'xwhmSoftware.dbOverview.terminateDatabaseConnection')
        }
        description={translate(locale, 'xwhmSoftware.dbOverview.programUsingGetsErrorUnfinished')}
        targetLabel={killTarget ? `${killTarget.row.id} (${killTarget.row.user})` : ''}
        destructive
        confirmLabel={
          killTarget?.mode === 'query'
            ? translate(locale, 'xwhmSoftware.dbOverview.killQuery')
            : translate(locale, 'xwhmSoftware.dbOverview.killConnection')
        }
        onConfirm={executeKill}
      />
    </div>
  )
}
