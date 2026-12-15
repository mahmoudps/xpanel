import { Pencil, Plus, RefreshCw, Trash2 } from 'lucide-react'
import { useCallback, useEffect, useMemo, useState } from 'react'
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
  useToast,
  type DataTableColumn,
} from '../../../components/index.ts'
import { apiDelete, apiGet, apiPatch, apiPost } from '../../../lib/api-client.ts'
import { useAuth } from '../../../lib/auth-context.tsx'
import { formatDateTime, formatNumber } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import {
  bi,
  buildBreadcrumbs,
  extractErrorMessage,
  formatLimitValue,
  formatMibLimit,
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

type ResourceDraft = Record<keyof ResourceLimitsData, LimitValue>
type CapDraft = Record<keyof PlanCapsData, LimitValue>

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

  const [loading, setLoading] = useState(true)
  const [error, setError] = useState<{ message: string; unknownOutcome: boolean } | null>(null)
  const [plans, setPlans] = useState<readonly PlanRecord[]>([])
  const [featureLists, setFeatureLists] = useState<readonly FeatureListRecord[]>([])
  const [accounts, setAccounts] = useState<readonly AccountRecord[]>([])
  const [resellers, setResellers] = useState<readonly ResellerRecord[]>([])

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

  const [deleteTarget, setDeleteTarget] = useState<PlanRecord | null>(null)

  const load = useCallback(async () => {
    setLoading(true)
    setError(null)
    try {
      const [planRes, flRes, accRes, resRes] = await Promise.all([
        apiGet<{ plans: readonly PlanRecord[] }>('/api/plans'),
        apiGet<{ featureLists: readonly FeatureListRecord[] }>('/api/feature-lists').catch(() => ({ featureLists: [] as FeatureListRecord[] })),
        canListAccounts ? apiGet<{ accounts: readonly AccountRecord[] }>('/api/accounts').catch(() => ({ accounts: [] as AccountRecord[] })) : Promise.resolve({ accounts: [] as AccountRecord[] }),
        isRoot ? apiGet<{ resellers: readonly ResellerRecord[] }>('/api/resellers').catch(() => ({ resellers: [] as ResellerRecord[] })) : Promise.resolve({ resellers: [] as ResellerRecord[] }),
      ])
      setPlans(planRes.plans ?? [])
      setFeatureLists(flRes.featureLists ?? [])
      setAccounts(accRes.accounts ?? [])
      setResellers(resRes.resellers ?? [])
    } catch (err) {
      setError(extractErrorMessage(err, locale))
    } finally {
      setLoading(false)
    }
  }, [canListAccounts, isRoot, locale])

  useEffect(() => {
    void load()
  }, [load])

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
    setEditorOpen(true)
  }, [])

  const handleSave = async () => {
    if (saving) return
    if (!editingPlan && !planName.trim()) {
      pushToast({ title: bi(locale, 'Plan name is required', 'اسم الخطة مطلوب'), tone: 'bad' })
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
        pushToast({ title: bi(locale, 'Plan updated', 'تم تحديث الخطة'), description: editingPlan.name, tone: 'ok' })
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
        pushToast({ title: bi(locale, 'Plan created', 'تم إنشاء الخطة'), description: planName.trim(), tone: 'ok' })
      }
      setEditorOpen(false)
      await load()
    } catch (err) {
      const info = extractErrorMessage(err, locale)
      pushToast({
        title: bi(locale, 'Could not save plan', 'تعذر حفظ الخطة'),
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
      header: bi(locale, 'Plan', 'الخطة'),
      sortValue: r => r.name,
      mobileRole: 'primary',
      cell: r => (
        <div className="min-w-0">
          <div className="font-semibold text-text">{r.name}</div>
          <div className="text-[12px] leading-[18px] text-muted">
            {bi(locale, 'Owner', 'المالك')}: <Bdi>{r.ownerId ? (resellersById.get(r.ownerId)?.username ?? r.ownerId.slice(0, 8)) : 'root'}</Bdi>
            {r.updatedAt ? <> · <Bdi>{formatDateTime(r.updatedAt, locale)}</Bdi></> : null}
          </div>
        </div>
      ),
    },
    {
      id: 'disk',
      header: bi(locale, 'Disk', 'القرص'),
      sortValue: r => (r.resources.diskMb === 'unlimited' ? Number.MAX_SAFE_INTEGER : r.resources.diskMb),
      mobileRole: 'secondary',
      cell: r => <span className="tabular-nums"><Bdi>{formatMibLimit(r.resources.diskMb, locale)}</Bdi></span>,
    },
    {
      id: 'bandwidth',
      header: bi(locale, 'Bandwidth / mo', 'النطاق / شهر'),
      sortValue: r => (r.resources.bandwidthMbMonth === 'unlimited' ? Number.MAX_SAFE_INTEGER : r.resources.bandwidthMbMonth),
      cell: r => <span className="tabular-nums"><Bdi>{formatMibLimit(r.resources.bandwidthMbMonth, locale)}</Bdi></span>,
    },
    {
      id: 'compute',
      header: bi(locale, 'Memory & CPU', 'الذاكرة والمعالج'),
      cell: r => (
        <span className="tabular-nums text-[13px]">
          <Bdi>{formatMibLimit(r.resources.memoryMb, locale)}</Bdi> · <Bdi>{formatLimitValue(r.resources.cpuPercent, locale, '%')}</Bdi>
        </span>
      ),
    },
    {
      id: 'features',
      header: bi(locale, 'Feature list', 'قائمة المزايا'),
      cell: r => listsById.get(r.featureListId)?.name ?? '—',
    },
    {
      id: 'accounts',
      header: bi(locale, 'Accounts', 'الحسابات'),
      numeric: true,
      sortValue: r => accountCountByPlan.get(r.id) ?? 0,
      mobileRole: 'metric',
      cell: r => (
        <span className="tabular-nums">
          {canListAccounts ? formatNumber(accountCountByPlan.get(r.id) ?? 0, locale) : '—'}
        </span>
      ),
    },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: r => (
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
          <StatusBadge tone="neutral" label={bi(locale, 'Read only', 'للقراءة فقط')} />
        )
      ),
    },
  ], [locale, t, resellersById, listsById, accountCountByPlan, canListAccounts, canModifyPlan, openEdit])

  const renderLimitInput = (
    label: string,
    value: LimitValue,
    onChange: (next: LimitValue) => void,
    min: number,
    max: number,
    scale = 1,
  ) => {
    const isUnlimited = value === 'unlimited'
    const numericVal = isUnlimited ? '' : String(Math.round((value / scale) * 100) / 100)
    return (
      <div className="space-y-1">
        <Field label={label}>
          {({ id }) => (
            <Input
              id={id}
              type="number"
              technicalLtr
              min={min / scale}
              max={max / scale}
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
        {canUnlimited && (
          <label className="inline-flex items-center gap-2 min-h-[44px] sm:min-h-[28px] text-[13px] text-text-2 cursor-pointer">
            <input
              type="checkbox"
              checked={isUnlimited}
              onChange={e => onChange(e.target.checked ? 'unlimited' : min)}
              className="size-4 accent-accent cursor-pointer"
            />
            <span>{bi(locale, 'Unlimited', 'غير محدود')}</span>
          </label>
        )}
      </div>
    )
  }

  const pageTitle = tPage(surface, page.id, page.name)
  const sectionTitle = tSection(surface, section.id, section.name)

  return (
    <div className="space-y-4">
      <PageHeader
        title={pageTitle}
        breadcrumbs={buildBreadcrumbs(surface, sectionTitle, pageTitle, page.route)}
        statusPill={<LiveReadState state={page.disposition ?? 'verified'} />}
        primaryAction={{
          label: bi(locale, 'Create plan', 'إنشاء خطة'),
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
          getRowId={r => r.id}
          getRowLabel={r => r.name}
          searchable
          searchPlaceholder={bi(locale, 'Search plans...', 'ابحث في الخطط...')}
          searchMatcher={(r, q) => r.name.toLowerCase().includes(q)}
          toolbarExtra={
            <Button variant="secondary" size="sm" leadingIcon={<RefreshCw className="size-4" />} onClick={() => void load()}>
              {t('common.refresh')}
            </Button>
          }
          emptyTitle={bi(locale, 'No plans yet', 'لا توجد خطط بعد')}
          emptyDescription={bi(locale, 'Create a hosting plan to define disk, bandwidth, CPU, and feature limits.', 'أنشئ خطة استضافة لتحديد حدود القرص والنطاق الترددي والمعالج والمزايا.')}
          emptyAction={
            <Button variant="primary" size="sm" onClick={openCreate}>
              {bi(locale, 'Create plan', 'إنشاء خطة')}
            </Button>
          }
        />
      )}

      <Dialog
        open={editorOpen}
        onOpenChange={(open) => { if (!open && !saving) setEditorOpen(false) }}
        title={editingPlan ? bi(locale, `Edit plan: ${editingPlan.name}`, `تعديل الخطة: ${editingPlan.name}`) : bi(locale, 'Create plan', 'إنشاء خطة')}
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
          <Field label={bi(locale, 'Plan name', 'اسم الخطة')} required>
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
            defaultValue="resources"
            items={[
              {
                value: 'resources',
                label: bi(locale, 'Resources', 'الموارد'),
                content: (
                  <div className="space-y-4">
                    <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
                      {PLAN_RESOURCE_FIELDS.map(f => (
                        <div key={f.key}>
                          {renderLimitInput(
                            bi(locale, f.en, f.ar),
                            resources[f.key],
                            next => setResources(prev => ({ ...prev, [f.key]: next })),
                            f.min,
                            f.max,
                            f.scale,
                          )}
                        </div>
                      ))}
                    </div>
                    <Switch
                      checked={dedicatedIp}
                      onCheckedChange={setDedicatedIp}
                      disabled={editingPlan !== null}
                      label={bi(locale, 'Require dedicated IPv4', 'يتطلب عنوان IPv4 مخصصًا')}
                    />
                    <Switch
                      checked={enforceBandwidth}
                      onCheckedChange={setEnforceBandwidth}
                      label={bi(locale, 'Enforce monthly bandwidth limit', 'تطبيق حد النطاق الترددي الشهري')}
                    />
                  </div>
                ),
              },
              {
                value: 'caps',
                label: bi(locale, 'Service limits', 'حدود الخدمات'),
                content: (
                  <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
                    {PLAN_CAP_FIELDS.map(f => (
                      <div key={f.key}>
                        {renderLimitInput(
                          bi(locale, f.en, f.ar),
                          caps[f.key],
                          next => setCaps(prev => ({ ...prev, [f.key]: next })),
                          f.min,
                          f.max,
                        )}
                      </div>
                    ))}
                    <div>
                      {renderLimitInput(
                        bi(locale, 'Default mailbox quota (MiB)', 'حصة صندوق البريد الافتراضية (MiB)'),
                        defaultMailboxQuotaMb,
                        setDefaultMailboxQuotaMb,
                        1,
                        1_000_000_000,
                      )}
                    </div>
                  </div>
                ),
              },
              {
                value: 'access',
                label: bi(locale, 'Features & shell', 'المزايا والصدفة'),
                content: (
                  <div className="ds-form">
                    <Field label={bi(locale, 'Feature list', 'قائمة المزايا')}>
                      {({ id }) => (
                        <Select
                          id={id}
                          value={featureListId}
                          onValueChange={setFeatureListId}
                          options={featureLists.map(fl => ({ value: fl.id, label: fl.name }))}
                          placeholder={bi(locale, 'Default', 'الافتراضية')}
                        />
                      )}
                    </Field>
                    <Field label={bi(locale, 'Shell access', 'صلاحية الصدفة')}>
                      {({ id }) => (
                        <Select
                          id={id}
                          value={shell}
                          onValueChange={v => setShell(v as 'none' | 'jailed')}
                          options={[
                            { value: 'jailed', label: bi(locale, 'Jailed shell', 'صدفة معزولة (Jailed)') },
                            { value: 'none', label: bi(locale, 'Disabled', 'معطّلة') },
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
        open={deleteTarget !== null}
        onOpenChange={(open) => { if (!open) setDeleteTarget(null) }}
        title={bi(locale, 'Delete plan', 'حذف الخطة')}
        description={bi(locale, 'A plan assigned to existing accounts cannot be deleted until accounts move to another plan.', 'لا يمكن حذف خطة مرتبطة بحسابات حالية قبل نقل الحسابات لخطة أخرى.')}
        targetLabel={deleteTarget?.name}
        destructive
        confirmLabel={t('common.delete')}
        onConfirm={async () => {
          if (!deleteTarget) return
          await apiDelete(`/api/plans/${deleteTarget.id}`)
          pushToast({ title: bi(locale, 'Plan deleted', 'تم حذف الخطة'), description: deleteTarget.name, tone: 'ok' })
          await load()
        }}
      />
    </div>
  )
}
