import { ExternalLink, KeyRound, PauseCircle, PlayCircle, Plus, RefreshCw, SlidersHorizontal, Trash2 } from 'lucide-react'
import { useCallback, useEffect, useMemo, useState } from 'react'
import { useNavigate } from 'react-router'
import {
  ActionMenu,
  Bdi,
  Button,
  ConfirmDialog,
  DataTable,
  Dialog,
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
import { apiDelete, apiGet, apiPatch, apiPost } from '../../../lib/api-client.ts'
import { useAuth } from '../../../lib/auth-context.tsx'
import { formatBytes, formatDateTime, formatNumber } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import {
  bi,
  buildBreadcrumbs,
  computeQuotaPercent,
  effectiveAccountBandwidthLimit,
  effectiveAccountDiskLimit,
  extractErrorMessage,
  formatMibLimit,
  generateStrongPassword,
  isValidHandoffGrant,
  QuotaBar,
  submitXpanelHandoff,
  type AccountRecord,
  type AccountUsageEntry,
  type LimitValue,
  type PlanRecord,
  type ResellerRecord,
  type WorkspacePageProps,
} from './shared.tsx'

interface AccountsResponse {
  readonly accounts: readonly AccountRecord[]
  readonly accountUsage?: Readonly<Record<string, AccountUsageEntry>>
}

interface BulkResultResponse {
  readonly summary: {
    readonly applied: number
    readonly refused: number
    readonly reviewRequired: number
    readonly notAttempted: number
  }
}

export default function AccountsPage({ surface, section, page }: WorkspacePageProps) {
  const navigate = useNavigate()
  const { locale, t, tPage, tSection } = useI18n()
  const { principal, me, canAccessRoles } = useAuth()
  const { pushToast } = useToast()

  const isRoot = principal?.kind === 'root'
  const canCreate = canAccessRoles(['root', 'reseller:create-account'])
  const canEdit = canAccessRoles(['root', 'reseller:edit-account'])
  const canChangePlan = canAccessRoles(['root', 'reseller:change-plan'])
  const canSuspend = canAccessRoles(['root', 'reseller:suspend-account'])
  const canTerminate = canAccessRoles(['root', 'reseller:terminate-account'])
  const canChangePassword = canAccessRoles(['root', 'reseller:change-password'])
  const canUnlimited = canAccessRoles(['root', 'reseller:allow-unlimited-plans'])

  const [loading, setLoading] = useState(true)
  const [error, setError] = useState<{ message: string; unknownOutcome: boolean } | null>(null)
  const [accounts, setAccounts] = useState<readonly AccountRecord[]>([])
  const [usageById, setUsageById] = useState<Readonly<Record<string, AccountUsageEntry>>>({})
  const [plans, setPlans] = useState<readonly PlanRecord[]>([])
  const [resellers, setResellers] = useState<readonly ResellerRecord[]>([])

  const [statusFilter, setStatusFilter] = useState<string>('all')
  const [planFilter, setPlanFilter] = useState<string>('all')
  const [ownerFilter, setOwnerFilter] = useState<string>('all')

  const [editing, setEditing] = useState<AccountRecord | null>(null)
  const [editPlanId, setEditPlanId] = useState('')
  const [editContactEmail, setEditContactEmail] = useState('')
  const [editShell, setEditShell] = useState<'none' | 'jailed'>('jailed')
  const [editDiskMb, setEditDiskMb] = useState('')
  const [editBandwidthMb, setEditBandwidthMb] = useState('')
  const [savingEdit, setSavingEdit] = useState(false)

  const [newPassword, setNewPassword] = useState('')
  const [savingPassword, setSavingPassword] = useState(false)
  const [handoffPendingId, setHandoffPendingId] = useState<string | null>(null)

  const [suspendTarget, setSuspendTarget] = useState<readonly AccountRecord[] | null>(null)
  const [suspendReason, setSuspendReason] = useState('')
  const [suspending, setSuspending] = useState(false)
  const [unsuspendTarget, setUnsuspendTarget] = useState<readonly AccountRecord[] | null>(null)
  const [terminateTarget, setTerminateTarget] = useState<AccountRecord | null>(null)

  const load = useCallback(async () => {
    setLoading(true)
    setError(null)
    try {
      const accountsPath = isRoot ? '/api/accounts?includeUsage=1' : '/api/accounts'
      const [accRes, planRes, resellerRes] = await Promise.all([
        apiGet<AccountsResponse>(accountsPath),
        apiGet<{ plans: readonly PlanRecord[] }>('/api/plans'),
        apiGet<{ resellers: readonly ResellerRecord[] }>('/api/resellers').catch(() => ({ resellers: [] as ResellerRecord[] })),
      ])
      setAccounts(accRes.accounts ?? [])
      setUsageById(accRes.accountUsage ?? {})
      setPlans(planRes.plans ?? [])
      setResellers(resellerRes.resellers ?? [])
    } catch (err) {
      setError(extractErrorMessage(err, locale))
    } finally {
      setLoading(false)
    }
  }, [isRoot, locale])

  useEffect(() => {
    void load()
  }, [load])

  const plansById = useMemo(() => new Map(plans.map(p => [p.id, p])), [plans])
  const resellersById = useMemo(() => new Map(resellers.map(r => [r.id, r])), [resellers])

  const filteredAccounts = useMemo(() => {
    return accounts.filter((acc) => {
      if (statusFilter !== 'all' && acc.status !== statusFilter) return false
      if (planFilter !== 'all' && acc.planId !== planFilter) return false
      if (ownerFilter === 'root' && acc.ownerId !== null) return false
      if (ownerFilter !== 'all' && ownerFilter !== 'root' && acc.ownerId !== ownerFilter) return false
      return true
    })
  }, [accounts, statusFilter, planFilter, ownerFilter])

  const openEditor = useCallback((acc: AccountRecord) => {
    setEditing(acc)
    setEditPlanId(acc.planId)
    setEditContactEmail(acc.contactEmail)
    setEditShell(acc.shell)
    const diskOverride = acc.limits?.resources?.diskMb
    setEditDiskMb(diskOverride === undefined || diskOverride === null ? '' : String(diskOverride))
    const bwOverride = acc.limits?.resources?.bandwidthMbMonth
    setEditBandwidthMb(bwOverride === undefined || bwOverride === null ? '' : String(bwOverride))
    setNewPassword('')
  }, [])

  const parseOverrideInput = (raw: string): LimitValue | null | 'invalid' => {
    const trimmed = raw.trim().toLowerCase()
    if (!trimmed) return null
    if (trimmed === 'unlimited') return canUnlimited ? 'unlimited' : 'invalid'
    if (/^\d{1,10}$/.test(trimmed)) {
      const n = Number(trimmed)
      return n >= 1 ? n : 'invalid'
    }
    return 'invalid'
  }

  const handleSaveAccount = async () => {
    if (!editing || savingEdit) return
    const diskParsed = parseOverrideInput(editDiskMb)
    const bwParsed = parseOverrideInput(editBandwidthMb)
    if (diskParsed === 'invalid' || bwParsed === 'invalid') {
      pushToast({
        title: bi(locale, 'Invalid quota value', 'قيمة الحصة غير صالحة'),
        description: bi(locale, 'Enter a positive integer in MiB, "unlimited", or leave blank for plan default.', 'أدخل عددًا صحيحًا موجبًا بالميغابايت، أو "unlimited"، أو اتركه فارغًا لحد الخطة.'),
        tone: 'bad',
      })
      return
    }
    setSavingEdit(true)
    try {
      const patchPayload: Record<string, unknown> = {}
      if (canChangePlan && editPlanId && editPlanId !== editing.planId) patchPayload.planId = editPlanId
      if (editContactEmail.trim() !== editing.contactEmail) patchPayload.contactEmail = editContactEmail.trim()
      if (editShell !== editing.shell) patchPayload.shell = editShell
      if (Object.keys(patchPayload).length > 0) {
        await apiPatch(`/api/accounts/${editing.id}`, patchPayload)
      }

      const prevDisk = editing.limits?.resources?.diskMb ?? null
      const prevBw = editing.limits?.resources?.bandwidthMbMonth ?? null
      if (diskParsed !== prevDisk || bwParsed !== prevBw) {
        await apiPatch(`/api/accounts/${editing.id}/limits`, {
          resources: {
            ...(diskParsed !== prevDisk ? { diskMb: diskParsed } : {}),
            ...(bwParsed !== prevBw ? { bandwidthMbMonth: bwParsed } : {}),
          },
        })
      }

      pushToast({
        title: bi(locale, 'Account updated', 'تم تحديث الحساب'),
        description: editing.username,
        tone: 'ok',
      })
      setEditing(null)
      await load()
    } catch (err) {
      const info = extractErrorMessage(err, locale)
      pushToast({
        title: info.unknownOutcome ? t('states.unknownOutcomeTitle') : bi(locale, 'Update failed', 'تعذر تحديث الحساب'),
        description: info.message,
        tone: info.unknownOutcome ? 'warn' : 'bad',
      })
    } finally {
      setSavingEdit(false)
    }
  }

  const handleSetPassword = async () => {
    if (!editing || savingPassword) return
    if (newPassword.length < 8) {
      pushToast({
        title: bi(locale, 'Password too short', 'كلمة المرور قصيرة جدًا'),
        description: t('auth.passwordMinLength'),
        tone: 'bad',
      })
      return
    }
    setSavingPassword(true)
    try {
      await apiPost(`/api/accounts/${editing.id}/password`, { password: newPassword })
      setNewPassword('')
      pushToast({
        title: bi(locale, 'Password updated', 'تم تحديث كلمة المرور'),
        description: editing.username,
        tone: 'ok',
      })
    } catch (err) {
      const info = extractErrorMessage(err, locale)
      pushToast({
        title: bi(locale, 'Password update failed', 'تعذر تحديث كلمة المرور'),
        description: info.message,
        tone: info.unknownOutcome ? 'warn' : 'bad',
      })
    } finally {
      setSavingPassword(false)
    }
  }

  const handleImpersonate = useCallback(async (acc: AccountRecord) => {
    if (handoffPendingId) return
    setHandoffPendingId(acc.id)
    try {
      const grant = await apiPost<unknown>('/api/handoff/xpanel', { accountId: acc.id })
      if (!isValidHandoffGrant(grant)) {
        throw new Error(bi(locale, 'The xPanel handoff link could not be verified.', 'تعذر التحقق من رابط تمرير الجلسة إلى xPanel.'))
      }
      submitXpanelHandoff(grant)
      pushToast({
        title: bi(locale, 'Opened xPanel in a new tab', 'تم فتح xPanel في تبويب جديد'),
        description: acc.username,
        tone: 'ok',
      })
    } catch (err) {
      const info = extractErrorMessage(err, locale)
      pushToast({
        title: bi(locale, 'Could not open xPanel', 'تعذر فتح xPanel'),
        description: info.message,
        tone: 'bad',
      })
    } finally {
      setHandoffPendingId(null)
    }
  }, [handoffPendingId, locale, pushToast])

  const handleConfirmSuspend = async () => {
    if (!suspendTarget || suspendTarget.length === 0 || suspending) return
    setSuspending(true)
    try {
      const reason = suspendReason.trim()
      if (suspendTarget.length === 1) {
        await apiPost(`/api/accounts/${suspendTarget[0]!.id}/suspend`, reason ? { reason } : {})
        pushToast({
          title: bi(locale, 'Account suspended', 'تم تعليق الحساب'),
          description: suspendTarget[0]!.username,
          tone: 'ok',
        })
      } else {
        const res = await apiPost<BulkResultResponse>('/api/accounts/bulk-actions/suspend', {
          operationId: crypto.randomUUID(),
          accounts: suspendTarget.map(a => ({ id: a.id })),
          ...(reason ? { reason } : {}),
        })
        pushToast({
          title: bi(locale, 'Bulk suspension finished', 'انتهى التعليق الجماعي'),
          description: bi(
            locale,
            `${formatNumber(res.summary.applied, locale)} applied, ${formatNumber(res.summary.refused + res.summary.reviewRequired, locale)} not applied`,
            `تم تطبيق ${formatNumber(res.summary.applied, locale)}، تعذر تطبيق ${formatNumber(res.summary.refused + res.summary.reviewRequired, locale)}`,
          ),
          tone: res.summary.reviewRequired > 0 ? 'warn' : 'ok',
        })
      }
      setSuspendTarget(null)
      setSuspendReason('')
      await load()
    } catch (err) {
      const info = extractErrorMessage(err, locale)
      pushToast({
        title: info.unknownOutcome ? t('states.unknownOutcomeTitle') : bi(locale, 'Suspension failed', 'تعذر تعليق الحساب'),
        description: info.message,
        tone: info.unknownOutcome ? 'warn' : 'bad',
      })
    } finally {
      setSuspending(false)
    }
  }

  const handleConfirmUnsuspend = async () => {
    if (!unsuspendTarget || unsuspendTarget.length === 0) return
    if (unsuspendTarget.length === 1) {
      await apiPost(`/api/accounts/${unsuspendTarget[0]!.id}/unsuspend`, {})
      pushToast({
        title: bi(locale, 'Account unsuspended', 'تم إلغاء تعليق الحساب'),
        description: unsuspendTarget[0]!.username,
        tone: 'ok',
      })
    } else {
      const res = await apiPost<BulkResultResponse>('/api/accounts/bulk-actions/unsuspend', {
        operationId: crypto.randomUUID(),
        accounts: unsuspendTarget.map(a => ({ id: a.id })),
      })
      pushToast({
        title: bi(locale, 'Bulk unsuspension finished', 'انتهى إلغاء التعليق الجماعي'),
        description: bi(
          locale,
          `${formatNumber(res.summary.applied, locale)} applied, ${formatNumber(res.summary.refused + res.summary.reviewRequired, locale)} not applied`,
          `تم تطبيق ${formatNumber(res.summary.applied, locale)}، تعذر تطبيق ${formatNumber(res.summary.refused + res.summary.reviewRequired, locale)}`,
        ),
        tone: res.summary.reviewRequired > 0 ? 'warn' : 'ok',
      })
    }
    await load()
  }

  const columns = useMemo<DataTableColumn<AccountRecord>[]>(() => [
    {
      id: 'username',
      header: bi(locale, 'Account', 'الحساب'),
      sortValue: row => row.username,
      mobileRole: 'primary',
      cell: row => (
        <div className="min-w-0">
          <button
            type="button"
            onClick={() => openEditor(row)}
            className="font-mono font-semibold text-accent hover:underline cursor-pointer text-start min-h-[44px] sm:min-h-0 inline-flex items-center"
          >
            <Bdi>{row.username}</Bdi>
          </button>
          <div className="text-[12px] leading-[18px] text-muted font-mono">
            <Bdi>UID {formatNumber(row.uid, locale)}</Bdi>
          </div>
        </div>
      ),
    },
    {
      id: 'domain',
      header: bi(locale, 'Domain & IP', 'النطاق وعنوان IP'),
      sortValue: row => row.primaryDomain,
      mobileRole: 'secondary',
      cell: row => (
        <div className="min-w-0">
          <div className="font-mono text-[13px] leading-[20px] text-text truncate">
            <Bdi>{row.primaryDomain}</Bdi>
          </div>
          <div className="font-mono text-[12px] leading-[18px] text-muted">
            <Bdi>{row.ipv4}{row.ipv6 ? ` · ${row.ipv6}` : ''}</Bdi>
          </div>
        </div>
      ),
    },
    {
      id: 'plan',
      header: bi(locale, 'Plan & owner', 'الخطة والمالك'),
      sortValue: row => plansById.get(row.planId)?.name ?? '',
      cell: (row) => {
        const plan = plansById.get(row.planId)
        const ownerName = row.ownerId ? (resellersById.get(row.ownerId)?.username ?? row.ownerId.slice(0, 8)) : 'root'
        return (
          <div className="min-w-0">
            <div className="text-[14px] leading-[22px] text-text">{plan?.name ?? '—'}</div>
            <div className="text-[12px] leading-[18px] text-muted">
              <Bdi>{ownerName}</Bdi>
            </div>
          </div>
        )
      },
    },
    {
      id: 'usage',
      header: bi(locale, 'Disk & bandwidth', 'القرص والنطاق الترددي'),
      sortValue: row => usageById[row.id]?.disk.bytes ?? -1,
      mobileRole: 'metric',
      cell: (row) => {
        const plan = plansById.get(row.planId)
        const usage = usageById[row.id]
        const diskLimit = effectiveAccountDiskLimit(plan, row)
        const bwLimit = effectiveAccountBandwidthLimit(plan, row)
        const diskBytes = usage?.disk.state === 'read' ? usage.disk.bytes : null
        const bwBytes = usage?.traffic.state === 'read' ? usage.traffic.bytes : null
        return (
          <div className="min-w-[160px] space-y-1.5">
            <QuotaBar
              label={bi(locale, 'Disk', 'القرص')}
              usedLabel={diskBytes !== null ? <Bdi>{formatBytes(diskBytes, locale)}</Bdi> : '—'}
              limitLabel={<Bdi>{formatMibLimit(diskLimit, locale)}</Bdi>}
              percent={computeQuotaPercent(diskBytes, diskLimit)}
              locale={locale}
            />
            <div className="text-[12px] leading-[18px] text-muted tabular-nums">
              {bi(locale, 'BW', 'النطاق')}:{' '}
              <Bdi>{bwBytes !== null ? formatBytes(bwBytes, locale) : '—'}</Bdi> / <Bdi>{formatMibLimit(bwLimit, locale)}</Bdi>
            </div>
          </div>
        )
      },
    },
    {
      id: 'status',
      header: t('common.status'),
      sortValue: row => row.status,
      cell: row => (
        <StatusBadge
          tone={row.status === 'active' ? 'ok' : row.status === 'suspended' ? 'warn' : 'bad'}
          label={
            row.status === 'active'
              ? t('common.active')
              : row.status === 'suspended'
                ? bi(locale, 'Suspended', 'معلّق')
                : bi(locale, 'Terminating', 'قيد الإنهاء')
          }
        />
      ),
    },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: row => (
        <ActionMenu
          items={[
            ...(canEdit || canChangePlan || canChangePassword
              ? [{
                  id: 'edit',
                  label: bi(locale, 'Manage account', 'إدارة الحساب'),
                  icon: <SlidersHorizontal className="size-4" />,
                  onSelect: () => openEditor(row),
                }]
              : []),
            ...(!me?.impersonation && row.status === 'active'
              ? [{
                  id: 'impersonate',
                  label: bi(locale, 'Open xPanel', 'فتح xPanel'),
                  icon: <ExternalLink className="size-4" />,
                  disabled: handoffPendingId === row.id,
                  onSelect: () => { void handleImpersonate(row) },
                }]
              : []),
            ...(canSuspend && row.status === 'active'
              ? [{
                  id: 'suspend',
                  label: bi(locale, 'Suspend', 'تعليق'),
                  icon: <PauseCircle className="size-4" />,
                  onSelect: () => {
                    setSuspendReason('')
                    setSuspendTarget([row])
                  },
                }]
              : []),
            ...(canSuspend && row.status === 'suspended'
              ? [{
                  id: 'unsuspend',
                  label: bi(locale, 'Unsuspend', 'إلغاء التعليق'),
                  icon: <PlayCircle className="size-4" />,
                  onSelect: () => setUnsuspendTarget([row]),
                }]
              : []),
            ...(canTerminate && row.status !== 'terminating'
              ? [{
                  id: 'terminate',
                  label: bi(locale, 'Terminate', 'إنهاء الحساب'),
                  icon: <Trash2 className="size-4" />,
                  destructive: true,
                  onSelect: () => setTerminateTarget(row),
                }]
              : []),
          ]}
        />
      ),
    },
  ], [
    locale,
    t,
    plansById,
    resellersById,
    usageById,
    canEdit,
    canChangePlan,
    canChangePassword,
    canSuspend,
    canTerminate,
    me?.impersonation,
    handoffPendingId,
    openEditor,
    handleImpersonate,
  ])

  const bulkActions = useMemo<DataTableBulkAction<AccountRecord>[]>(() => {
    if (!canSuspend) return []
    return [
      {
        id: 'bulk-suspend',
        label: bi(locale, 'Suspend selected', 'تعليق المحدد'),
        variant: 'secondary',
        onAction: (selected) => {
          setSuspendReason('')
          setSuspendTarget(selected)
        },
      },
      {
        id: 'bulk-unsuspend',
        label: bi(locale, 'Unsuspend selected', 'إلغاء تعليق المحدد'),
        variant: 'secondary',
        onAction: (selected) => setUnsuspendTarget(selected),
      },
    ]
  }, [canSuspend, locale])

  const pageTitle = tPage(surface, page.id, page.name)
  const sectionTitle = tSection(surface, section.id, section.name)

  return (
    <div className="space-y-4">
      <PageHeader
        title={pageTitle}
        breadcrumbs={buildBreadcrumbs(surface, sectionTitle, pageTitle, page.route)}
        statusPill={<LiveReadState state={page.disposition ?? 'verified'} />}
        primaryAction={canCreate ? {
          label: bi(locale, 'Create account', 'إنشاء حساب'),
          icon: <Plus className="size-4" />,
          onClick: () => navigate('/whm/accounts/new'),
        } : undefined}
      />

      {error && <ErrorState message={error.message} unknownOutcome={error.unknownOutcome} onRetry={() => void load()} />}

      {loading ? (
        <TableSkeleton rows={6} columns={5} />
      ) : (
        <DataTable
          rows={filteredAccounts}
          columns={columns}
          getRowId={row => row.id}
          getRowLabel={row => row.username}
          selectable={canSuspend}
          bulkActions={bulkActions}
          searchable
          searchPlaceholder={bi(locale, 'Search username, domain, or IP...', 'ابحث باسم المستخدم أو النطاق أو IP...')}
          searchMatcher={(row, q) =>
            row.username.toLowerCase().includes(q)
            || row.primaryDomain.toLowerCase().includes(q)
            || row.ipv4.toLowerCase().includes(q)
            || (row.contactEmail?.toLowerCase().includes(q) ?? false)}
          toolbarExtra={
            <div className="flex flex-wrap items-center gap-2">
              <div className="w-36">
                <Select
                  ariaLabel={t('common.status')}
                  value={statusFilter}
                  onValueChange={setStatusFilter}
                  options={[
                    { value: 'all', label: bi(locale, 'All statuses', 'كل الحالات') },
                    { value: 'active', label: t('common.active') },
                    { value: 'suspended', label: bi(locale, 'Suspended', 'معلّق') },
                    { value: 'terminating', label: bi(locale, 'Terminating', 'قيد الإنهاء') },
                  ]}
                />
              </div>
              {plans.length > 0 && (
                <div className="w-40">
                  <Select
                    ariaLabel={bi(locale, 'Filter by plan', 'تصفية حسب الخطة')}
                    value={planFilter}
                    onValueChange={setPlanFilter}
                    options={[
                      { value: 'all', label: bi(locale, 'All plans', 'كل الخطط') },
                      ...plans.map(p => ({ value: p.id, label: p.name })),
                    ]}
                  />
                </div>
              )}
              {isRoot && resellers.length > 0 && (
                <div className="w-40">
                  <Select
                    ariaLabel={bi(locale, 'Filter by owner', 'تصفية حسب المالك')}
                    value={ownerFilter}
                    onValueChange={setOwnerFilter}
                    options={[
                      { value: 'all', label: bi(locale, 'All owners', 'كل المالكين') },
                      { value: 'root', label: 'root' },
                      ...resellers.map(r => ({ value: r.id, label: r.username })),
                    ]}
                  />
                </div>
              )}
              <Button variant="secondary" size="sm" leadingIcon={<RefreshCw className="size-4" />} onClick={() => void load()}>
                {t('common.refresh')}
              </Button>
            </div>
          }
          emptyTitle={bi(locale, 'No hosting accounts yet', 'لا توجد حسابات استضافة بعد')}
          emptyDescription={bi(locale, 'Create the first hosting account to provision websites, mail, and databases.', 'أنشئ أول حساب استضافة لتجهيز المواقع والبريد وقواعد البيانات.')}
          emptyAction={canCreate ? (
            <Button variant="primary" size="sm" onClick={() => navigate('/whm/accounts/new')}>
              {bi(locale, 'Create account', 'إنشاء حساب')}
            </Button>
          ) : undefined}
        />
      )}

      <Drawer
        open={editing !== null}
        onOpenChange={(open) => { if (!open) setEditing(null) }}
        title={editing ? editing.username : ''}
        description={editing ? `${editing.primaryDomain} · ${formatDateTime(editing.createdAt, locale)}` : undefined}
        footer={
          <>
            {!me?.impersonation && editing?.status === 'active' && (
              <Button
                variant="secondary"
                leadingIcon={<ExternalLink className="size-4" />}
                loading={handoffPendingId === editing.id}
                onClick={() => { if (editing) void handleImpersonate(editing) }}
              >
                {bi(locale, 'Open xPanel', 'فتح xPanel')}
              </Button>
            )}
            <Button variant="secondary" onClick={() => setEditing(null)} disabled={savingEdit}>
              {t('common.cancel')}
            </Button>
            {(canEdit || canChangePlan) && (
              <Button variant="primary" loading={savingEdit} onClick={() => void handleSaveAccount()}>
                {t('common.save')}
              </Button>
            )}
          </>
        }
      >
        {editing && (
          <div className="space-y-6">
            <div className="ds-form">
              <Field label={bi(locale, 'Hosting plan', 'خطة الاستضافة')}>
                {({ id }) => (
                  <Select
                    id={id}
                    value={editPlanId}
                    onValueChange={setEditPlanId}
                    disabled={!canChangePlan}
                    options={plans.map(p => ({ value: p.id, label: p.name }))}
                  />
                )}
              </Field>
              <Field label={bi(locale, 'Contact email', 'البريد الإلكتروني للتواصل')}>
                {({ id }) => (
                  <Input
                    id={id}
                    type="email"
                    technicalLtr
                    value={editContactEmail}
                    onChange={e => setEditContactEmail(e.target.value)}
                    disabled={!canEdit}
                  />
                )}
              </Field>
              <Field label={bi(locale, 'Shell access', 'صلاحية الصدفة (Shell)')}>
                {({ id }) => (
                  <Select
                    id={id}
                    value={editShell}
                    onValueChange={v => setEditShell(v as 'none' | 'jailed')}
                    disabled={!canEdit}
                    options={[
                      { value: 'jailed', label: bi(locale, 'Jailed shell', 'صدفة معزولة (Jailed)') },
                      { value: 'none', label: bi(locale, 'Disabled', 'معطّلة') },
                    ]}
                  />
                )}
              </Field>
              <Field
                label={bi(locale, 'Disk quota override (MiB)', 'تجاوز حصة القرص (MiB)')}
                hint={bi(locale, 'Leave blank to use plan limit, or enter "unlimited".', 'اتركه فارغًا لاستخدام حد الخطة، أو اكتب "unlimited".')}
              >
                {({ id, describedBy }) => (
                  <Input
                    id={id}
                    aria-describedby={describedBy}
                    technicalLtr
                    value={editDiskMb}
                    onChange={e => setEditDiskMb(e.target.value)}
                    placeholder={String(plansById.get(editPlanId)?.resources.diskMb ?? '')}
                    disabled={!canEdit}
                  />
                )}
              </Field>
              <Field
                label={bi(locale, 'Monthly bandwidth override (MiB)', 'تجاوز النطاق الترددي الشهري (MiB)')}
                hint={bi(locale, 'Leave blank to use plan limit, or enter "unlimited".', 'اتركه فارغًا لاستخدام حد الخطة، أو اكتب "unlimited".')}
              >
                {({ id, describedBy }) => (
                  <Input
                    id={id}
                    aria-describedby={describedBy}
                    technicalLtr
                    value={editBandwidthMb}
                    onChange={e => setEditBandwidthMb(e.target.value)}
                    placeholder={String(plansById.get(editPlanId)?.resources.bandwidthMbMonth ?? '')}
                    disabled={!canEdit}
                  />
                )}
              </Field>
            </div>

            {canChangePassword && (
              <div className="pt-4 border-t border-line space-y-3">
                <h2 className="m-0 text-[16px] leading-[24px] font-semibold text-text">
                  {bi(locale, 'Reset account password', 'إعادة تعيين كلمة مرور الحساب')}
                </h2>
                <Field label={t('auth.newPasswordLabel')}>
                  {({ id }) => (
                    <Input
                      id={id}
                      type="password"
                      allowPasswordToggle
                      autoComplete="new-password"
                      value={newPassword}
                      onChange={e => setNewPassword(e.target.value)}
                      placeholder={t('auth.passwordPlaceholder')}
                    />
                  )}
                </Field>
                <div className="flex flex-wrap items-center gap-2">
                  <Button
                    variant="secondary"
                    size="sm"
                    onClick={() => setNewPassword(generateStrongPassword())}
                  >
                    {bi(locale, 'Generate password', 'توليد كلمة مرور')}
                  </Button>
                  <Button
                    variant="primary"
                    size="sm"
                    leadingIcon={<KeyRound className="size-4" />}
                    loading={savingPassword}
                    onClick={() => void handleSetPassword()}
                  >
                    {bi(locale, 'Update password', 'تحديث كلمة المرور')}
                  </Button>
                </div>
              </div>
            )}
          </div>
        )}
      </Drawer>

      <Dialog
        open={suspendTarget !== null}
        onOpenChange={(open) => { if (!open && !suspending) setSuspendTarget(null) }}
        title={
          suspendTarget && suspendTarget.length > 1
            ? bi(locale, `Suspend ${formatNumber(suspendTarget.length, locale)} accounts`, `تعليق ${formatNumber(suspendTarget.length, locale)} حسابات`)
            : bi(locale, 'Suspend account', 'تعليق الحساب')
        }
        description={
          suspendTarget
            ? suspendTarget.map(a => a.username).join(', ')
            : undefined
        }
        footer={
          <>
            <Button variant="secondary" onClick={() => setSuspendTarget(null)} disabled={suspending}>
              {t('common.cancel')}
            </Button>
            <Button variant="primary" loading={suspending} onClick={() => void handleConfirmSuspend()}>
              {bi(locale, 'Suspend', 'تعليق')}
            </Button>
          </>
        }
      >
        <Field label={bi(locale, 'Reason (optional)', 'السبب (اختياري)')}>
          {({ id }) => (
            <Input
              id={id}
              value={suspendReason}
              onChange={e => setSuspendReason(e.target.value)}
              placeholder={bi(locale, 'Billing hold or maintenance', 'إجراء مالي أو صيانة')}
              maxLength={400}
            />
          )}
        </Field>
      </Dialog>

      <ConfirmDialog
        open={unsuspendTarget !== null}
        onOpenChange={(open) => { if (!open) setUnsuspendTarget(null) }}
        title={
          unsuspendTarget && unsuspendTarget.length > 1
            ? bi(locale, `Unsuspend ${formatNumber(unsuspendTarget.length, locale)} accounts`, `إلغاء تعليق ${formatNumber(unsuspendTarget.length, locale)} حسابات`)
            : bi(locale, 'Unsuspend account', 'إلغاء تعليق الحساب')
        }
        description={bi(locale, 'Selected suspended accounts will resume serving websites and mail.', 'ستعود الحسابات المعلقة المحددة إلى العمل واستقبال المواقع والبريد.')}
        targetLabel={unsuspendTarget?.map(a => a.username).join(', ')}
        confirmLabel={bi(locale, 'Unsuspend', 'إلغاء التعليق')}
        onConfirm={handleConfirmUnsuspend}
      />

      <ConfirmDialog
        open={terminateTarget !== null}
        onOpenChange={(open) => { if (!open) setTerminateTarget(null) }}
        title={bi(locale, 'Terminate account', 'إنهاء الحساب نهائيًا')}
        description={bi(locale, 'This permanently deletes the account, websites, mailboxes, and databases. Type the username below to confirm.', 'سيتم حذف الحساب والمواقع وصناديق البريد وقواعد البيانات نهائيًا. اكتب اسم المستخدم أدناه للتأكيد.')}
        targetLabel={terminateTarget?.username}
        requireTypedTarget
        destructive
        confirmLabel={bi(locale, 'Terminate', 'إنهاء الحساب')}
        onConfirm={async () => {
          if (!terminateTarget) return
          await apiDelete(`/api/accounts/${terminateTarget.id}`, { confirmUsername: terminateTarget.username })
          pushToast({
            title: bi(locale, 'Account terminated', 'تم إنهاء الحساب'),
            description: terminateTarget.username,
            tone: 'ok',
          })
          await load()
        }}
      />
    </div>
  )
}
