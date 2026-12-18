import { Copy, Plus, Save, Trash2 } from 'lucide-react'
import { useCallback, useMemo, useState } from 'react'
import {
  Bdi,
  Button,
  ConfirmDialog,
  DataTable,
  Dialog,
  ErrorState,
  Field,
  Input,
  LiveFormNotice,
  LiveReadState,
  PageHeader,
  Select,
  StatusBadge,
  TableSkeleton,
  useToast,
  type DataTableColumn,
} from '../../../components/index.ts'
import { apiDelete, apiGet, apiPatch, apiPost } from '../../../lib/api-client.ts'
import { useAuth } from '../../../lib/auth-context.tsx'
import { formatNumber } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import { FEATURE_GROUPS, XPANEL_FEATURE_CATALOG, type FeatureCatalogEntry } from './feature-catalog.ts'
import {
  bi,
  buildBreadcrumbs,
  extractErrorMessage,
  type FeatureListRecord,
  type PlanRecord,
  type WorkspacePageProps,
} from './shared.tsx'

interface PluginFeatureEntry {
  readonly key: string
  readonly label: string
}

interface FeatureMatrixRow {
  readonly key: string
  readonly groupId: string
  readonly groupLabel: string
  readonly label: string
}

export default function FeatureListsPage({ surface, section, page }: WorkspacePageProps) {
  const { locale, t, tPage, tSection } = useI18n()
  const { principal } = useAuth()
  const { pushToast } = useToast()

  const isRoot = principal?.kind === 'root'

  const { data, loading, error: loadError, reload: load } = useLiveResource(async (signal) => {
    const [flRes, plugRes, planRes] = await Promise.all([
      apiGet<{ featureLists: readonly FeatureListRecord[] }>('/api/feature-lists', { signal }),
      apiGet<{ pluginFeatures: readonly PluginFeatureEntry[] }>('/api/server/plan-features/plugins', { signal }).catch(() => ({ pluginFeatures: [] as PluginFeatureEntry[] })),
      apiGet<{ plans: readonly PlanRecord[] }>('/api/plans', { signal }).catch(() => ({ plans: [] as PlanRecord[] })),
    ])
    return { lists: flRes.featureLists ?? [], pluginFeatures: plugRes.pluginFeatures ?? [], plans: planRes.plans ?? [] }
  })
  const lists: readonly FeatureListRecord[] = data?.lists ?? []
  const pluginFeatures: readonly PluginFeatureEntry[] = data?.pluginFeatures ?? []
  const plans: readonly PlanRecord[] = data?.plans ?? []
  const error = useMemo(() => (loadError ? extractErrorMessage(loadError, locale) : null), [loadError, locale])

  const [chosenListId, setSelectedListId] = useState<string>('')
  const selectedList = useMemo(
    () => lists.find(l => l.id === chosenListId) ?? lists[0] ?? null,
    [lists, chosenListId],
  )
  const selectedListId = selectedList?.id ?? ''
  const savedDraft = useMemo(
    () => (selectedList ? { name: selectedList.name, disabled: [...selectedList.disabled] } : null),
    [selectedList],
  )
  const draftForm = useLiveForm<{ name: string; disabled: readonly string[] }>(savedDraft, { name: '', disabled: [] })
  const draftName = draftForm.values.name
  const setDraftName = (value: string) => draftForm.set('name', value)
  const draftDisabled = useMemo<ReadonlySet<string>>(() => new Set(draftForm.values.disabled), [draftForm.values.disabled])
  const [groupFilter, setGroupFilter] = useState<string>('all')
  const [saving, setSaving] = useState(false)

  const [createOpen, setCreateOpen] = useState(false)
  const [newListName, setNewListName] = useState('')
  const [duplicateFromId, setDuplicateFromId] = useState<string>('')
  const [creating, setCreating] = useState(false)

  const [deleteTarget, setDeleteTarget] = useState<FeatureListRecord | null>(null)

  const canEditSelected = selectedList !== null && (isRoot || selectedList.ownerId === principal?.id)

  const handleSelectList = (id: string) => {
    setSelectedListId(id)
    const found = lists.find(l => l.id === id)
    if (found) draftForm.setValues({ name: found.name, disabled: [...found.disabled] })
  }

  const allFeatureRows = useMemo<FeatureMatrixRow[]>(() => {
    const groupMap = new Map(FEATURE_GROUPS.map(g => [g.id, bi(locale, g.en, g.ar)]))
    const rows: FeatureMatrixRow[] = XPANEL_FEATURE_CATALOG.map((entry: FeatureCatalogEntry) => ({
      key: entry.key,
      groupId: entry.groupId,
      groupLabel: groupMap.get(entry.groupId) ?? entry.groupId,
      label: bi(locale, entry.en, entry.ar),
    }))
    const pluginGroupLabel = bi(locale, 'Plugins', 'الإضافات')
    for (const pf of pluginFeatures) {
      rows.push({
        key: pf.key,
        groupId: 'plugins',
        groupLabel: pluginGroupLabel,
        label: pf.label,
      })
    }
    return rows
  }, [locale, pluginFeatures])

  const filteredRows = useMemo(() => {
    if (groupFilter === 'all') return allFeatureRows
    return allFeatureRows.filter(r => r.groupId === groupFilter)
  }, [allFeatureRows, groupFilter])

  const toggleFeature = useCallback((key: string, enabled: boolean) => {
    draftForm.setValues((current) => {
      const next = new Set(current.disabled)
      if (enabled) next.delete(key)
      else next.add(key)
      return { ...current, disabled: [...next] }
    })
  }, [draftForm.setValues])

  const handleSaveSelected = async () => {
    if (!selectedList || !canEditSelected || saving) return
    setSaving(true)
    try {
      await apiPatch(`/api/feature-lists/${selectedList.id}`, {
        name: draftName.trim() || selectedList.name,
        disabled: [...draftDisabled],
      })
      pushToast({
        title: bi(locale, 'Feature list saved', 'تم حفظ قائمة المزايا'),
        description: draftName.trim() || selectedList.name,
        tone: 'ok',
      })
      draftForm.markSaved()
      await load()
    } catch (err) {
      const info = extractErrorMessage(err, locale)
      pushToast({
        title: bi(locale, 'Save failed', 'تعذر الحفظ'),
        description: info.message,
        tone: info.unknownOutcome ? 'warn' : 'bad',
      })
    } finally {
      setSaving(false)
    }
  }

  const handleCreateList = async () => {
    if (creating || !newListName.trim()) return
    setCreating(true)
    try {
      const source = duplicateFromId ? lists.find(l => l.id === duplicateFromId) : null
      const res = await apiPost<{ featureList: FeatureListRecord }>('/api/feature-lists', {
        name: newListName.trim(),
        disabled: source ? [...source.disabled] : [],
      })
      setCreateOpen(false)
      setNewListName('')
      setDuplicateFromId('')
      pushToast({
        title: bi(locale, 'Feature list created', 'تم إنشاء قائمة المزايا'),
        description: res.featureList.name,
        tone: 'ok',
      })
      await load()
      handleSelectList(res.featureList.id)
    } catch (err) {
      const info = extractErrorMessage(err, locale)
      pushToast({
        title: bi(locale, 'Create failed', 'تعذر الإنشاء'),
        description: info.message,
        tone: 'bad',
      })
    } finally {
      setCreating(false)
    }
  }

  const columns = useMemo<DataTableColumn<FeatureMatrixRow>[]>(() => [
    {
      id: 'feature',
      header: bi(locale, 'xPanel tool', 'أداة xPanel'),
      sortValue: r => r.label,
      mobileRole: 'primary',
      cell: r => (
        <div className="min-w-0">
          <div className="font-medium text-text">{r.label}</div>
          <div className="font-mono text-[12px] leading-[18px] text-muted">
            <Bdi>{r.key}</Bdi>
          </div>
        </div>
      ),
    },
    {
      id: 'group',
      header: bi(locale, 'Category', 'الفئة'),
      sortValue: r => r.groupLabel,
      mobileRole: 'secondary',
      cell: r => <span className="text-text-2">{r.groupLabel}</span>,
    },
    {
      id: 'enabled',
      header: bi(locale, 'Access', 'الإتاحة'),
      sortValue: r => (draftDisabled.has(r.key) ? 0 : 1),
      align: 'end',
      mobileRole: 'metric',
      cell: (r) => {
        const enabled = !draftDisabled.has(r.key)
        return (
          <label className="inline-flex items-center justify-end gap-2 min-h-[44px] sm:min-h-[32px] cursor-pointer">
            <input
              type="checkbox"
              checked={enabled}
              disabled={!canEditSelected}
              onChange={e => toggleFeature(r.key, e.target.checked)}
              aria-label={bi(locale, `Enable ${r.label}`, `تفعيل ${r.label}`)}
              className="size-4 accent-accent cursor-pointer"
            />
            <StatusBadge
              tone={enabled ? 'ok' : 'neutral'}
              label={enabled ? t('common.enabled') : t('common.disabled')}
            />
          </label>
        )
      },
    },
  ], [locale, t, draftDisabled, canEditSelected, toggleFeature])

  const assignedPlansCount = useMemo(
    () => plans.filter(p => p.featureListId === selectedListId).length,
    [plans, selectedListId],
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
          label: bi(locale, 'Create feature list', 'إنشاء قائمة مزايا'),
          icon: <Plus className="size-4" />,
          onClick: () => {
            setNewListName('')
            setDuplicateFromId('')
            setCreateOpen(true)
          },
        }}
        secondaryActions={selectedList ? [
          {
            id: 'duplicate',
            label: bi(locale, 'Duplicate current list', 'نسخ القائمة الحالية'),
            icon: <Copy className="size-4" />,
            onSelect: () => {
              setNewListName(`${selectedList.name} Copy`)
              setDuplicateFromId(selectedList.id)
              setCreateOpen(true)
            },
          },
          ...(canEditSelected
            ? [{
                id: 'delete',
                label: t('common.delete'),
                icon: <Trash2 className="size-4" />,
                destructive: true,
                onSelect: () => setDeleteTarget(selectedList),
              }]
            : []),
        ] : []}
      />

      {error && <ErrorState message={error.message} unknownOutcome={error.unknownOutcome} onRetry={() => void load()} />}

      <LiveFormNotice form={draftForm} />

      {loading ? (
        <TableSkeleton rows={6} columns={3} />
      ) : (
        <DataTable
          rows={filteredRows}
          columns={columns}
          getRowId={r => r.key}
          getRowLabel={r => r.label}
          searchable
          searchPlaceholder={bi(locale, 'Search tools or keys...', 'ابحث عن الأدوات أو المفاتيح...')}
          searchMatcher={(r, q) =>
            r.label.toLowerCase().includes(q)
            || r.key.toLowerCase().includes(q)
            || r.groupLabel.toLowerCase().includes(q)}
          toolbarExtra={
            <div className="flex flex-wrap items-center gap-2">
              {lists.length > 0 && (
                <div className="w-44">
                  <Select
                    ariaLabel={bi(locale, 'Feature list', 'قائمة المزايا')}
                    value={selectedListId}
                    onValueChange={handleSelectList}
                    options={lists.map(l => ({ value: l.id, label: l.name }))}
                  />
                </div>
              )}
              {selectedList && (
                <div className="w-40">
                  <Input
                    aria-label={bi(locale, 'List name', 'اسم القائمة')}
                    value={draftName}
                    onChange={e => setDraftName(e.target.value)}
                    disabled={!canEditSelected}
                  />
                </div>
              )}
              <div className="w-40">
                <Select
                  ariaLabel={bi(locale, 'Filter by category', 'تصفية حسب الفئة')}
                  value={groupFilter}
                  onValueChange={setGroupFilter}
                  options={[
                    { value: 'all', label: bi(locale, 'All categories', 'كل الفئات') },
                    ...FEATURE_GROUPS.map(g => ({ value: g.id, label: bi(locale, g.en, g.ar) })),
                    ...(pluginFeatures.length > 0 ? [{ value: 'plugins', label: bi(locale, 'Plugins', 'الإضافات') }] : []),
                  ]}
                />
              </div>
              {selectedList && (
                <span className="text-[12px] leading-[18px] text-muted tabular-nums">
                  {bi(locale, `${formatNumber(assignedPlansCount, locale)} plans`, `${formatNumber(assignedPlansCount, locale)} خطط`)}
                </span>
              )}
              {canEditSelected && (
                <Button variant="primary" size="sm" leadingIcon={<Save className="size-4" />} loading={saving} onClick={() => void handleSaveSelected()}>
                  {t('common.save')}
                </Button>
              )}
            </div>
          }
          emptyTitle={bi(locale, 'No matching features', 'لا توجد مزايا مطابقة')}
          emptyDescription={bi(locale, 'Clear filters to see all xPanel tools and plugins.', 'امسح المرشحات لعرض كافة أدوات وإضافات xPanel.')}
        />
      )}

      <Dialog
        open={createOpen}
        onOpenChange={(open) => { if (!open && !creating) setCreateOpen(false) }}
        title={duplicateFromId ? bi(locale, 'Duplicate feature list', 'نسخ قائمة المزايا') : bi(locale, 'Create feature list', 'إنشاء قائمة مزايا')}
        footer={
          <>
            <Button variant="secondary" onClick={() => setCreateOpen(false)} disabled={creating}>
              {t('common.cancel')}
            </Button>
            <Button variant="primary" loading={creating} onClick={() => void handleCreateList()}>
              {t('common.create')}
            </Button>
          </>
        }
      >
        <div className="ds-form">
          <Field label={bi(locale, 'List name', 'اسم القائمة')} required>
            {({ id }) => (
              <Input
                id={id}
                value={newListName}
                onChange={e => setNewListName(e.target.value)}
                maxLength={128}
                placeholder={bi(locale, 'Standard Hosting', 'الاستضافة القياسية')}
              />
            )}
          </Field>
          {lists.length > 0 && (
            <Field label={bi(locale, 'Copy disabled features from (optional)', 'نسخ المزايا المعطلة من (اختياري)')}>
              {({ id }) => (
                <Select
                  id={id}
                  value={duplicateFromId || '__none__'}
                  onValueChange={v => setDuplicateFromId(v === '__none__' ? '' : v)}
                  options={[
                    { value: '__none__', label: bi(locale, 'Start with all tools enabled', 'البدء بتفعيل جميع الأدوات') },
                    ...lists.map(l => ({ value: l.id, label: l.name })),
                  ]}
                />
              )}
            </Field>
          )}
        </div>
      </Dialog>

      <ConfirmDialog
        open={deleteTarget !== null}
        onOpenChange={(open) => { if (!open) setDeleteTarget(null) }}
        title={bi(locale, 'Delete feature list', 'حذف قائمة المزايا')}
        description={bi(locale, 'A feature list used by a plan cannot be deleted until the plan switches to another list.', 'لا يمكن حذف قائمة مرتبطة بخطة حتى يتم تغيير قائمة الخطة.')}
        targetLabel={deleteTarget?.name}
        destructive
        confirmLabel={t('common.delete')}
        onConfirm={async () => {
          if (!deleteTarget) return
          await apiDelete(`/api/feature-lists/${deleteTarget.id}`)
          pushToast({ title: bi(locale, 'Feature list deleted', 'تم حذف قائمة المزايا'), tone: 'ok' })
          await load()
        }}
      />
    </div>
  )
}
