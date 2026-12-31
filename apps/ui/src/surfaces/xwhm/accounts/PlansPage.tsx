import { Pencil, Plus, RefreshCw, Trash2 } from 'lucide-react'
import { useCallback, useId, useMemo, useState } from 'react'
import { flushSync } from 'react-dom'
import {
  ActionMenu,
  Bdi,
  Button,
  ConfirmDialog,
  DataTable,
  Dialog,
  ErrorState,
  Field,
  Input,
  LiveReadState,
  PageHeader,
  Select,
  StatusBadge,
  Switch,
  TableSkeleton,
  Tabs,
  useForm,
  useToast,
  type DataTableColumn,
  type RowAction,
} from '../../../components/index.ts'
import { apiDelete, apiGet, apiPatch, apiPost, readIfAllowed } from '../../../lib/api-client.ts'
import { useAuth } from '../../../lib/auth-context.tsx'
import { formatDateTime, formatNumber } from '../../../lib/formatters.ts'
import { isPlanName } from '../../../lib/form-rules.ts'
import { translate, useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import {
  buildBreadcrumbs,
  extractErrorMessage,
  formatLimitValue,
  formatMibLimit,
  isIoLimit,
  PLAN_CAP_FIELDS,
  PLAN_RESOURCE_FIELDS,
  type AccountRecord,
  type FeatureListRecord,
  type LimitValue,
  type PlanCapsData,
  type PlanRecord,
  type ResellerRecord,
  type ResourceLimitsData,
  type WorkspacePageProps,
} from './shared.tsx'
import './messages.ts'

type ResourceDraft = Record<keyof ResourceLimitsData, LimitValue>
type CapDraft = Record<keyof PlanCapsData, LimitValue>

interface PlanLimitBounds {
  readonly min: number
  readonly max?: number
  readonly scale?: number
}

const MAILBOX_QUOTA_BOUNDS: PlanLimitBounds = { min: 1, max: 8_589_934_591 }

const outOfBounds = (value: LimitValue, { min, max = Infinity }: PlanLimitBounds): boolean =>
  value !== 'unlimited' && (value < min || value > max)

const DEFAULT_RESOURCES: ResourceDraft = {
  diskMb: 5120,
  bandwidthMbMonth: 51200,
  ioReadBps: 52_428_800,
  ioWriteBps: 26_214_400,
  ioReadIops: 1000,
  ioWriteIops: 500,
  memoryMb: 1024,
  maxProcesses: 64,
  cpuPercent: 200,
}

const DEFAULT_CAPS: CapDraft = {
  addonDomains: 10,
  aliasDomains: 10,
  subdomains: 20,
  mailboxes: 20,
  forwarders: 20,
  mailingLists: 5,
  ftpAccounts: 10,
  databases: 10,
  phpWorkers: 8,
}

export default function PlansPage({ surface, section, page }: WorkspacePageProps) {
  const { locale, t, tPage, tSection } = useI18n()
  const { principal, canAccessRoles } = useAuth()
  const { pushToast } = useToast()

  const isRoot = principal?.kind === 'root'
  const canListAccounts = canAccessRoles(['root', 'reseller:list-accounts'])
  const canUnlimited = canAccessRoles(['root', 'reseller:allow-unlimited-plans'])
  const unlimitedNoteId = useId()

  const { data, loading, error: loadError, reload: load } = useLiveResource(
    async (signal) => {
      const [planRes, flRes, accRes, resRes] = await Promise.all([
        apiGet<{ plans: readonly PlanRecord[] }>('/api/plans', { signal }),
        readIfAllowed(apiGet<{ featureLists: readonly FeatureListRecord[] }>('/api/feature-lists', { signal }), { featureLists: [] }),
        canListAccounts ? readIfAllowed(apiGet<{ accounts: readonly AccountRecord[] }>('/api/accounts', { signal }), { accounts: [] }) : Promise.resolve({ accounts: [] as AccountRecord[] }),
        isRoot ? readIfAllowed(apiGet<{ resellers: readonly ResellerRecord[] }>('/api/resellers', { signal }), { resellers: [] }) : Promise.resolve({ resellers: [] as ResellerRecord[] }),
      ])
      return {
        plans: planRes.plans ?? [],
        featureLists: flRes.featureLists ?? [],
        accounts: accRes.accounts ?? [],
        resellers: resRes.resellers ?? [],
      }
    },
    { deps: [canListAccounts, isRoot] },
  )
  const plans: readonly PlanRecord[] = data?.plans ?? []
  const featureLists: readonly FeatureListRecord[] = data?.featureLists ?? []
  const accounts: readonly AccountRecord[] = data?.accounts ?? []
  const resellers: readonly ResellerRecord[] = data?.resellers ?? []
  const error = useMemo(() => (loadError ? extractErrorMessage(loadError, locale) : null), [loadError, locale])

  const [editorOpen, setEditorOpen] = useState(false)
  const [editingPlan, setEditingPlan] = useState<PlanRecord | null>(null)
  const [planName, setPlanName] = useState('')
  const [featureListId, setFeatureListId] = useState('')
  const [shell, setShell] = useState<'none' | 'jailed'>('jailed')
  const [dedicatedIp, setDedicatedIp] = useState(false)
  const [enforceBandwidth, setEnforceBandwidth] = useState(false)
  const [defaultMailboxQuotaMb, setDefaultMailboxQuotaMb] = useState<LimitValue>(512)
  const [resources, setResources] = useState<ResourceDraft>(DEFAULT_RESOURCES)
  const [caps, setCaps] = useState<CapDraft>(DEFAULT_CAPS)
  const [saving, setSaving] = useState(false)
  const form = useForm()
  const [tab, setTab] = useState('resources')

  const [deleteTarget, setDeleteTarget] = useState<PlanRecord | null>(null)

  const canModifyPlan = useCallback((plan: PlanRecord): boolean => {
    if (isRoot) return true
    return plan.ownerId === principal?.id
  }, [isRoot, principal?.id])

  const openCreate = () => {
    setEditingPlan(null)
    setPlanName('')
    setFeatureListId(featureLists[0]?.id ?? '')
    setShell('jailed')
    setDedicatedIp(false)
    setEnforceBandwidth(false)
    setDefaultMailboxQuotaMb(512)
    setResources(DEFAULT_RESOURCES)
    setCaps(DEFAULT_CAPS)
    setTab('resources')
    setEditorOpen(true)
  }

  const openEdit = useCallback((plan: PlanRecord) => {
    setEditingPlan(plan)
    setPlanName(plan.name)
    setFeatureListId(plan.featureListId)
    setShell(plan.shell)
    setDedicatedIp(plan.dedicatedIp)
    setEnforceBandwidth(Boolean(plan.enforceBandwidth))
    setDefaultMailboxQuotaMb(plan.defaultMailboxQuotaMb)
    setResources({ ...plan.resources })
    setCaps({ ...plan.caps })
    setTab('resources')
    setEditorOpen(true)
  }, [])

  const quotaOverDisk = defaultMailboxQuotaMb !== 'unlimited' && resources.diskMb !== 'unlimited'
    && defaultMailboxQuotaMb > resources.diskMb

  const handleSave = async () => {
    if (saving) return
    // Only the open tab's fields can check themselves: a wrong value under the other tab opens it.
    const wrongTab = PLAN_RESOURCE_FIELDS.some(f => outOfBounds(resources[f.key], f)) ? 'resources'
      : quotaOverDisk || outOfBounds(defaultMailboxQuotaMb, MAILBOX_QUOTA_BOUNDS)
        || PLAN_CAP_FIELDS.some(f => outOfBounds(caps[f.key], f)) ? 'caps' : null
    if (wrongTab) {
      flushSync(() => setTab(wrongTab))
      form.check()
      return
    }
    setSaving(true)
    try {
      if (editingPlan) {
        await apiPatch(`/api/plans/${editingPlan.id}`, {
          featureListId,
          shell,
          enforceBandwidth,
          defaultMailboxQuotaMb,
          resources,
          caps,
        })
        pushToast({ title: translate(locale, 'xwhmAccounts.plans.planUpdated'), description: editingPlan.name, tone: 'ok' })
      } else {
        await apiPost('/api/plans', {
          name: planName.trim(),
          featureListId: featureListId || undefined,
          shell,
          dedicatedIp,
          enforceBandwidth,
          defaultMailboxQuotaMb,
          resources,
          caps,
        })
        pushToast({ title: translate(locale, 'xwhmAccounts.plans.planCreated'), description: planName.trim(), tone: 'ok' })
      }
      setEditorOpen(false)
      await load()
    } catch (err) {
      if (form.refuse(err)) return
      const info = extractErrorMessage(err, locale)
      pushToast({
        title: translate(locale, 'xwhmAccounts.plans.couldNotSavePlan'),
        description: info.message,
        tone: info.unknownOutcome ? 'warn' : 'bad',
      })
    } finally {
      setSaving(false)
    }
  }

  const listsById = useMemo(() => new Map(featureLists.map(f => [f.id, f])), [featureLists])
  const resellersById = useMemo(() => new Map(resellers.map(r => [r.id, r])), [resellers])
  const accountCountByPlan = useMemo(() => {
    const counts = new Map<string, number>()
    for (const acc of accounts) counts.set(acc.planId, (counts.get(acc.planId) ?? 0) + 1)
    return counts
  }, [accounts])

  const columns = useMemo<DataTableColumn<PlanRecord>[]>(() => [
    {
      id: 'name',
      header: translate(locale, 'xwhmAccounts.common.plan'),
      className: 'sm:min-w-40',
      sortValue: r => r.name,
      mobileRole: 'primary',
      cell: r => (
        <div className="min-w-0">
          <div className="font-semibold text-text">{r.name}</div>
          <div className="text-[12px] leading-[18px] text-muted">
            {translate(locale, 'xwhmAccounts.common.owner')}: <Bdi>{r.ownerId ? (resellersById.get(r.ownerId)?.username ?? r.ownerId.slice(0, 8)) : 'root'}</Bdi>
            {r.updatedAt ? <> · <Bdi>{formatDateTime(r.updatedAt, locale)}</Bdi></> : null}
          </div>
        </div>
      ),
    },
    {
      id: 'disk',
      header: translate(locale, 'xwhmAccounts.common.disk'),
      sortValue: r => (r.resources.diskMb === 'unlimited' ? Number.MAX_SAFE_INTEGER : r.resources.diskMb),
      mobileRole: 'secondary',
      cell: r => <span className="tabular-nums"><Bdi>{formatMibLimit(r.resources.diskMb, locale)}</Bdi></span>,
    },
    {
      id: 'bandwidth',
      header: translate(locale, 'xwhmAccounts.plans.bandwidthMo'),
      sortValue: r => (r.resources.bandwidthMbMonth === 'unlimited' ? Number.MAX_SAFE_INTEGER : r.resources.bandwidthMbMonth),
      cell: r => <span className="tabular-nums"><Bdi>{formatMibLimit(r.resources.bandwidthMbMonth, locale)}</Bdi></span>,
    },
    {
      id: 'compute',
      header: translate(locale, 'xwhmAccounts.plans.memoryCpu'),
      cell: r => (
        <span className="tabular-nums text-[13px]">
          <Bdi>{formatMibLimit(r.resources.memoryMb, locale)}</Bdi> · <Bdi>{formatLimitValue(r.resources.cpuPercent, locale, '%')}</Bdi>
        </span>
      ),
    },
    {
      id: 'features',
      header: translate(locale, 'xwhmAccounts.common.featureList'),
      cell: r => listsById.get(r.featureListId)?.name ?? '—',
    },
    {
      id: 'accounts',
      header: translate(locale, 'xwhmAccounts.common.accounts'),
      numeric: true,
      sortValue: r => accountCountByPlan.get(r.id) ?? 0,
      mobileRole: 'metric',
      cell: r => (
        <div className="tabular-nums">
          {canListAccounts ? formatNumber(accountCountByPlan.get(r.id) ?? 0, locale) : '—'}
          {r.trashedAccounts.length > 0 && (
            <div className="text-[12px] leading-[18px] text-muted">
              {translate(locale, 'xwhmAccounts.plans.trashedAccounts', { count: formatNumber(r.trashedAccounts.length, locale) })}
            </div>
          )}
        </div>
      ),
    },
  ], [locale, resellersById, listsById, accountCountByPlan, canListAccounts])

  const rowActions = useMemo<RowAction<PlanRecord>[]>(() => [
    {
      id: 'menu',
      action: r => (
        canModifyPlan(r) ? (
          <ActionMenu
            items={[
              {
                id: 'edit',
                label: t('common.edit'),
                icon: <Pencil className="size-4" />,
                onSelect: () => openEdit(r),
              },
              {
                id: 'delete',
                label: t('common.delete'),
                icon: <Trash2 className="size-4" />,
                destructive: true,
                onSelect: () => setDeleteTarget(r),
              },
            ]}
          />
        ) : (
          <StatusBadge tone="neutral" label={translate(locale, 'xwhmAccounts.common.readOnly')} />
        )
      ),
    },
  ], [locale, t, canModifyPlan, openEdit])

  const renderLimitInput = (
    label: string,
    value: LimitValue,
    onChange: (next: LimitValue) => void,
    { min, max, scale = 1 }: PlanLimitBounds,
    problem: string | null = null,
    // Whether the limit may be left off without the privilege, or is off in the saved plan already.
    free = false,
  ) => {
    const locked = !canUnlimited && !free
    const isUnlimited = value === 'unlimited'
    const numericVal = isUnlimited ? '' : String(Math.round((value / scale) * 100) / 100)
    return (
      <div className="space-y-1">
        <Field label={label} required problem={problem}>
          {({ id }) => (
            <Input
              id={id}
              type="number"
              technicalLtr
              min={min / scale}
              max={max === undefined ? undefined : max / scale}
              step={scale === 1 ? 1 : 'any'}
              disabled={isUnlimited}
              value={numericVal}
              onChange={(e) => {
                const n = Number(e.target.value)
                if (Number.isFinite(n) && n >= 0) {
                  onChange(Math.round(n * scale))
                }
              }}
            />
          )}
        </Field>
        <label className={`inline-flex items-center gap-2 min-h-[44px] sm:min-h-[28px] text-[13px] ${locked ? 'text-muted cursor-not-allowed' : 'text-text-2 cursor-pointer'}`}>
          <input
            type="checkbox"
            checked={isUnlimited}
            disabled={locked}
            aria-describedby={locked ? unlimitedNoteId : undefined}
            onChange={e => onChange(e.target.checked ? 'unlimited' : min)}
            className="size-4 accent-accent cursor-pointer disabled:cursor-not-allowed"
          />
          <span>{translate(locale, 'xwhmAccounts.common.unlimited')}</span>
        </label>
      </div>
    )
  }

  const unlimitedNote = !canUnlimited && (
    <p id={unlimitedNoteId} className="text-[13px] leading-(--ds-lh-13) text-muted">
      {translate(locale, 'xwhmAccounts.plans.unlimitedNeedsPrivilege')}
    </p>
  )

  const pageTitle = tPage(surface, page.id, page.name)
  const sectionTitle = tSection(surface, section.id, section.name)

  return (
    <div className="space-y-4">
      <PageHeader
        title={pageTitle}
        breadcrumbs={buildBreadcrumbs(surface, sectionTitle, pageTitle, page.route)}
        statusPill={<LiveReadState state={page.disposition ?? 'verified'} />}
        primaryAction={{
          label: translate(locale, 'xwhmAccounts.plans.createPlan'),
          icon: <Plus className="size-4" />,
          onClick: openCreate,
        }}
      />

      {error && <ErrorState message={error.message} unknownOutcome={error.unknownOutcome} onRetry={() => void load()} />}

      {loading ? (
        <TableSkeleton rows={5} columns={6} />
      ) : (
        <DataTable
          rows={plans}
          columns={columns}
          rowActions={rowActions}
          getRowId={r => r.id}
          getRowLabel={r => r.name}
          searchable
          searchPlaceholder={translate(locale, 'xwhmAccounts.plans.searchPlans')}
          searchMatcher={(r, q) => r.name.toLowerCase().includes(q)}
          toolbarExtra={
            <Button variant="secondary" size="sm" leadingIcon={<RefreshCw className="size-4" />} onClick={() => void load()}>
              {t('common.refresh')}
            </Button>
          }
          emptyTitle={translate(locale, 'xwhmAccounts.plans.noPlansYet')}
          emptyDescription={translate(locale, 'xwhmAccounts.plans.createHostingPlanDefineDisk')}
          emptyAction={
            <Button variant="primary" size="sm" onClick={openCreate}>
              {translate(locale, 'xwhmAccounts.plans.createPlan')}
            </Button>
          }
        />
      )}

      <Dialog
        open={editorOpen}
        form={form}
        onOpenChange={(open) => { if (!open && !saving) setEditorOpen(false) }}
        title={editingPlan ? translate(locale, 'xwhmAccounts.plans.editPlanName', { name: editingPlan.name }) : translate(locale, 'xwhmAccounts.plans.createPlan')}
        footer={
          <>
            <Button variant="secondary" onClick={() => setEditorOpen(false)} disabled={saving}>
              {t('common.cancel')}
            </Button>
            <Button variant="primary" loading={saving} onClick={() => void handleSave()}>
              {t('common.save')}
            </Button>
          </>
        }
      >
        <div className="space-y-4">
          <Field
            label={translate(locale, 'xwhmAccounts.plans.planName')}
            name="name"
            required
            problem={isPlanName(planName.trim()) ? null : translate(locale, 'xwhmAccounts.plans.planNameRule')}
          >
            {({ id }) => (
              <Input
                id={id}
                value={planName}
                onChange={e => setPlanName(e.target.value)}
                disabled={editingPlan !== null}
                maxLength={64}
              />
            )}
          </Field>

          <Tabs
            value={tab}
            onValueChange={setTab}
            items={[
              {
                value: 'resources',
                label: translate(locale, 'xwhmAccounts.plans.resources'),
                content: (
                  <div className="space-y-4">
                    {unlimitedNote}
                    <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
                      {PLAN_RESOURCE_FIELDS.map(f => (
                        <div key={f.key}>
                          {renderLimitInput(
                            translate(locale, f.label),
                            resources[f.key],
                            next => setResources(prev => ({ ...prev, [f.key]: next })),
                            f,
                            null,
                            isIoLimit(f.key) || editingPlan?.resources[f.key] === 'unlimited',
                          )}
                        </div>
                      ))}
                    </div>
                    <Switch
                      checked={dedicatedIp}
                      onCheckedChange={setDedicatedIp}
                      disabled={editingPlan !== null}
                      label={translate(locale, 'xwhmAccounts.plans.requireDedicatedIpv4')}
                    />
                    <Switch
                      checked={enforceBandwidth}
                      onCheckedChange={setEnforceBandwidth}
                      label={translate(locale, 'xwhmAccounts.plans.enforceMonthlyBandwidthLimit')}
                    />
                  </div>
                ),
              },
              {
                value: 'caps',
                label: translate(locale, 'xwhmAccounts.plans.serviceLimits'),
                content: (
                  <div className="space-y-4">
                    {unlimitedNote}
                    <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
                      {PLAN_CAP_FIELDS.map(f => (
                        <div key={f.key}>
                          {renderLimitInput(
                            translate(locale, f.label),
                            caps[f.key],
                            next => setCaps(prev => ({ ...prev, [f.key]: next })),
                            f,
                            null,
                            editingPlan?.caps[f.key] === 'unlimited',
                          )}
                        </div>
                      ))}
                      <div>
                        {renderLimitInput(
                          translate(locale, 'xwhmAccounts.plans.defaultMailboxQuotaMib'),
                          defaultMailboxQuotaMb,
                          setDefaultMailboxQuotaMb,
                          MAILBOX_QUOTA_BOUNDS,
                          quotaOverDisk ? translate(locale, 'xwhmAccounts.plans.mailboxQuotaOverDisk') : null,
                          true,
                        )}
                      </div>
                    </div>
                  </div>
                ),
              },
              {
                value: 'access',
                label: translate(locale, 'xwhmAccounts.plans.featuresShell'),
                content: (
                  <div className="ds-form">
                    <Field label={translate(locale, 'xwhmAccounts.common.featureList')}>
                      {({ id }) => (
                        <Select
                          id={id}
                          value={featureListId}
                          onValueChange={setFeatureListId}
                          options={featureLists.map(fl => ({ value: fl.id, label: fl.name }))}
                          placeholder={translate(locale, 'xwhmAccounts.plans.default')}
                        />
                      )}
                    </Field>
                    <Field label={translate(locale, 'xwhmAccounts.common.shellAccess')}>
                      {({ id }) => (
                        <Select
                          id={id}
                          value={shell}
                          onValueChange={v => setShell(v as 'none' | 'jailed')}
                          options={[
                            { value: 'jailed', label: translate(locale, 'xwhmAccounts.common.jailedShell') },
                            { value: 'none', label: translate(locale, 'xwhmAccounts.common.disabled') },
                          ]}
                        />
                      )}
                    </Field>
                  </div>
                ),
              },
            ]}
          />
        </div>
      </Dialog>

      <ConfirmDialog
        reversible={false}
        open={deleteTarget !== null}
        onOpenChange={(open) => { if (!open) setDeleteTarget(null) }}
        title={translate(locale, 'xwhmAccounts.plans.deletePlan')}
        description={translate(locale, 'xwhmAccounts.plans.planDeletedPlanAccountsUse')}
        targetLabel={deleteTarget?.name ?? ''}
        destructive
        confirmLabel={t('common.delete')}
        onConfirm={async () => {
          if (!deleteTarget) return
          await apiDelete(`/api/plans/${deleteTarget.id}`)
          pushToast({ title: translate(locale, 'xwhmAccounts.plans.planDeleted'), description: deleteTarget.name, tone: 'ok' })
          await load()
        }}
      />
    </div>
  )
}
