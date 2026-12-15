import { RefreshCw, SlidersHorizontal } from 'lucide-react'
import { useCallback, useEffect, useMemo, useState } from 'react'
import {
  Bdi,
  Button,
  ConfirmDialog,
  DataTable,
  Drawer,
  ErrorState,
  Field,
  Input,
  LiveReadState,
  PageHeader,
  Select,
  StatusBadge,
  TableSkeleton,
  useToast,
  type DataTableBulkAction,
  type DataTableColumn,
} from '../../../components/index.ts'
import { apiGet, apiPatch, apiPost } from '../../../lib/api-client.ts'
import { useAuth } from '../../../lib/auth-context.tsx'
import { formatBytes, formatDateTime, formatNumber, formatPercent } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import {
  bi,
  buildBreadcrumbs,
  effectiveAccountBandwidthLimit,
  extractErrorMessage,
  formatMibLimit,
  type AccountRecord,
  type LimitValue,
  type PlanRecord,
  type WorkspacePageProps,
} from './shared.tsx'

interface BandwidthTotals {
  readonly count: number
  readonly receivedBytes: number
  readonly sentBytes: number
}

interface BandwidthAccountRow {
  readonly username: string
  readonly domain: string
  readonly status: 'active' | 'suspended' | 'terminating'
  readonly month: {
    readonly web: BandwidthTotals | null
    readonly mail: BandwidthTotals | null
    readonly ftp: BandwidthTotals | null
  }
  readonly totalBytes: number | null
  readonly limitBytes: number | null
  readonly usedPercent: number | null
  readonly limitState: 'within' | 'near' | 'over' | 'unlimited' | 'unmeasured'
  readonly enforced: boolean
  readonly limited: boolean
  readonly customLimit: boolean
  readonly reliefThrough: string | null
}

interface BandwidthReport {
  readonly state: 'read' | 'partial' | 'unavailable'
  readonly month: string
  readonly since: string | null
  readonly updatedAt: string | null
  readonly pendingBytes: number
  readonly unavailableSites: number
  readonly skippedLines: number
  readonly accounts: readonly BandwidthAccountRow[]
}

interface CombinedBandwidthRow {
  readonly accountId: string
  readonly username: string
  readonly domain: string
  readonly status: AccountRecord['status']
  readonly planName: string
  readonly totalBytes: number | null
  readonly webBytes: number | null
  readonly mailBytes: number | null
  readonly ftpBytes: number | null
  readonly limitMb: LimitValue | undefined
  readonly usedPercent: number | null
  readonly limitState: 'within' | 'near' | 'over' | 'unlimited' | 'unmeasured'
  readonly customLimit: boolean
  readonly enforced: boolean
  readonly limited: boolean
  readonly reliefThrough: string | null
}

function isValidBandwidthReport(raw: unknown): raw is BandwidthReport {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return false
  const rec = raw as Record<string, unknown>
  return (
    (rec.state === 'read' || rec.state === 'partial' || rec.state === 'unavailable') &&
    Array.isArray(rec.accounts)
  )
}

