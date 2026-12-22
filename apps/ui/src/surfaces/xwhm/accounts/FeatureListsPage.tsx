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
import { apiDelete, apiGet, apiPatch, apiPost, readIfAllowed } from '../../../lib/api-client.ts'
import { useAuth } from '../../../lib/auth-context.tsx'
import { formatNumber } from '../../../lib/formatters.ts'
import { translate, useI18n } from '../../../lib/i18n.tsx'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import { FEATURE_GROUPS, XPANEL_FEATURE_CATALOG, type FeatureCatalogEntry } from './feature-catalog.ts'
import {
  buildBreadcrumbs,
  extractErrorMessage,
  type FeatureListRecord,
  type PlanRecord,
  type WorkspacePageProps,
} from './shared.tsx'
import './messages.ts'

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
      apiGet<{ pluginFeatures: readonly PluginFeatureEntry[] }>('/api/server/plan-features/plugins', { signal }),
      readIfAllowed(apiGet<{ plans: readonly PlanRecord[] }>('/api/plans', { signal }), { plans: [] }),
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
    const groupMap = new Map(FEATURE_GROUPS.map(g => [g.id, translate(locale, g.label)]))
    const rows: FeatureMatrixRow[] = XPANEL_FEATURE_CATALOG.map((entry: FeatureCatalogEntry) => ({
      key: entry.key,
      groupId: entry.groupId,
      groupLabel: groupMap.get(entry.groupId) ?? entry.groupId,
      label: translate(locale, entry.label),
    }))
    const pluginGroupLabel = translate(locale, 'xwhmAccounts.featureLists.plugins')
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
        title: translate(locale, 'xwhmAccounts.featureLists.featureListSaved'),
        description: draftName.trim() || selectedList.name,
        tone: 'ok',
      })
      draftForm.markSaved()
      await load()
    } catch (err) {
      const info = extractErrorMessage(err, locale)
      pushToast({
        title: translate(locale, 'xwhmAccounts.common.saveFailed'),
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
        title: translate(locale, 'xwhmAccounts.featureLists.featureListCreated'),
        description: res.featureList.name,
        tone: 'ok',
      })
      await load()
      handleSelectList(res.featureList.id)
    } catch (err) {
      const info = extractErrorMessage(err, locale)
      pushToast({
        title: translate(locale, 'xwhmAccounts.featureLists.createFailed'),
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
      header: translate(locale, 'xwhmAccounts.featureLists.xpanelTool'),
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
      header: translate(locale, 'xwhmAccounts.featureLists.category'),
      sortValue: r => r.groupLabel,
      mobileRole: 'secondary',
      cell: r => <span className="text-text-2">{r.groupLabel}</span>,
    },
    {
      id: 'enabled',
      header: translate(locale, 'xwhmAccounts.featureLists.access'),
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
              aria-label={translate(locale, 'xwhmAccounts.featureLists.enableLabel', { label: r.label })}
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
          label: translate(locale, 'xwhmAccounts.featureLists.createFeatureList'),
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
            label: translate(locale, 'xwhmAccounts.featureLists.duplicateCurrentList'),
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
          searchPlaceholder={translate(locale, 'xwhmAccounts.featureLists.searchToolsKeys')}
          searchMatcher={(r, q) =>
            r.label.toLowerCase().includes(q)
            || r.key.toLowerCase().includes(q)
            || r.groupLabel.toLowerCase().includes(q)}
          toolbarExtra={
            <div className="flex flex-wrap items-center gap-2">
              {lists.length > 0 && (
                <div className="w-44">
                  <Select
                    ariaLabel={translate(locale, 'xwhmAccounts.common.featureList')}
                    value={selectedListId}
                    onValueChange={handleSelectList}
                    options={lists.map(l => ({ value: l.id, label: l.name }))}
                  />
                </div>
              )}
              {selectedList && (
                <div className="w-40">
                  <Input
                    aria-label={translate(locale, 'xwhmAccounts.common.listName')}
                    value={draftName}
                    onChange={e => setDraftName(e.target.value)}
                    disabled={!canEditSelected}
                  />
                </div>
              )}
              <div className="w-40">
                <Select
                  ariaLabel={translate(locale, 'xwhmAccounts.featureLists.filterCategory')}
                  value={groupFilter}
                  onValueChange={setGroupFilter}
                  options={[
                    { value: 'all', label: translate(locale, 'xwhmAccounts.featureLists.allCategories') },
                    ...FEATURE_GROUPS.map(g => ({ value: g.id, label: translate(locale, g.label) })),
                    ...(pluginFeatures.length > 0 ? [{ value: 'plugins', label: translate(locale, 'xwhmAccounts.featureLists.plugins') }] : []),
                  ]}
                />
              </div>
              {selectedList && (
                <span className="text-[12px] leading-[18px] text-muted tabular-nums">
                  {translate(locale, 'xwhmAccounts.featureLists.assignedplanscountPlans', { assignedPlansCount: formatNumber(assignedPlansCount, locale) })}
                </span>
              )}
              {canEditSelected && (
                <Button variant="primary" size="sm" leadingIcon={<Save className="size-4" />} loading={saving} onClick={() => void handleSaveSelected()}>
                  {t('common.save')}
                </Button>
              )}
            </div>
          }
          emptyTitle={translate(locale, 'xwhmAccounts.featureLists.noMatchingFeatures')}
          emptyDescription={translate(locale, 'xwhmAccounts.featureLists.clearFiltersSeeAllXpanel')}
        />
      )}

      <Dialog
        open={createOpen}
        onOpenChange={(open) => { if (!open && !creating) setCreateOpen(false) }}
        title={duplicateFromId ? translate(locale, 'xwhmAccounts.featureLists.duplicateFeatureList') : translate(locale, 'xwhmAccounts.featureLists.createFeatureList')}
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
          <Field label={translate(locale, 'xwhmAccounts.common.listName')} required>
            {({ id }) => (
              <Input
                id={id}
                value={newListName}
                onChange={e => setNewListName(e.target.value)}
                maxLength={128}
                placeholder={translate(locale, 'xwhmAccounts.featureLists.standardHosting')}
              />
            )}
          </Field>
          {lists.length > 0 && (
            <Field label={translate(locale, 'xwhmAccounts.featureLists.copyDisabledFeaturesOptional')}>
              {({ id }) => (
                <Select
                  id={id}
                  value={duplicateFromId || '__none__'}
                  onValueChange={v => setDuplicateFromId(v === '__none__' ? '' : v)}
                  options={[
                    { value: '__none__', label: translate(locale, 'xwhmAccounts.featureLists.startAllToolsEnabled') },
                    ...lists.map(l => ({ value: l.id, label: l.name })),
                  ]}
                />
              )}
            </Field>
          )}
        </div>
      </Dialog>

      <ConfirmDialog
        reversible={false}
        open={deleteTarget !== null}
        onOpenChange={(open) => { if (!open) setDeleteTarget(null) }}
        title={translate(locale, 'xwhmAccounts.featureLists.deleteFeatureList')}
        description={translate(locale, 'xwhmAccounts.featureLists.listDeletedCannotUndoneList')}
        targetLabel={deleteTarget?.name ?? ''}
        destructive
        confirmLabel={t('common.delete')}
        onConfirm={async () => {
          if (!deleteTarget) return
          await apiDelete(`/api/feature-lists/${deleteTarget.id}`)
          pushToast({ title: translate(locale, 'xwhmAccounts.featureLists.featureListDeleted'), tone: 'ok' })
          await load()
        }}
      />
    </div>
  )
}
