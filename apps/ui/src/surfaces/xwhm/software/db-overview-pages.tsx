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
  parseApiFailure,
  stateTone,
  Tech,
  TimestampCell,
  useWhmPageMeta,
  type ParsedApiFailure,
  type WorkspacePageProps,
} from './shared.tsx'
import { bi, biTpl } from './shared.tsx'
import { stateLabel } from '../../../lib/state-labels.ts'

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
        label: bi(locale, 'Saved databases', 'قواعد البيانات المحفوظة'),
        value: totals ? formatNumber(totals.databases, locale) : '—',
        helper: totals
          ? biTpl(locale, '{trashed} in trash', '{trashed} في السلة', { trashed: formatNumber(totals.trashedDatabases, locale) })
          : undefined,
      },
      {
        id: 'schemas',
        label: bi(locale, 'Observed schemas', 'المخططات المرصودة'),
        value: obs?.schemaCount !== null && obs?.schemaCount !== undefined ? formatNumber(obs.schemaCount, locale) : '—',
        helper: obs?.totalSizeBytes !== null && obs?.totalSizeBytes !== undefined ? formatBytes(obs.totalSizeBytes, locale) : undefined,
      },
      {
        id: 'users',
        label: bi(locale, 'Users & grants', 'المستخدمون والصلاحيات'),
        value: totals ? formatNumber(totals.users, locale) : '—',
        helper: totals
          ? biTpl(locale, '{grants} grants across {accounts} accounts', '{grants} صلاحية عبر {accounts} حسابات', {
              grants: formatNumber(totals.grants, locale),
              accounts: formatNumber(totals.accounts, locale),
            })
          : undefined,
      },
      {
        id: 'drift',
        label: bi(locale, 'Schema drift', 'انحراف المخططات'),
        value: overview?.drift
          ? formatNumber(overview.drift.savedOnly + overview.drift.serverOnly, locale)
          : '—',
        badge: overview?.drift
          ? {
              tone: overview.drift.savedOnly + overview.drift.serverOnly === 0 ? 'ok' : 'warn',
              label:
                overview.drift.savedOnly + overview.drift.serverOnly === 0
                  ? bi(locale, 'In sync', 'متزامن')
                  : bi(locale, 'Review drift', 'مراجعة الانحراف'),
            }
          : undefined,
      },
    ]
  }, [overview, locale])

  const dbColumns = useMemo<DataTableColumn<OverviewDatabaseRow>[]>(() => [
    {
      id: 'name',
      header: bi(locale, 'Database', 'قاعدة البيانات'),
      cell: row => <Tech>{row.name}</Tech>,
      sortValue: row => row.name,
      mobileRole: 'primary',
    },
    {
      id: 'account',
      header: bi(locale, 'Account', 'الحساب'),
      cell: row => (row.account ? <Tech>{row.account}</Tech> : <span className="text-muted">—</span>),
      sortValue: row => row.account ?? '',
      mobileRole: 'secondary',
    },
    {
      id: 'size',
      header: bi(locale, 'Size', 'الحجم'),
      numeric: true,
      cell: row => (row.sizeBytes !== null ? <Bdi className="tabular-nums">{formatBytes(row.sizeBytes, locale)}</Bdi> : <span className="text-muted">—</span>),
      sortValue: row => row.sizeBytes ?? -1,
      mobileRole: 'metric',
    },
    {
      id: 'tables',
      header: bi(locale, 'Tables', 'الجداول'),
      numeric: true,
      cell: row => (row.tables !== null ? <Bdi className="tabular-nums">{formatNumber(row.tables, locale)}</Bdi> : <span className="text-muted">—</span>),
      sortValue: row => row.tables ?? -1,
    },
    {
      id: 'trashed',
      header: bi(locale, 'Saved state', 'الحالة المحفوظة'),
      cell: row =>
        row.trashed === null ? (
          <span className="text-muted">—</span>
        ) : row.trashed ? (
          <StatusBadge tone="warn" label={bi(locale, 'In trash', 'في السلة')} />
        ) : (
          <StatusBadge tone="ok" label={bi(locale, 'Active', 'نشط')} />
        ),
    },
    {
      id: 'drift',
      header: bi(locale, 'Drift', 'التزامن'),
      cell: row => <DriftBadge drift={row.drift} locale={locale} />,
      sortValue: row => row.drift,
    },
  ], [locale])

  const accountColumns = useMemo<DataTableColumn<OverviewAccountRow>[]>(() => [
    {
      id: 'account',
      header: bi(locale, 'Account', 'الحساب'),
      cell: row => <Tech>{row.account}</Tech>,
      sortValue: row => row.account,
      mobileRole: 'primary',
    },
    {
      id: 'owner',
      header: bi(locale, 'Owner', 'المالك'),
      cell: row => (row.owner ? <Tech>{row.owner}</Tech> : <span className="text-muted">root</span>),
      mobileRole: 'secondary',
    },
    {
      id: 'databases',
      header: bi(locale, 'Databases', 'القواعد'),
      numeric: true,
      cell: row => <Bdi className="tabular-nums">{formatNumber(row.databases, locale)}</Bdi>,
      sortValue: row => row.databases,
      mobileRole: 'metric',
    },
    {
      id: 'users',
      header: bi(locale, 'Users', 'المستخدمون'),
      numeric: true,
      cell: row => <Bdi className="tabular-nums">{formatNumber(row.users, locale)}</Bdi>,
      sortValue: row => row.users,
    },
    {
      id: 'grants',
      header: bi(locale, 'Grants', 'الصلاحيات'),
      numeric: true,
      cell: row => <Bdi className="tabular-nums">{formatNumber(row.grants, locale)}</Bdi>,
      sortValue: row => row.grants,
    },
    {
      id: 'size',
      header: bi(locale, 'Observed size', 'الحجم المرصود'),
      numeric: true,
      cell: row => (row.observedSizeBytes !== null ? <Bdi className="tabular-nums">{formatBytes(row.observedSizeBytes, locale)}</Bdi> : <span className="text-muted">—</span>),
      sortValue: row => row.observedSizeBytes ?? -1,
    },
  ], [locale])

  const maintColumns = useMemo<DataTableColumn<MaintenanceTableRow>[]>(() => [
    {
      id: 'name',
      header: bi(locale, 'Table', 'الجدول'),
      cell: row => <Tech>{row.name}</Tech>,
      sortValue: row => row.name,
      mobileRole: 'primary',
    },
    {
      id: 'engine',
      header: bi(locale, 'Engine', 'المحرك'),
      cell: row => (row.engine ? <Tech>{row.engine}</Tech> : <span className="text-muted">—</span>),
      mobileRole: 'secondary',
    },
    {
      id: 'result',
      header: bi(locale, 'Result', 'النتيجة'),
      cell: row => <StatusBadge tone={stateTone(row.result)} label={stateLabel(locale, row.result)} />,
      mobileRole: 'metric',
    },
    {
      id: 'message',
      header: bi(locale, 'Message', 'الرسالة'),
      cell: row => row.message ?? <span className="text-muted">—</span>,
    },
  ], [locale])

  const quotaColumns = useMemo<DataTableColumn<QuotaRow>[]>(() => [
    {
      id: 'database',
      header: bi(locale, 'Database', 'قاعدة البيانات'),
      cell: row => <Tech>{row.database}</Tech>,
      sortValue: row => row.database,
      mobileRole: 'primary',
    },
    {
      id: 'account',
      header: bi(locale, 'Account', 'الحساب'),
      cell: row => <Tech>{row.account}</Tech>,
      sortValue: row => row.account,
      mobileRole: 'secondary',
    },
    {
      id: 'size',
      header: bi(locale, 'Size', 'الحجم'),
      numeric: true,
      cell: row => (row.sizeBytes !== null ? <Bdi className="tabular-nums">{formatBytes(row.sizeBytes, locale)}</Bdi> : <span className="text-muted">{t('states.notMeasured')}</span>),
      sortValue: row => row.sizeBytes ?? -1,
      mobileRole: 'metric',
    },
    {
      id: 'limit',
      header: bi(locale, 'Limit', 'الحد'),
      numeric: true,
      cell: row =>
        row.limitMb === null
          ? bi(locale, 'No limit', 'بدون حد')
          : <Bdi className="tabular-nums">{formatBytes(row.limitMb * 1048576, locale)}</Bdi>,
    },
    {
      id: 'state',
      header: bi(locale, 'State', 'الحالة'),
      cell: row =>
        row.locked ? (
          <StatusBadge tone="bad" label={bi(locale, 'Writes blocked', 'الكتابة محظورة')} />
        ) : row.limitMb === null ? (
          <span className="text-muted">—</span>
        ) : row.sizeBytes === null ? (
          <span className="text-muted">{t('states.notMeasured')}</span>
        ) : (
          <StatusBadge tone="ok" label={bi(locale, 'Within limit', 'ضمن الحد')} />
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
        title: biTpl(locale, 'Completed {action} on {db}', 'اكتمل {action} على {db}', {
          action: maintAction,
          db: maintDb,
        }),
        tone: 'ok',
      })
    } catch (err) {
      setError(parseApiFailure(err, locale))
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
        title: biTpl(locale, 'Assigned objects to {account}', 'تم إسناد الكائنات إلى {account}', { account: res.account }),
        tone: 'ok',
      })
      await load()
    } catch (err) {
      setError(parseApiFailure(err, locale))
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
      pushToast({ title: bi(locale, 'Database quota updated.', 'تم تحديث حصة قاعدة البيانات.'), tone: 'ok' })
    } catch (err) {
      setError(parseApiFailure(err, locale))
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
          label: bi(locale, 'Refresh', 'تحديث'),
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
              label: bi(locale, 'Databases & drift', 'القواعد والتزامن'),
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
                    emptyTitle={bi(locale, 'No databases found', 'لا توجد قواعد بيانات')}
                    toolbarExtra={
                      <Select
                        ariaLabel={bi(locale, 'Filter by drift', 'تصفية حسب التزامن')}
                        value={driftFilter}
                        onValueChange={setDriftFilter}
                        className="w-44"
                        options={[
                          { value: '', label: bi(locale, 'All drift states', 'جميع الحالات') },
                          { value: 'in-sync', label: bi(locale, 'In sync', 'متزامن') },
                          { value: 'saved-only', label: bi(locale, 'Saved only', 'محفوظ فقط') },
                          { value: 'server-only', label: bi(locale, 'Server only', 'على الخادم فقط') },
                          { value: 'system', label: bi(locale, 'System', 'النظام') },
                          { value: 'unverified', label: bi(locale, 'Unverified', 'غير متحقق') },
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
              label: bi(locale, 'By account', 'حسب الحساب'),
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
              label: bi(locale, 'Check & repair', 'فحص وإصلاح'),
              content: (
                <div className="space-y-4">
                  <Card>
                    <CardHeader title={bi(locale, 'Database table maintenance', 'صيانة جداول قاعدة البيانات')} />
                    <CardBody className="space-y-4">
                      <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
                        <Field label={bi(locale, 'Database', 'قاعدة البيانات')}>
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
                        <Field label={bi(locale, 'Operation', 'العملية')}>
                          {({ id }) => (
                            <Select
                              id={id}
                              value={maintAction}
                              onValueChange={v => setMaintAction(v as 'check' | 'repair')}
                              disabled={busy}
                              options={[
                                { value: 'check', label: bi(locale, 'CHECK TABLE', 'فحص الجداول (CHECK)') },
                                { value: 'repair', label: bi(locale, 'REPAIR TABLE', 'إصلاح الجداول (REPAIR)') },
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
                          {bi(locale, 'Run operation', 'تنفيذ العملية')}
                        </Button>
                      </div>
                    </CardBody>
                  </Card>

                  <DataTable
                    rows={maintRows}
                    columns={maintColumns}
                    getRowId={r => r.name}
                    getRowLabel={r => r.name}
                    emptyTitle={bi(locale, 'No maintenance report yet', 'لا يوجد تقرير صيانة بعد')}
                    emptyDescription={bi(locale, 'Select an observed database and run CHECK or REPAIR.', 'اختر قاعدة بيانات مرصودة ونفذ الفحص أو الإصلاح.')}
                  />
                </div>
              ),
            },
            {
              value: 'ownership',
              label: bi(locale, 'Ownership map', 'تعيين الملكية'),
              content: (
                <Card>
                  <CardHeader
                    title={bi(locale, 'Assign unowned objects to an account', 'إسناد الكائنات غير المملوكة لحساب')}
                    subtitle={bi(
                      locale,
                      'Only databases and users that no account owns can be mapped. A name that starts with another account username stays with that account.',
                      'يمكن إسناد القواعد والمستخدمين الذين لا يملكهم أي حساب فقط. والاسم الذي يبدأ باسم مستخدم حساب آخر يبقى لذلك الحساب.',
                    )}
                  />
                  <CardBody className="space-y-4">
                    <div className="grid grid-cols-1 sm:grid-cols-3 gap-4">
                      <Field label={bi(locale, 'Account username', 'اسم مستخدم الحساب')}>
                        {({ id }) => <Input id={id} technicalLtr value={mapAccount} onChange={e => setMapAccount(e.target.value)} disabled={busy} />}
                      </Field>
                      <Field label={bi(locale, 'Databases (comma-separated)', 'قواعد البيانات (مفصولة بفواصل)')}>
                        {({ id }) => <Input id={id} technicalLtr value={mapDatabases} onChange={e => setMapDatabases(e.target.value)} disabled={busy} />}
                      </Field>
                      <Field label={bi(locale, 'Database users (comma-separated)', 'مستخدمو القواعد (مفصولة بفواصل)')}>
                        {({ id }) => <Input id={id} technicalLtr value={mapUsers} onChange={e => setMapUsers(e.target.value)} disabled={busy} />}
                      </Field>
                    </div>
                    <Button
                      size="sm"
                      variant="primary"
                      disabled={busy || !mapAccount.trim() || (!mapDatabases.trim() && !mapUsers.trim())}
                      onClick={() => void submitMap()}
                    >
                      {bi(locale, 'Assign to account', 'إسناد للحساب')}
                    </Button>
                  </CardBody>
                </Card>
              ),
            },
            {
              value: 'quotas',
              label: bi(locale, 'Size quotas', 'حصص المساحة'),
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
                    <CardHeader title={bi(locale, 'Database size limit', 'حد حجم قاعدة البيانات')} />
                    <CardBody className="flex flex-wrap items-end gap-4">
                      <Field label={bi(locale, 'Database', 'قاعدة البيانات')} className="min-w-[220px]">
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
                      <Field label={bi(locale, 'Limit (MiB)', 'الحد (MiB)')} className="w-40">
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
                        {bi(locale, 'Save limit', 'حفظ الحد')}
                      </Button>
                      <Button
                        size="sm"
                        variant="secondary"
                        disabled={busy || !quotaDb}
                        onClick={() => void updateQuota(null)}
                      >
                        {bi(locale, 'Remove limit', 'إزالة الحد')}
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
        title={bi(locale, 'Run REPAIR TABLE?', 'تنفيذ REPAIR TABLE؟')}
        description={bi(locale, 'The tables are locked and their files are rewritten. Damaged rows can be lost. This cannot be undone, so back up the database first.', 'تُقفل الجداول وتُعاد كتابة ملفاتها، وقد تُفقد صفوف تالفة. لا يمكن التراجع، لذا انسخ قاعدة البيانات أولًا.')}
        targetLabel={maintDb}
        destructive
        confirmLabel={bi(locale, 'Repair tables', 'إصلاح الجداول')}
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
      header: bi(locale, 'User', 'المستخدم'),
      cell: row => <Tech>{row.user}</Tech>,
      sortValue: row => row.user,
      mobileRole: 'primary',
    },
    {
      id: 'host',
      header: bi(locale, 'Host', 'المضيف'),
      cell: row => <Tech>{row.host}</Tech>,
      sortValue: row => row.host,
      mobileRole: 'secondary',
    },
    {
      id: 'account',
      header: bi(locale, 'Account', 'الحساب'),
      cell: row => (row.account ? <Tech>{row.account}</Tech> : <span className="text-muted">—</span>),
      sortValue: row => row.account ?? '',
    },
    {
      id: 'grants',
      header: bi(locale, 'Grants', 'الصلاحيات'),
      cell: row =>
        row.grants && row.grants.length > 0 ? (
          <div className="space-y-1">
            {row.grants.slice(0, 3).map(g => (
              <div key={g.database} className="text-[13px] leading-[20px]" title={g.privileges.join(', ')}>
                {g.database === '*' ? bi(locale, 'All databases', 'كل قواعد البيانات') : <Tech>{g.database}</Tech>}
              </div>
            ))}
            {row.grants.length > 3 && (
              <span className="text-[12px] text-muted">
                {biTpl(locale, '+{n} more', '+{n} أخرى', { n: formatNumber(row.grants.length - 3, locale) })}
              </span>
            )}
          </div>
        ) : (
          <span className="text-muted">—</span>
        ),
    },
    {
      id: 'drift',
      header: bi(locale, 'Drift', 'التزامن'),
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
      pushToast({ title: bi(locale, 'Access hosts saved.', 'تم حفظ مضيفي الوصول.'), tone: 'ok' })
    } catch (err) {
      setError(parseApiFailure(err, locale))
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
        title: biTpl(locale, 'Applied: {applied}, failed: {failed}', 'تم التطبيق: {applied}، فشل: {failed}', {
          applied: formatNumber(applied, locale),
          failed: formatNumber(failed, locale),
        }),
        tone: failed > 0 || report.pending.length > 0 ? 'warn' : 'ok',
      })
    } catch (err) {
      setError(parseApiFailure(err, locale))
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
          label: bi(locale, 'Refresh', 'تحديث'),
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
              label: bi(locale, 'Database users', 'مستخدمو قواعد البيانات'),
              content: (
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
                      ariaLabel={bi(locale, 'Filter by drift', 'تصفية حسب التزامن')}
                      value={driftFilter}
                      onValueChange={setDriftFilter}
                      className="w-44"
                      options={[
                        { value: '', label: bi(locale, 'All states', 'جميع الحالات') },
                        { value: 'in-sync', label: bi(locale, 'In sync', 'متزامن') },
                        { value: 'grants-differ', label: bi(locale, 'Grants differ', 'صلاحيات مختلفة') },
                        { value: 'saved-only', label: bi(locale, 'Saved only', 'محفوظ فقط') },
                        { value: 'server-only', label: bi(locale, 'Server only', 'على الخادم فقط') },
                        { value: 'system', label: bi(locale, 'System', 'النظام') },
                        { value: 'unverified', label: bi(locale, 'Unverified', 'غير متحقق') },
                      ]}
                    />
                  }
                />
              ),
            },
            {
              value: 'hosts',
              label: bi(locale, 'Additional access hosts', 'مضيفو الوصول الإضافيون'),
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
                    title={bi(locale, 'Global database access hosts', 'مضيفو الوصول العام لقواعد البيانات')}
                    subtitle={bi(
                      locale,
                      'Enter exact IP addresses or IPv4 CIDR ranges, one per line.',
                      'أدخل عناوين IP دقيقة أو نطاقات IPv4 CIDR، عنواناً واحداً في كل سطر.',
                    )}
                  />
                  <CardBody className="space-y-4">
                    <LiveFormNotice form={hostsForm} />
                    <Field label={bi(locale, 'Allowed hosts (one per line)', 'المضيفون المسموح بهم (سطر لكل عنوان)')}>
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
                        {bi(locale, 'Save list', 'حفظ القائمة')}
                      </Button>
                      <Button
                        size="sm"
                        variant="secondary"
                        disabled={busy || !hostsData || hostsData.hosts.length === 0}
                        onClick={() => setConfirmPush(true)}
                      >
                        {bi(locale, 'Push to all accounts', 'تطبيق على جميع الحسابات')}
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
        title={bi(locale, 'Push access hosts to every account?', 'تطبيق مضيفي الوصول على جميع الحسابات؟')}
        description={bi(
          locale,
          'Every active account database user can connect from these hosts, and firewall port 3306 opens to them. There is no single step back: you remove the access again for each account.',
          'يستطيع كل مستخدم قاعدة بيانات في الحسابات النشطة الاتصال من هذه العناوين، ويُفتح لها المنفذ 3306 في الجدار الناري. لا يوجد تراجع بخطوة واحدة: تُزال الصلاحية لكل حساب على حدة.',
        )}
        destructive
        confirmLabel={bi(locale, 'Push hosts', 'تطبيق العناوين')}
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
            ? biTpl(locale, 'Thread {id} terminated ({after}).', 'تم إنهاء الجلسة {id} ({after}).', { id: row.id, after: res.after })
            : biTpl(locale, 'Kill attempted on thread {id}; refresh to confirm.', 'تمت محاولة إنهاء الجلسة {id}؛ حدّث للتحقق.', { id: row.id }),
        tone: res.outcome === 'confirmed' ? 'ok' : 'warn',
      })
      await load()
    } catch (err) {
      setError(parseApiFailure(err, locale))
    } finally {
      setBusy(false)
    }
  }

  const columns = useMemo<DataTableColumn<DbProcessRow>[]>(() => [
    {
      id: 'id',
      header: bi(locale, 'ID', 'المعرف'),
      numeric: true,
      cell: row => <Bdi className="font-mono tabular-nums">{toAsciiDigits(String(row.id))}</Bdi>,
      sortValue: row => row.id,
      mobileRole: 'primary',
    },
    {
      id: 'user',
      header: bi(locale, 'User', 'المستخدم'),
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
      header: bi(locale, 'Account', 'الحساب'),
      cell: row => (row.account ? <Tech>{row.account}</Tech> : <span className="text-muted">—</span>),
    },
    {
      id: 'db',
      header: bi(locale, 'Database', 'القاعدة'),
      cell: row => (row.db ? <Tech>{row.db}</Tech> : <span className="text-muted">—</span>),
      sortValue: row => row.db ?? '',
    },
    {
      id: 'command',
      header: bi(locale, 'Command / state', 'الأمر / الحالة'),
      cell: row => (
        <div className="space-y-0.5">
          <div><Tech>{row.command}</Tech></div>
          {row.threadState && <div className="text-[12px] text-muted">{row.threadState}</div>}
        </div>
      ),
    },
    {
      id: 'time',
      header: bi(locale, 'Duration', 'المدة'),
      numeric: true,
      cell: row => <Bdi className="tabular-nums">{formatDuration(row.timeSeconds, locale)}</Bdi>,
      sortValue: row => row.timeSeconds,
      mobileRole: 'metric',
    },
    {
      id: 'actions',
      header: bi(locale, 'Actions', 'الإجراءات'),
      align: 'end',
      mobileRole: 'actions',
      cell: row =>
        row.protected ? (
          <StatusBadge
            tone="info"
            icon={<ShieldAlert className="size-3.5" aria-hidden="true" />}
            label={row.protectedReason ? bi(locale, 'System thread, protected', 'خيط نظام محمي') : bi(locale, 'Protected', 'محمي')}
          />
        ) : (
          <div className="flex flex-wrap justify-end gap-2">
            <Button
              size="sm"
              variant="secondary"
              disabled={busy}
              onClick={() => setKillTarget({ row, mode: 'query' })}
            >
              {bi(locale, 'Kill query', 'إنهاء الاستعلام')}
            </Button>
            <Button
              size="sm"
              variant="danger"
              disabled={busy}
              onClick={() => setKillTarget({ row, mode: 'connection' })}
            >
              {bi(locale, 'Kill connection', 'قطع الاتصال')}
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
          label: bi(locale, 'Refresh', 'تحديث'),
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
                    label: bi(locale, 'Observed at', 'وقت الرصد'),
                    value: <TimestampCell value={data.observed.observedAt} locale={locale} />,
                  },
                  {
                    id: 'count',
                    label: bi(locale, 'Active threads', 'الجلسات النشطة'),
                    value: formatNumber(data.processes?.length ?? 0, locale),
                  },
                  {
                    id: 'privacy',
                    label: bi(locale, 'Query text policy', 'سياسة نص الاستعلام'),
                    value: bi(locale, 'Hidden for privacy', 'مخفي للخصوصية'),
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
            emptyTitle={bi(locale, 'No active processes', 'لا توجد عمليات نشطة')}
            emptyDescription={bi(locale, 'No MariaDB client threads were reported.', 'لم يتم رصد أي جلسات عملاء MariaDB.')}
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
            ? bi(locale, 'Terminate running query?', 'إنهاء الاستعلام النشط؟')
            : bi(locale, 'Terminate database connection?', 'قطع اتصال قاعدة البيانات؟')
        }
        description={bi(
          locale,
          'The program using it gets an error and its unfinished work is lost.',
          'يتلقى البرنامج الذي يستخدمها خطأً ويُفقد عمله غير المكتمل.',
        )}
        targetLabel={killTarget ? `${killTarget.row.id} (${killTarget.row.user})` : ''}
        destructive
        confirmLabel={
          killTarget?.mode === 'query'
            ? bi(locale, 'Kill query', 'إنهاء الاستعلام')
            : bi(locale, 'Kill connection', 'قطع الاتصال')
        }
        onConfirm={executeKill}
      />
    </div>
  )
}
