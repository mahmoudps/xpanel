import { ArchiveRestore, ExternalLink, FolderInput, KeyRound, PauseCircle, PlayCircle, Plus, RefreshCw, SlidersHorizontal, Trash2 } from 'lucide-react'
import { useCallback, useMemo, useState } from 'react'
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
  FormScope,
  Input,
  LiveReadState,
  PageHeader,
  Select,
  StatusBadge,
  TableSkeleton,
  useForm,
  useToast,
  type DataTableBulkAction,
  type DataTableColumn,
} from '../../../components/index.ts'
import { apiDelete, apiGet, apiPatch, apiPost, readIfAllowed } from '../../../lib/api-client.ts'
import { useAuth } from '../../../lib/auth-context.tsx'
import { formatBytes, formatDateTime, formatNumber } from '../../../lib/formatters.ts'
import { isEmail, PASSWORD_MIN } from '../../../lib/form-rules.ts'
import { translate, useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { BulkChangeDialog, type BulkChange } from './BulkChangeDialog.tsx'
import { HomeMoveDialog } from './HomeMoveDialog.tsx'
import {
  buildBreadcrumbs,
  computeQuotaPercent,
  effectiveAccountBandwidthLimit,
  effectiveAccountDiskLimit,
  extractErrorMessage,
  formatMibLimit,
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
import './messages.ts'

interface RetainedAccount {
  readonly id: string
  readonly username: string
  readonly primaryDomain: string
  readonly movedAt: string
  readonly retainedImports: number
  readonly restorePending: boolean
  readonly wasSuspended: boolean
}

type TrashChange = {
  readonly account: Pick<AccountRecord, 'id' | 'username'>
  readonly revision: number
}

const trashPath = '/api/server/account-trash'

interface AccountsResponse {
  readonly revision: number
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
  const canTrash = isRoot && !me?.impersonation
  const canTerminate = !isRoot && canAccessRoles(['reseller:terminate-account'])
  const [trashOpen, setTrashOpen] = useState(false)
  const [change, setChange] = useState<TrashChange | null>(null)
  const [restoringId, setRestoringId] = useState<string | null>(null)
  const trash = useLiveResource(
    async (signal) => canTrash && trashOpen
      ? apiGet<{ accounts: readonly RetainedAccount[], revision: number }>(trashPath, { signal })
      : null,
    { deps: [canTrash, trashOpen] },
  )
  const canChangePassword = canAccessRoles(['root', 'reseller:change-password'])
  const canUnlimited = canAccessRoles(['root', 'reseller:allow-unlimited-plans'])

  const { data, loading, error: loadError, reload: load, apply } = useLiveResource(
    async (signal) => {
      const accountsPath = isRoot ? '/api/accounts?includeUsage=1' : '/api/accounts'
      const [accRes, planRes, resellerRes] = await Promise.all([
        apiGet<AccountsResponse>(accountsPath, { signal }),
        apiGet<{ plans: readonly PlanRecord[] }>('/api/plans', { signal }),
        readIfAllowed(apiGet<{ resellers: readonly ResellerRecord[] }>('/api/resellers', { signal }), { resellers: [] }),
      ])
      return {
        revision: accRes.revision,
        accounts: accRes.accounts ?? [],
        usageById: accRes.accountUsage ?? {},
        plans: planRes.plans ?? [],
        resellers: resellerRes.resellers ?? [],
      }
    },
    { topics: ['state', 'job'], deps: [isRoot] },
  )
  const accounts: readonly AccountRecord[] = data?.accounts ?? []
  const usageById: Readonly<Record<string, AccountUsageEntry>> = data?.usageById ?? {}
  const plans: readonly PlanRecord[] = data?.plans ?? []
  const resellers: readonly ResellerRecord[] = data?.resellers ?? []
  const error = useMemo(() => (loadError ? extractErrorMessage(loadError, locale) : null), [loadError, locale])

  // The list read also measures usage on the host, so the row follows what the change itself answered.
  const showAccount = useCallback((account: AccountRecord, limits?: AccountRecord['limits'] | null) => {
    apply(current => ({
      ...current,
      accounts: current.accounts.map(row => row.id === account.id
        ? { ...row, ...account, ...(limits !== undefined && { limits: limits ?? undefined }) }
        : row),
    }))
  }, [apply])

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
  const passwordForm = useForm()
  const [handoffPendingId, setHandoffPendingId] = useState<string | null>(null)

  const [suspendTarget, setSuspendTarget] = useState<readonly AccountRecord[] | null>(null)
  const [suspendReason, setSuspendReason] = useState('')
  const [suspending, setSuspending] = useState(false)
  const [terminateTarget, setTerminateTarget] = useState<AccountRecord | null>(null)
  const [homeMove, setHomeMove] = useState<AccountRecord | null>(null)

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

  const overrideProblem = (raw: string) =>
    (parseOverrideInput(raw) === 'invalid' ? translate(locale, 'xwhmAccounts.accounts.enterPositiveIntegerMibUnlimited') : null)

  const handleSaveAccount = async () => {
    if (!editing || savingEdit) return
    const diskParsed = parseOverrideInput(editDiskMb)
    const bwParsed = parseOverrideInput(editBandwidthMb)
    if (diskParsed === 'invalid' || bwParsed === 'invalid') return
    setSavingEdit(true)
    try {
      const patchPayload: Record<string, unknown> = {}
      if (canChangePlan && editPlanId && editPlanId !== editing.planId) patchPayload.planId = editPlanId
      if (editContactEmail.trim() !== editing.contactEmail) patchPayload.contactEmail = editContactEmail.trim()
      if (editShell !== editing.shell) patchPayload.shell = editShell
      if (Object.keys(patchPayload).length > 0) {
        const { account } = await apiPatch<{ account: AccountRecord }>(`/api/accounts/${editing.id}`, patchPayload)
        showAccount(account)
      }

      const prevDisk = editing.limits?.resources?.diskMb ?? null
      const prevBw = editing.limits?.resources?.bandwidthMbMonth ?? null
      if (diskParsed !== prevDisk || bwParsed !== prevBw) {
        const saved = await apiPatch<{ account: AccountRecord; limits: AccountRecord['limits'] | null }>(`/api/accounts/${editing.id}/limits`, {
          resources: {
            ...(diskParsed !== prevDisk ? { diskMb: diskParsed } : {}),
            ...(bwParsed !== prevBw ? { bandwidthMbMonth: bwParsed } : {}),
          },
        })
        showAccount(saved.account, saved.limits)
      }

      pushToast({
        title: translate(locale, 'xwhmAccounts.accounts.accountUpdated'),
        description: editing.username,
        tone: 'ok',
      })
      setEditing(null)
      await load()
    } catch (err) {
      const info = extractErrorMessage(err, locale)
      pushToast({
        title: info.unknownOutcome ? t('states.unknownOutcomeTitle') : translate(locale, 'xwhmAccounts.accounts.updateFailed'),
        description: info.message,
        tone: info.unknownOutcome ? 'warn' : 'bad',
      })
    } finally {
      setSavingEdit(false)
    }
  }

  const handleSetPassword = async () => {
    if (!editing || savingPassword || !passwordForm.check()) return
    setSavingPassword(true)
    try {
      await apiPost(`/api/accounts/${editing.id}/password`, { password: newPassword })
      setNewPassword('')
      pushToast({
        title: translate(locale, 'xwhmAccounts.accounts.passwordUpdated'),
        description: editing.username,
        tone: 'ok',
      })
    } catch (err) {
      const info = extractErrorMessage(err, locale)
      pushToast({
        title: translate(locale, 'xwhmAccounts.accounts.passwordUpdateFailed'),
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
        throw new Error(translate(locale, 'xwhmAccounts.accounts.xpanelHandoffLinkCouldNot'))
      }
      submitXpanelHandoff(grant)
      pushToast({
        title: translate(locale, 'xwhmAccounts.accounts.openedXpanelNewTab'),
        description: acc.username,
        tone: 'ok',
      })
    } catch (err) {
      const info = extractErrorMessage(err, locale)
      pushToast({
        title: translate(locale, 'xwhmAccounts.accounts.couldNotOpenXpanel'),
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
        const { account } = await apiPost<{ account: AccountRecord }>(`/api/accounts/${suspendTarget[0]!.id}/suspend`, reason ? { reason } : {})
        showAccount(account)
        pushToast({
          title: translate(locale, 'xwhmAccounts.accounts.accountSuspended'),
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
          title: translate(locale, 'xwhmAccounts.accounts.bulkSuspensionFinished'),
          description: translate(locale, 'xwhmAccounts.accounts.appliedAppliedRefusedNotApplied', { applied: formatNumber(res.summary.applied, locale), refused: formatNumber(res.summary.refused + res.summary.reviewRequired, locale) }),
          tone: res.summary.reviewRequired > 0 ? 'warn' : 'ok',
        })
      }
      setSuspendTarget(null)
      setSuspendReason('')
      await load()
    } catch (err) {
      const info = extractErrorMessage(err, locale)
      pushToast({
        title: info.unknownOutcome ? t('states.unknownOutcomeTitle') : translate(locale, 'xwhmAccounts.accounts.suspensionFailed'),
        description: info.message,
        tone: info.unknownOutcome ? 'warn' : 'bad',
      })
    } finally {
      setSuspending(false)
    }
  }

  const handleUnsuspend = useCallback(async (accounts: readonly AccountRecord[]) => {
    try {
      if (accounts.length === 1) {
        const { account } = await apiPost<{ account: AccountRecord }>(`/api/accounts/${accounts[0]!.id}/unsuspend`, {})
        showAccount(account)
        pushToast({
          title: translate(locale, 'xwhmAccounts.accounts.accountUnsuspended'),
          description: accounts[0]!.username,
          tone: 'ok',
        })
      } else {
        const res = await apiPost<BulkResultResponse>('/api/accounts/bulk-actions/unsuspend', {
          operationId: crypto.randomUUID(),
          accounts: accounts.map(a => ({ id: a.id })),
        })
        pushToast({
          title: translate(locale, 'xwhmAccounts.accounts.bulkUnsuspensionFinished'),
          description: translate(locale, 'xwhmAccounts.accounts.appliedAppliedRefusedNotApplied', { applied: formatNumber(res.summary.applied, locale), refused: formatNumber(res.summary.refused + res.summary.reviewRequired, locale) }),
          tone: res.summary.reviewRequired > 0 ? 'warn' : 'ok',
        })
      }
    } catch (err) {
      const info = extractErrorMessage(err, locale)
      pushToast({ title: translate(locale, 'xwhmAccounts.common.couldNotUnsuspend'), description: info.message, tone: info.unknownOutcome ? 'warn' : 'bad' })
    }
    await load()
  }, [load, locale, pushToast, showAccount])

  const handleRestoreFromTrash = async (account: RetainedAccount, revision: number) => {
    setRestoringId(account.id)
    try {
      await apiPost(trashPath, { accountId: account.id, action: 'restore', expectedRevision: revision })
      pushToast({ title: translate(locale, 'xwhmAccounts.accounts.accountRestored'), description: account.username, tone: 'ok' })
    } catch (err) {
      const info = extractErrorMessage(err, locale)
      pushToast({ title: translate(locale, 'xwhmAccounts.accounts.couldNotRestoreAccount'), description: info.message, tone: info.unknownOutcome ? 'warn' : 'bad' })
    } finally {
      await Promise.all([load(), trash.reload()])
      setRestoringId(null)
    }
  }

  const columns = useMemo<DataTableColumn<AccountRecord>[]>(() => [
    {
      id: 'username',
      header: translate(locale, 'xwhmAccounts.common.account'),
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
      header: translate(locale, 'xwhmAccounts.accounts.domainIp'),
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
      header: translate(locale, 'xwhmAccounts.accounts.planOwner'),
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
      header: translate(locale, 'xwhmAccounts.accounts.diskBandwidth'),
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
              label={translate(locale, 'xwhmAccounts.common.disk')}
              usedLabel={diskBytes !== null ? <Bdi>{formatBytes(diskBytes, locale)}</Bdi> : '—'}
              limitLabel={<Bdi>{formatMibLimit(diskLimit, locale)}</Bdi>}
              percent={computeQuotaPercent(diskBytes, diskLimit)}
              locale={locale}
            />
            <div className="text-[12px] leading-[18px] text-muted tabular-nums">
              {translate(locale, 'xwhmAccounts.accounts.bw')}:{' '}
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
                ? translate(locale, 'xwhmAccounts.common.suspended')
                : translate(locale, 'xwhmAccounts.accounts.terminating')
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
                  label: translate(locale, 'xwhmAccounts.accounts.manageAccount'),
                  icon: <SlidersHorizontal className="size-4" />,
                  onSelect: () => openEditor(row),
                }]
              : []),
            ...(!me?.impersonation && row.status === 'active'
              ? [{
                  id: 'impersonate',
                  label: translate(locale, 'xwhmAccounts.accounts.openXpanel'),
                  icon: <ExternalLink className="size-4" />,
                  disabled: handoffPendingId === row.id,
                  onSelect: () => { void handleImpersonate(row) },
                }]
              : []),
            ...(canSuspend && row.status === 'active'
              ? [{
                  id: 'suspend',
                  label: translate(locale, 'xwhmAccounts.common.suspend'),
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
                  label: translate(locale, 'xwhmAccounts.common.unsuspend'),
                  icon: <PlayCircle className="size-4" />,
                  onSelect: () => { void handleUnsuspend([row]) },
                }]
              : []),
            ...(isRoot && row.status !== 'terminating'
              ? [{
                  id: 'home',
                  label: translate(locale, 'xwhmAccounts.common.moveHomeDirectory'),
                  icon: <FolderInput className="size-4" />,
                  onSelect: () => setHomeMove(row),
                }]
              : []),
            ...(canTrash && data && row.status !== 'terminating'
              ? [{
                  id: 'trash',
                  label: translate(locale, 'xwhmAccounts.accounts.moveTrash'),
                  icon: <Trash2 className="size-4" />,
                  destructive: true,
                  onSelect: () => setChange({ account: row, revision: data.revision }),
                }]
              : []),
            ...(canTerminate && row.status !== 'terminating'
              ? [{
                  id: 'terminate',
                  label: translate(locale, 'xwhmAccounts.accounts.terminate'),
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
    isRoot,
    canEdit,
    canChangePlan,
    canChangePassword,
    canSuspend,
    canTrash,
    data,
    canTerminate,
    me?.impersonation,
    handoffPendingId,
    handleUnsuspend,
    openEditor,
    handleImpersonate,
  ])

  const [bulkChange, setBulkChange] = useState<{ readonly change: BulkChange; readonly accounts: readonly AccountRecord[] } | null>(null)
  const canBulkTerminate = canTerminate || canTrash
  const bulkActions = useMemo<DataTableBulkAction<AccountRecord>[]>(() => {
    const change = (id: BulkChange, label: string, variant: 'secondary' | 'danger' = 'secondary') =>
      ({ id: `bulk-${id}`, label, variant, onAction: (accounts: readonly AccountRecord[]) => setBulkChange({ change: id, accounts }) })
    return [
      ...(canSuspend ? [{
        id: 'bulk-suspend',
        label: translate(locale, 'xwhmAccounts.accounts.suspendSelected'),
        variant: 'secondary' as const,
        onAction: (selected: readonly AccountRecord[]) => {
          setSuspendReason('')
          setSuspendTarget(selected)
        },
      },
      {
        id: 'bulk-unsuspend',
        label: translate(locale, 'xwhmAccounts.accounts.unsuspendSelected'),
        variant: 'secondary' as const,
        onAction: (selected: readonly AccountRecord[]) => { void handleUnsuspend(selected) },
      }] : []),
      ...(canChangePlan ? [change('plan', translate(locale, 'xwhmAccounts.accounts.changePlan'))] : []),
      ...(isRoot ? [change('owner', translate(locale, 'xwhmAccounts.accounts.changeOwner'))] : []),
      ...(canEdit ? [change('shell', translate(locale, 'xwhmAccounts.accounts.changeShell'))] : []),
      ...(canBulkTerminate ? [change('terminate', translate(locale, 'xwhmAccounts.accounts.terminateSelected'), 'danger')] : []),
    ]
  }, [canSuspend, canChangePlan, isRoot, canEdit, canBulkTerminate, handleUnsuspend, locale])

  const pageTitle = tPage(surface, page.id, page.name)
  const sectionTitle = tSection(surface, section.id, section.name)

  return (
    <div className="space-y-4">
      <PageHeader
        title={pageTitle}
        breadcrumbs={buildBreadcrumbs(surface, sectionTitle, pageTitle, page.route)}
        statusPill={<LiveReadState state={page.disposition ?? 'verified'} />}
        primaryAction={canCreate ? {
          label: translate(locale, 'xwhmAccounts.common.createAccount'),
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
          selectable={bulkActions.length > 0}
          bulkActions={bulkActions}
          searchable
          searchPlaceholder={translate(locale, 'xwhmAccounts.accounts.searchUsernameDomainIp')}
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
                    { value: 'all', label: translate(locale, 'xwhmAccounts.accounts.allStatuses') },
                    { value: 'active', label: t('common.active') },
                    { value: 'suspended', label: translate(locale, 'xwhmAccounts.common.suspended') },
                    { value: 'terminating', label: translate(locale, 'xwhmAccounts.accounts.terminating') },
                  ]}
                />
              </div>
              {plans.length > 0 && (
                <div className="w-40">
                  <Select
                    ariaLabel={translate(locale, 'xwhmAccounts.accounts.filterPlan')}
                    value={planFilter}
                    onValueChange={setPlanFilter}
                    options={[
                      { value: 'all', label: translate(locale, 'xwhmAccounts.accounts.allPlans') },
                      ...plans.map(p => ({ value: p.id, label: p.name })),
                    ]}
                  />
                </div>
              )}
              {isRoot && resellers.length > 0 && (
                <div className="w-40">
                  <Select
                    ariaLabel={translate(locale, 'xwhmAccounts.accounts.filterOwner')}
                    value={ownerFilter}
                    onValueChange={setOwnerFilter}
                    options={[
                      { value: 'all', label: translate(locale, 'xwhmAccounts.accounts.allOwners') },
                      { value: 'root', label: 'root' },
                      ...resellers.map(r => ({ value: r.id, label: r.username })),
                    ]}
                  />
                </div>
              )}
              {canTrash && (
                <Button variant="secondary" size="sm" leadingIcon={<Trash2 className="size-4" />} onClick={() => setTrashOpen(true)}>
                  {translate(locale, 'xwhmAccounts.accounts.accountTrash')}
                </Button>
              )}
              <Button variant="secondary" size="sm" leadingIcon={<RefreshCw className="size-4" />} onClick={() => void load()}>
                {t('common.refresh')}
              </Button>
            </div>
          }
          emptyTitle={translate(locale, 'xwhmAccounts.accounts.noHostingAccountsYet')}
          emptyDescription={translate(locale, 'xwhmAccounts.accounts.createFirstHostingAccountProvision')}
          emptyAction={canCreate ? (
            <Button variant="primary" size="sm" onClick={() => navigate('/whm/accounts/new')}>
              {translate(locale, 'xwhmAccounts.common.createAccount')}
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
                {translate(locale, 'xwhmAccounts.accounts.openXpanel')}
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
              <Field label={translate(locale, 'xwhmAccounts.common.hostingPlan')}>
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
              <Field
                label={translate(locale, 'xwhmAccounts.common.contactEmail')}
                required={editing.contactEmail !== ''}
                problem={editContactEmail.trim() === editing.contactEmail || isEmail(editContactEmail.trim()) ? null : t('forms.email')}
              >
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
              <Field label={translate(locale, 'xwhmAccounts.common.shellAccessLabel')}>
                {({ id }) => (
                  <Select
                    id={id}
                    value={editShell}
                    onValueChange={v => setEditShell(v as 'none' | 'jailed')}
                    disabled={!canEdit}
                    options={[
                      { value: 'jailed', label: translate(locale, 'xwhmAccounts.common.jailedShell') },
                      { value: 'none', label: translate(locale, 'xwhmAccounts.common.disabled') },
                    ]}
                  />
                )}
              </Field>
              <Field
                label={translate(locale, 'xwhmAccounts.accounts.diskQuotaOverrideMib')}
                problem={overrideProblem(editDiskMb)}
                hint={translate(locale, 'xwhmAccounts.accounts.leaveBlankUsePlanLimit')}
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
                label={translate(locale, 'xwhmAccounts.accounts.monthlyBandwidthOverrideMib')}
                problem={overrideProblem(editBandwidthMb)}
                hint={translate(locale, 'xwhmAccounts.accounts.leaveBlankUsePlanLimit')}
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
                <h2 className="text-[16px] leading-[24px] font-semibold text-text">
                  {translate(locale, 'xwhmAccounts.accounts.resetAccountPassword')}
                </h2>
                <FormScope form={passwordForm}>
                  <Field label={t('auth.newPasswordLabel')} required problem={newPassword.length < PASSWORD_MIN ? t('auth.passwordMinLength') : null}>
                    {({ id }) => (
                      <Input
                        id={id}
                        type="password"
                        allowPasswordToggle
                        autoComplete="new-password"
                        value={newPassword}
                        onChange={e => setNewPassword(e.target.value)}
                        placeholder={t('auth.passwordPlaceholder')}
                        onGenerate={setNewPassword}
                      />
                    )}
                  </Field>
                </FormScope>
                <div className="flex flex-wrap items-center gap-2">
                  <Button
                    variant="primary"
                    size="sm"
                    leadingIcon={<KeyRound className="size-4" />}
                    loading={savingPassword}
                    onClick={() => void handleSetPassword()}
                  >
                    {translate(locale, 'xwhmAccounts.accounts.updatePassword')}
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
            ? translate(locale, 'xwhmAccounts.accounts.suspendSuspendtargetcountAccounts', { suspendTargetCount: formatNumber(suspendTarget.length, locale) })
            : translate(locale, 'xwhmAccounts.accounts.suspendAccount')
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
              {translate(locale, 'xwhmAccounts.common.suspend')}
            </Button>
          </>
        }
      >
        <Field label={translate(locale, 'xwhmAccounts.common.reasonOptional')}>
          {({ id }) => (
            <Input
              id={id}
              value={suspendReason}
              onChange={e => setSuspendReason(e.target.value)}
              placeholder={translate(locale, 'xwhmAccounts.accounts.billingHoldMaintenance')}
              maxLength={400}
            />
          )}
        </Field>
      </Dialog>

      {canTrash && (
        <Drawer open={trashOpen} onOpenChange={setTrashOpen}
          title={translate(locale, 'xwhmAccounts.accounts.accountTrash')}
          description={translate(locale, 'xwhmAccounts.accounts.accountsKeepTheirNamesFiles')}
        >
          {trash.loading ? <TableSkeleton rows={3} columns={2} /> : trash.error || trash.stale || !trash.data ? (
            <ErrorState message={trash.error?.message ?? translate(locale, 'xwhmAccounts.accounts.reloadListBeforeRestoringAccount')} onRetry={() => void trash.reload()} />
          ) : (
            <DataTable<RetainedAccount>
              rows={trash.data.accounts}
              getRowId={row => row.id}
              getRowLabel={row => row.username}
              searchMatcher={(row, q) => row.username.toLowerCase().includes(q) || row.primaryDomain.toLowerCase().includes(q)}
              emptyTitle={translate(locale, 'xwhmAccounts.accounts.accountTrashEmpty')}
              columns={[
                { id: 'account', header: translate(locale, 'xwhmAccounts.common.account'), mobileRole: 'primary', sortValue: row => row.username,
                  cell: row => <div className="grid gap-1 wrap-anywhere">
                    <Bdi className="font-mono font-semibold">{row.username}</Bdi>
                    <Bdi className="text-muted">{row.primaryDomain}</Bdi>
                    {row.restorePending && (
                      <span role="alert">{translate(locale, 'xwhmAccounts.accounts.unconfirmedRestoreCheckServicesBefore')}</span>
                    )}
                    {row.retainedImports > 0 && (
                      <span>{translate(locale, 'xwhmAccounts.accounts.savedImports')} <Bdi>{formatNumber(row.retainedImports, locale)}</Bdi></span>
                    )}
                    <span>{row.wasSuspended ? translate(locale, 'xwhmAccounts.accounts.returnsSuspended') : translate(locale, 'xwhmAccounts.accounts.returnsActive')}</span>
                  </div> },
                { id: 'date', header: translate(locale, 'xwhmAccounts.accounts.moved'), mobileRole: 'secondary', sortValue: row => row.movedAt,
                  cell: row => <Bdi>{formatDateTime(row.movedAt, locale)}</Bdi> },
                { id: 'restore', header: translate(locale, 'xwhmAccounts.accounts.action'), mobileRole: 'actions',
                  cell: row => <Button variant="secondary" size="sm" leadingIcon={<ArchiveRestore className="size-4" />}
                    loading={restoringId === row.id} disabled={restoringId !== null}
                    onClick={() => { if (trash.data) void handleRestoreFromTrash(row, trash.data.revision) }}>
                    {translate(locale, 'xwhmAccounts.accounts.restore')}
                  </Button> },
              ]}
            />
          )}
        </Drawer>
      )}

      <ConfirmDialog
        reversible
        open={canTrash && change !== null}
        onOpenChange={open => { if (!open) setChange(null) }}
        title={translate(locale, 'xwhmAccounts.accounts.moveAccountTrash')}
        description={translate(locale, 'xwhmAccounts.accounts.websitesMailPanelAccessStop')}
        targetLabel={change?.account.username ?? ''}
        destructive
        confirmLabel={translate(locale, 'xwhmAccounts.accounts.moveTrash')}
        onConfirm={async () => {
          if (!change) return
          const { account, revision } = change
          try {
            await apiPost(trashPath, { accountId: account.id, action: 'trash', expectedRevision: revision })
            pushToast({ title: translate(locale, 'xwhmAccounts.accounts.accountMovedTrash'), description: account.username, tone: 'ok' })
          } finally {
            await Promise.all([load(), trash.reload()])
          }
        }}
      />

      <ConfirmDialog
        reversible={false}
        open={terminateTarget !== null}
        onOpenChange={(open) => { if (!open) setTerminateTarget(null) }}
        title={translate(locale, 'xwhmAccounts.accounts.terminateAccount')}
        description={translate(locale, 'xwhmAccounts.accounts.accountWebsitesMailboxesDatabasesDeleted')}
        targetLabel={terminateTarget?.username ?? ''}
        destructive
        confirmLabel={translate(locale, 'xwhmAccounts.accounts.terminate')}
        onConfirm={async () => {
          if (!terminateTarget) return
          await apiDelete(`/api/accounts/${terminateTarget.id}`)
          pushToast({
            title: translate(locale, 'xwhmAccounts.accounts.accountTerminated'),
            description: terminateTarget.username,
            tone: 'ok',
          })
          await load()
        }}
      />
      {homeMove && <HomeMoveDialog account={homeMove} onClose={() => setHomeMove(null)} onChanged={load} />}
      {bulkChange && (
        <BulkChangeDialog
          {...bulkChange}
          plans={plans}
          resellers={resellers}
          onClose={() => setBulkChange(null)}
          onFinished={load}
        />
      )}
    </div>
  )
}