export default function BandwidthPage({ surface, section, page }: WorkspacePageProps) {
  const { locale, t, tPage, tSection } = useI18n()
  const { principal, canAccessRoles } = useAuth()
  const { pushToast } = useToast()

  const isRoot = principal?.kind === 'root'
  const canEdit = canAccessRoles(['root', 'reseller:edit-account'])
  const canUnlimited = canAccessRoles(['root', 'reseller:allow-unlimited-plans'])

  const [loading, setLoading] = useState(true)
  const [error, setError] = useState<{ message: string; unknownOutcome: boolean } | null>(null)
  const [bandwidthError, setBandwidthError] = useState<{ message: string; unknownOutcome: boolean } | null>(null)
  const [report, setReport] = useState<BandwidthReport | null>(null)
  const [accounts, setAccounts] = useState<readonly AccountRecord[]>([])
  const [plans, setPlans] = useState<readonly PlanRecord[]>([])
  const [stateFilter, setStateFilter] = useState<string>('all')

  const [editingRow, setEditingRow] = useState<CombinedBandwidthRow | null>(null)
  const [limitInput, setLimitInput] = useState('')
  const [savingLimit, setSavingLimit] = useState(false)

  const [resetTargets, setResetTargets] = useState<readonly CombinedBandwidthRow[] | null>(null)
  const [reliefTargets, setReliefTargets] = useState<readonly CombinedBandwidthRow[] | null>(null)

  const load = useCallback(async () => {
    setLoading(true)
    setError(null)
    setBandwidthError(null)
    try {
      const [accRes, planRes, bwResult] = await Promise.all([
        apiGet<{ accounts: readonly AccountRecord[] }>('/api/accounts'),
        apiGet<{ plans: readonly PlanRecord[] }>('/api/plans'),
        isRoot
          ? apiGet<unknown>('/api/server/monitoring/bandwidth')
              .then(data => ({ ok: true as const, data }))
              .catch(err => ({ ok: false as const, err }))
          : Promise.resolve(null),
      ])
      setAccounts(accRes.accounts ?? [])
      setPlans(planRes.plans ?? [])
      if (!bwResult) {
        setReport(null)
      } else if (!bwResult.ok) {
        setReport(null)
        setBandwidthError(extractErrorMessage(bwResult.err, locale))
      } else if (isValidBandwidthReport(bwResult.data)) {
        setReport(bwResult.data)
      } else {
        setReport(null)
        setBandwidthError({
          message: bi(
            locale,
            'Live bandwidth metering data is unavailable from the host agent.',
            'بيانات قياس النطاق الترددي المباشرة غير متاحة من وكيل الخادم.',
          ),
          unknownOutcome: false,
        })
      }
    } catch (err) {
      setError(extractErrorMessage(err, locale))
    } finally {
      setLoading(false)
    }
  }, [isRoot, locale])

  useEffect(() => {
    void load()
  }, [load])

  const rows = useMemo<CombinedBandwidthRow[]>(() => {
    const plansById = new Map(plans.map(p => [p.id, p]))
    const reportByUser = new Map((report?.accounts ?? []).map(r => [r.username, r]))

    return accounts.map((acc) => {
      const plan = plansById.get(acc.planId)
      const measured = reportByUser.get(acc.username)
      const limitMb = effectiveAccountBandwidthLimit(plan, acc)
      const customLimit = acc.limits?.resources?.bandwidthMbMonth !== undefined
      const sumSource = (s: BandwidthTotals | null | undefined) => (s ? s.receivedBytes + s.sentBytes : null)
      const fallbackLimitState: CombinedBandwidthRow['limitState'] = limitMb === 'unlimited' ? 'unlimited' : 'unmeasured'

      return {
        accountId: acc.id,
        username: acc.username,
        domain: acc.primaryDomain,
        status: acc.status,
        planName: plan?.name ?? '—',
        totalBytes: measured?.totalBytes ?? null,
        webBytes: sumSource(measured?.month?.web),
        mailBytes: sumSource(measured?.month?.mail),
        ftpBytes: sumSource(measured?.month?.ftp),
        limitMb,
        usedPercent: measured?.usedPercent ?? null,
        limitState: measured?.limitState ?? fallbackLimitState,
        customLimit: measured?.customLimit ?? customLimit,
        enforced: measured?.enforced ?? Boolean(plan?.enforceBandwidth),
        limited: measured?.limited ?? Boolean(acc.bandwidthLimitedMonth),
        reliefThrough: measured?.reliefThrough ?? acc.bandwidthReliefDate ?? null,
      }
    })
  }, [accounts, plans, report])

  const filteredRows = useMemo(() => {
    if (stateFilter === 'all') return rows
    if (stateFilter === 'custom') return rows.filter(r => r.customLimit)
    return rows.filter(r => r.limitState === stateFilter)
  }, [rows, stateFilter])

  const openEditDrawer = useCallback((row: CombinedBandwidthRow) => {
    setEditingRow(row)
    const acc = accounts.find(a => a.id === row.accountId)
    const override = acc?.limits?.resources?.bandwidthMbMonth
    setLimitInput(override === undefined || override === null ? '' : String(override))
  }, [accounts])

  const handleSaveLimit = async () => {
    if (!editingRow || savingLimit) return
    const trimmed = limitInput.trim().toLowerCase()
    let nextVal: LimitValue | null
    if (!trimmed) {
      nextVal = null
    } else if (trimmed === 'unlimited') {
      if (!canUnlimited) {
        pushToast({ title: bi(locale, 'Unlimited limit requires privilege', 'الحد غير المحدود يتطلب صلاحية'), tone: 'bad' })
        return
      }
      nextVal = 'unlimited'
    } else if (/^\d{1,10}$/.test(trimmed) && Number(trimmed) >= 1) {
      nextVal = Number(trimmed)
    } else {
      pushToast({
        title: bi(locale, 'Invalid limit', 'قيمة الحد غير صالحة'),
        description: bi(locale, 'Enter MiB/month (>= 1), "unlimited", or blank to reset to plan.', 'أدخل القيمة بالميغابايت/شهر، أو "unlimited"، أو اتركه فارغًا للعودة لحد الخطة.'),
        tone: 'bad',
      })
      return
    }

    setSavingLimit(true)
    try {
      await apiPatch(`/api/accounts/${editingRow.accountId}/limits`, {
        resources: { bandwidthMbMonth: nextVal },
      })
      pushToast({
        title: bi(locale, 'Bandwidth limit updated', 'تم تحديث حد النطاق الترددي'),
        description: editingRow.username,
        tone: 'ok',
      })
      setEditingRow(null)
      await load()
    } catch (err) {
      const info = extractErrorMessage(err, locale)
      pushToast({
        title: bi(locale, 'Update failed', 'تعذر التحديث'),
        description: info.message,
        tone: info.unknownOutcome ? 'warn' : 'bad',
      })
    } finally {
      setSavingLimit(false)
    }
  }

  const columns = useMemo<DataTableColumn<CombinedBandwidthRow>[]>(() => [
    {
      id: 'account',
      header: bi(locale, 'Account', 'الحساب'),
      sortValue: r => r.username,
      mobileRole: 'primary',
      cell: r => (
        <div className="min-w-0">
          <div className="font-mono font-semibold text-text">
            <Bdi>{r.username}</Bdi>
          </div>
          <div className="font-mono text-[12px] leading-[18px] text-muted truncate">
            <Bdi>{r.domain}</Bdi>
          </div>
        </div>
      ),
    },
    {
      id: 'usage',
      header: bi(locale, 'Monthly usage', 'الاستهلاك الشهري'),
      sortValue: r => r.totalBytes ?? -1,
      numeric: true,
      mobileRole: 'metric',
      cell: r => (
        <div className="min-w-0">
          <div className="font-semibold text-text tabular-nums">
            {r.totalBytes !== null ? <Bdi>{formatBytes(r.totalBytes, locale)}</Bdi> : '—'}
          </div>
          {r.totalBytes !== null && (
            <div className="text-[12px] leading-[18px] text-muted tabular-nums">
              {bi(locale, 'Web', 'ويب')}: <Bdi>{r.webBytes !== null ? formatBytes(r.webBytes, locale) : '—'}</Bdi> · {bi(locale, 'Mail', 'بريد')}: <Bdi>{r.mailBytes !== null ? formatBytes(r.mailBytes, locale) : '—'}</Bdi>
            </div>
          )}
        </div>
      ),
    },
    {
      id: 'limit',
      header: bi(locale, 'Monthly limit', 'الحد الشهري'),
      sortValue: r => (r.limitMb === 'unlimited' ? Number.MAX_SAFE_INTEGER : (r.limitMb ?? -1)),
      mobileRole: 'secondary',
      cell: r => (
        <div className="flex flex-wrap items-center gap-2">
          <span className="tabular-nums text-text">
            <Bdi>{formatMibLimit(r.limitMb, locale)}</Bdi>
          </span>
          {r.customLimit && (
            <StatusBadge tone="info" label={bi(locale, 'Custom', 'مخصص')} />
          )}
        </div>
      ),
    },
    {
      id: 'state',
      header: t('common.status'),
      sortValue: r => r.usedPercent ?? -1,
      cell: r => {
        const tone = r.limitState === 'over'
          ? 'bad'
          : r.limitState === 'near'
            ? 'warn'
            : r.limitState === 'within' || r.limitState === 'unlimited'
              ? 'ok'
              : 'neutral'
        const label = r.limitState === 'over'
          ? bi(locale, 'Over limit', 'متجاوز للحد')
          : r.limitState === 'near'
            ? bi(locale, 'Near limit', 'قريب من الحد')
            : r.limitState === 'unlimited'
              ? bi(locale, 'Unlimited', 'غير محدود')
              : r.limitState === 'within'
                ? (r.usedPercent !== null ? formatPercent(r.usedPercent, locale) : bi(locale, 'Within limit', 'ضمن الحد'))
                : bi(locale, 'Unmeasured', 'غير مقاس')
        return (
          <div className="flex flex-wrap items-center gap-1.5">
            <StatusBadge tone={tone} label={label} />
            {r.limited && <StatusBadge tone="bad" label={bi(locale, 'Limited', 'مقيد')} />}
            {r.reliefThrough && <StatusBadge tone="info" label={bi(locale, `Relief: ${r.reliefThrough}`, `إعفاء: ${r.reliefThrough}`)} />}
          </div>
        )
      },
    },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: r => (
        <div className="flex items-center justify-end gap-2">
          {canEdit && (
            <Button
              variant="secondary"
              size="sm"
              leadingIcon={<SlidersHorizontal className="size-3.5" />}
              onClick={() => openEditDrawer(r)}
            >
              {t('common.edit')}
            </Button>
          )}
        </div>
      ),
    },
  ], [locale, t, canEdit, openEditDrawer])

  const bulkActions = useMemo<DataTableBulkAction<CombinedBandwidthRow>[]>(() => {
    if (!isRoot) return []
    return [
      {
        id: 'reset',
        label: bi(locale, 'Reset custom limits', 'إعادة ضبط الحدود المخصصة'),
        variant: 'secondary',
        onAction: selected => setResetTargets(selected),
      },
      {
        id: 'relief',
        label: bi(locale, 'Grant today relief', 'منح إعفاء اليوم'),
        variant: 'secondary',
        onAction: selected => setReliefTargets(selected),
      },
    ]
  }, [isRoot, locale])

  const pageTitle = tPage(surface, page.id, page.name)
  const sectionTitle = tSection(surface, section.id, section.name)

  return (
    <div className="space-y-4">
      <PageHeader
        title={pageTitle}
        breadcrumbs={buildBreadcrumbs(surface, sectionTitle, pageTitle, page.route)}
        statusPill={
          <LiveReadState
            state={isRoot && (bandwidthError !== null || report?.state === 'unavailable') ? 'host-gated' : (page.disposition ?? 'verified')}
          />
        }
      />

      {error && <ErrorState message={error.message} unknownOutcome={error.unknownOutcome} onRetry={() => void load()} />}
      {!error && bandwidthError && (
        <ErrorState
          message={bandwidthError.message}
          unknownOutcome={bandwidthError.unknownOutcome}
          onRetry={() => void load()}
        />
      )}
      {!error && !bandwidthError && isRoot && report?.state === 'unavailable' && (
        <ErrorState
          message={bi(
            locale,
            'Bandwidth telemetry is currently unavailable from the host metering ledger.',
            'قياسات النطاق الترددي غير متاحة حاليًا من سجل القياس على الخادم.',
          )}
          onRetry={() => void load()}
        />
      )}

      {loading ? (
        <TableSkeleton rows={6} columns={5} />
      ) : (
        <DataTable
          rows={filteredRows}
          columns={columns}
          getRowId={r => r.accountId}
          getRowLabel={r => r.username}
          selectable={isRoot}
          bulkActions={bulkActions}
          searchable
          searchPlaceholder={bi(locale, 'Search account or domain...', 'ابحث بالحساب أو النطاق...')}
          searchMatcher={(r, q) => r.username.toLowerCase().includes(q) || r.domain.toLowerCase().includes(q)}
          toolbarExtra={
            <div className="flex flex-wrap items-center gap-3">
              {report?.month && (
                <span className="text-[12px] leading-[18px] text-muted tabular-nums" data-ds-ts={report.updatedAt ? 'true' : undefined}>
                  <Bdi>{report.month}</Bdi>
                  {report.updatedAt ? <> · <Bdi>{formatDateTime(report.updatedAt, locale)}</Bdi></> : null}
                </span>
              )}
              <div className="w-44">
                <Select
                  ariaLabel={t('common.filter')}
                  value={stateFilter}
                  onValueChange={setStateFilter}
                  options={[
                    { value: 'all', label: bi(locale, 'All accounts', 'كل الحسابات') },
                    { value: 'over', label: bi(locale, 'Over limit', 'متجاوز للحد') },
                    { value: 'near', label: bi(locale, 'Near limit', 'قريب من الحد') },
                    { value: 'within', label: bi(locale, 'Within limit', 'ضمن الحد') },
                    { value: 'custom', label: bi(locale, 'Custom limits', 'حدود مخصصة') },
                    { value: 'unmeasured', label: bi(locale, 'Unmeasured', 'غير مقاس') },
                  ]}
                />
              </div>
              <Button variant="secondary" size="sm" leadingIcon={<RefreshCw className="size-4" />} onClick={() => void load()}>
                {t('common.refresh')}
              </Button>
            </div>
          }
          emptyTitle={bi(locale, 'No bandwidth rows', 'لا توجد بيانات نطاق ترددي')}
          emptyDescription={bi(locale, 'Accounts will appear here once provisioned.', 'ستظهر الحسابات هنا بعد إنشائها.')}
        />
      )}

      <Drawer
        open={editingRow !== null}
        onOpenChange={(open) => { if (!open) setEditingRow(null) }}
        title={editingRow ? editingRow.username : ''}
        description={editingRow ? `${editingRow.domain} · ${editingRow.planName}` : undefined}
        footer={
          <>
            <Button variant="secondary" onClick={() => setEditingRow(null)} disabled={savingLimit}>
              {t('common.cancel')}
            </Button>
            <Button variant="primary" loading={savingLimit} onClick={() => void handleSaveLimit()}>
              {t('common.save')}
            </Button>
          </>
        }
      >
        {editingRow && (
          <div className="ds-form">
            <Field
              label={bi(locale, 'Monthly bandwidth limit (MiB)', 'حد النطاق الترددي الشهري (MiB)')}
              hint={bi(locale, 'Enter MiB/month, "unlimited", or leave empty to inherit plan default.', 'أدخل القيمة بالميغابايت/شهر، أو "unlimited"، أو اتركه فارغًا لاستخدام حد الخطة.')}
            >
              {({ id, describedBy }) => (
                <Input
                  id={id}
                  aria-describedby={describedBy}
                  technicalLtr
                  value={limitInput}
                  onChange={e => setLimitInput(e.target.value)}
                  placeholder={editingRow.limitMb ? String(editingRow.limitMb) : '51200'}
                />
              )}
            </Field>
          </div>
        )}
      </Drawer>

      <ConfirmDialog
        open={resetTargets !== null}
        onOpenChange={(open) => { if (!open) setResetTargets(null) }}
        title={bi(locale, 'Reset custom bandwidth limits', 'إعادة ضبط حدود النطاق الترددي المخصصة')}
        description={bi(locale, 'Selected accounts will revert to their package bandwidth limit.', 'ستعود الحسابات المحددة إلى حد النطاق الترددي في خطتها.')}
        targetLabel={resetTargets?.map(r => r.username).join(', ')}
        confirmLabel={bi(locale, 'Reset', 'إعادة الضبط')}
        onConfirm={async () => {
          if (!resetTargets) return
          await apiPost('/api/accounts/bandwidth/reset', { accounts: resetTargets.map(r => r.accountId) })
          pushToast({
            title: bi(locale, 'Bandwidth limits reset', 'تمت إعادة ضبط الحدود'),
            description: formatNumber(resetTargets.length, locale),
            tone: 'ok',
          })
          await load()
        }}
      />

      <ConfirmDialog
        open={reliefTargets !== null}
        onOpenChange={(open) => { if (!open) setReliefTargets(null) }}
        title={bi(locale, 'Grant bandwidth relief for today', 'منح إعفاء من حد النطاق الترددي لليوم')}
        description={bi(locale, 'Temporarily lifts bandwidth limit enforcement through today UTC.', 'يرفع تقييد النطاق الترددي مؤقتًا حتى نهاية اليوم بتوقيت UTC.')}
        targetLabel={reliefTargets?.map(r => r.username).join(', ')}
        confirmLabel={bi(locale, 'Grant relief', 'منح الإعفاء')}
        onConfirm={async () => {
          if (!reliefTargets) return
          await apiPost('/api/accounts/bandwidth/relief', { accounts: reliefTargets.map(r => r.accountId) })
          pushToast({
            title: bi(locale, 'Bandwidth relief granted', 'تم منح الإعفاء'),
            description: formatNumber(reliefTargets.length, locale),
            tone: 'ok',
          })
          await load()
        }}
      />
    </div>
  )
}
