import { CheckSquare, Plus, Save, Trash2 } from 'lucide-react'
import { useMemo, useState } from 'react'
import {
  Bdi,
  Button,
  ConfirmDialog,
  DataTable,
  Dialog,
  EmptyState,
  ErrorState,
  Field,
  Input,
  LiveFormNotice,
  LiveReadState,
  PageHeader,
  Select,
  TableSkeleton,
  Tabs,
  useToast,
  type DataTableColumn,
} from '../../../components/index.ts'
import { apiDelete, apiGet, apiPatch, apiPost, apiPut } from '../../../lib/api-client.ts'
import { formatNumber } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import {
  ALL_RESELLER_ACLS,
  bi,
  buildBreadcrumbs,
  extractErrorMessage,
  RESELLER_ACL_GROUPS,
  type ResellerAclKey,
  type ResellerAclListRecord,
  type ResellerRecord,
  type WorkspacePageProps,
} from './shared.tsx'

export default function ResellerPrivilegesPage({ surface, section, page }: WorkspacePageProps) {
  const { locale, t, tPage, tSection } = useI18n()
  const { pushToast } = useToast()

  const { data, loading, error: loadError, reload: load } = useLiveResource(async (signal) => {
    const [resRes, listRes] = await Promise.all([
      apiGet<{ resellers: readonly ResellerRecord[] }>('/api/resellers', { signal }),
      apiGet<{ aclLists: readonly ResellerAclListRecord[] }>('/api/resellers/acl-lists', { signal }),
    ])
    return { resellers: resRes.resellers ?? [], aclLists: listRes.aclLists }
  })
  const resellers: readonly ResellerRecord[] = data?.resellers ?? []
  const aclLists: readonly ResellerAclListRecord[] = data?.aclLists ?? []
  const error = useMemo(() => (loadError ? extractErrorMessage(loadError, locale) : null), [loadError, locale])

  // Sorted keys, so a draft that toggles back to the saved set compares equal to it.
  const savedAcl = useMemo(() => {
    if (!data) return null
    const out: Record<string, readonly ResellerAclKey[]> = {}
    for (const r of data.resellers) out[r.id] = [...r.acl].sort()
    return out
  }, [data])
  const aclForm = useLiveForm<Readonly<Record<string, readonly ResellerAclKey[]>>>(savedAcl, {})
  const draftAclByReseller = useMemo(() => {
    const out: Record<string, ReadonlySet<ResellerAclKey>> = {}
    for (const [id, acl] of Object.entries(aclForm.values)) out[id] = new Set(acl)
    return out
  }, [aclForm.values])
  const [savingMatrix, setSavingMatrix] = useState(false)

  const [listDialogOpen, setListDialogOpen] = useState(false)
  const [listName, setListName] = useState('')
  const [listAcl, setListAcl] = useState<readonly ResellerAclKey[]>([])
  const [savingList, setSavingList] = useState(false)

  const [applyListName, setApplyListName] = useState('')
  const [applyResellerIds, setApplyResellerIds] = useState<readonly string[]>([])
  const [applyDialogOpen, setApplyDialogOpen] = useState(false)
  const [applying, setApplying] = useState(false)

  const [deleteListTarget, setDeleteListTarget] = useState<ResellerAclListRecord | null>(null)

  const dirtyResellerIds = useMemo(() => {
    return resellers
      .filter((r) => {
        const draft = draftAclByReseller[r.id]
        if (!draft) return false
        if (draft.size !== r.acl.length) return true
        return r.acl.some(k => !draft.has(k))
      })
      .map(r => r.id)
  }, [resellers, draftAclByReseller])

  const toggleResellerAcl = (resellerId: string, key: ResellerAclKey, checked: boolean) => {
    aclForm.setValues((prev) => {
      const nextSet = new Set(prev[resellerId] ?? [])
      if (checked) nextSet.add(key)
      else nextSet.delete(key)
      return { ...prev, [resellerId]: [...nextSet].sort() }
    })
  }

  const handleSaveMatrix = async () => {
    if (savingMatrix || dirtyResellerIds.length === 0) return
    setSavingMatrix(true)
    try {
      for (const id of dirtyResellerIds) {
        const acl = [...(draftAclByReseller[id] ?? [])]
        await apiPatch(`/api/resellers/${id}`, { acl })
      }
      pushToast({
        title: bi(locale, 'Reseller privileges saved', 'تم حفظ صلاحيات الموزعين'),
        description: formatNumber(dirtyResellerIds.length, locale),
        tone: 'ok',
      })
      aclForm.markSaved()
      await load()
    } catch (err) {
      const info = extractErrorMessage(err, locale)
      pushToast({ title: bi(locale, 'Save failed', 'تعذر الحفظ'), description: info.message, tone: 'bad' })
    } finally {
      setSavingMatrix(false)
    }
  }

  const handleSaveAclList = async () => {
    if (savingList || !listName.trim()) return
    setSavingList(true)
    try {
      await apiPut(`/api/resellers/acl-lists/${encodeURIComponent(listName.trim())}`, { acl: listAcl })
      setListDialogOpen(false)
      pushToast({ title: bi(locale, 'Privilege list saved', 'تم حفظ قائمة الصلاحيات'), tone: 'ok' })
      await load()
    } catch (err) {
      const info = extractErrorMessage(err, locale)
      pushToast({ title: bi(locale, 'Save failed', 'تعذر الحفظ'), description: info.message, tone: 'bad' })
    } finally {
      setSavingList(false)
    }
  }

  const handleApplyAclList = async () => {
    if (applying || !applyListName || applyResellerIds.length === 0) return
    setApplying(true)
    try {
      await apiPost(`/api/resellers/acl-lists/${encodeURIComponent(applyListName)}/apply`, {
        resellerIds: applyResellerIds,
      })
      setApplyDialogOpen(false)
      pushToast({
        title: bi(locale, 'Privilege list applied', 'تم تطبيق قائمة الصلاحيات'),
        description: applyListName,
        tone: 'ok',
      })
      await load()
    } catch (err) {
      const info = extractErrorMessage(err, locale)
      pushToast({ title: bi(locale, 'Apply failed', 'تعذر التطبيق'), description: info.message, tone: 'bad' })
    } finally {
      setApplying(false)
    }
  }

  const listColumns = useMemo<DataTableColumn<ResellerAclListRecord>[]>(() => [
    {
      id: 'name',
      header: bi(locale, 'List name', 'اسم القائمة'),
      sortValue: r => r.name,
      mobileRole: 'primary',
      cell: r => <span className="font-mono font-semibold text-text"><Bdi>{r.name}</Bdi></span>,
    },
    {
      id: 'acls',
      header: bi(locale, 'Privileges', 'الصلاحيات'),
      mobileRole: 'secondary',
      cell: (r) => {
        const map = new Map(ALL_RESELLER_ACLS.map(a => [a.key, bi(locale, a.en, a.ar)]))
        return (
          <span className="text-[13px] text-text-2">
            {r.acl.length > 0 ? r.acl.map(k => map.get(k) ?? k).join(', ') : t('common.none')}
          </span>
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
          <Button
            variant="secondary"
            size="sm"
            onClick={() => {
              setApplyListName(r.name)
              setApplyResellerIds(resellers.map(res => res.id))
              setApplyDialogOpen(true)
            }}
          >
            {bi(locale, 'Apply', 'تطبيق')}
          </Button>
          <Button
            variant="ghost"
            size="sm"
            leadingIcon={<Trash2 className="size-3.5 text-bad" />}
            onClick={() => setDeleteListTarget(r)}
          >
            {t('common.delete')}
          </Button>
        </div>
      ),
    },
  ], [locale, t, resellers])

  const pageTitle = tPage(surface, page.id, page.name)
  const sectionTitle = tSection(surface, section.id, section.name)

  return (
    <div className="space-y-4">
      <PageHeader
        title={pageTitle}
        breadcrumbs={buildBreadcrumbs(surface, sectionTitle, pageTitle, page.route)}
        statusPill={<LiveReadState state={page.disposition ?? 'verified'} />}
        primaryAction={{
          label: t('common.save'),
          icon: <Save className="size-4" />,
          disabled: dirtyResellerIds.length === 0 || savingMatrix,
          onClick: () => { void handleSaveMatrix() },
        }}
        secondaryActions={[
          {
            id: 'new-list',
            label: bi(locale, 'Save privilege list', 'حفظ قائمة صلاحيات'),
            icon: <Plus className="size-4" />,
            onSelect: () => {
              setListName('')
              setListAcl([])
              setListDialogOpen(true)
            },
          },
          {
            id: 'apply-list',
            label: bi(locale, 'Reset resellers from list', 'إعادة ضبط الموزعين من قائمة'),
            icon: <CheckSquare className="size-4" />,
            disabled: aclLists.length === 0 || resellers.length === 0,
            onSelect: () => {
              setApplyListName(aclLists[0]?.name ?? '')
              setApplyResellerIds([])
              setApplyDialogOpen(true)
            },
          },
        ]}
      />

      {error && <ErrorState message={error.message} unknownOutcome={error.unknownOutcome} onRetry={() => void load()} />}

      <LiveFormNotice form={aclForm} />

      {loading ? (
        <TableSkeleton rows={6} columns={4} />
      ) : (
        <Tabs
          defaultValue="matrix"
          items={[
            {
              value: 'matrix',
              label: bi(locale, 'Privilege matrix', 'مصفوفة الصلاحيات'),
              content: resellers.length === 0 ? (
                <div className="ds-card">
                  <EmptyState
                    title={bi(locale, 'No resellers yet', 'لا يوجد موزعون بعد')}
                    description={bi(locale, 'Create a reseller first to configure their privileges.', 'أنشئ موزعًا أولًا لضبط صلاحياته.')}
                  />
                </div>
              ) : (
                <div className="ds-table-card">
                  <div className="ds-table-wrap" role="region" tabIndex={0} aria-label={pageTitle}>
                    <table className="ds-table">
                      <thead>
                        <tr>
                          <th scope="col">{bi(locale, 'Privilege', 'الصلاحية')}</th>
                          {resellers.map(r => (
                            <th key={r.id} scope="col" className="text-center">
                              <Bdi>{r.username}</Bdi>
                            </th>
                          ))}
                        </tr>
                      </thead>
                      {RESELLER_ACL_GROUPS.map(group => (
                        <tbody key={group.id}>
                          <tr>
                            <th scope="rowgroup" colSpan={1 + resellers.length} className="bg-subtle px-4 py-2 text-[12px] font-semibold text-text-2 text-start">
                              {bi(locale, group.en, group.ar)}
                            </th>
                          </tr>
                          {group.items.map(item => (
                            <tr key={item.key}>
                              <th scope="row" className="px-4 py-3 text-start font-medium text-text">
                                <div>{bi(locale, item.en, item.ar)}</div>
                                <div className="font-mono text-[12px] text-muted">
                                  <Bdi>{item.key}</Bdi>
                                </div>
                              </th>
                              {resellers.map((r) => {
                                const checked = draftAclByReseller[r.id]?.has(item.key) ?? false
                                return (
                                  <td key={r.id} className="text-center">
                                    <label className="inline-flex items-center justify-center min-w-[44px] min-h-[44px] sm:min-w-[28px] sm:min-h-[28px] cursor-pointer">
                                      <input
                                        type="checkbox"
                                        checked={checked}
                                        onChange={e => toggleResellerAcl(r.id, item.key, e.target.checked)}
                                        aria-label={bi(locale, `${item.en} for ${r.username}`, `${item.ar} للموزع ${r.username}`)}
                                        className="size-4 accent-accent cursor-pointer"
                                      />
                                    </label>
                                  </td>
                                )
                              })}
                            </tr>
                          ))}
                        </tbody>
                      ))}
                    </table>
                  </div>
                </div>
              ),
            },
            {
              value: 'lists',
              label: bi(locale, 'Saved privilege lists', 'قوائم الصلاحيات المحفوظة'),
              content: (
                <DataTable
                  rows={aclLists}
                  columns={listColumns}
                  getRowId={r => r.name}
                  getRowLabel={r => r.name}
                  searchable
                  toolbarExtra={
                    <Button
                      variant="primary"
                      size="sm"
                      leadingIcon={<Plus className="size-4" />}
                      onClick={() => {
                        setListName('')
                        setListAcl([])
                        setListDialogOpen(true)
                      }}
                    >
                      {bi(locale, 'New list', 'قائمة جديدة')}
                    </Button>
                  }
                  emptyTitle={bi(locale, 'No saved privilege lists', 'لا توجد قوائم صلاحيات محفوظة')}
                />
              ),
            },
          ]}
        />
      )}

      <Dialog
        open={listDialogOpen}
        onOpenChange={(open) => { if (!open && !savingList) setListDialogOpen(false) }}
        title={bi(locale, 'Save privilege list', 'حفظ قائمة صلاحيات')}
        footer={
          <>
            <Button variant="secondary" onClick={() => setListDialogOpen(false)} disabled={savingList}>
              {t('common.cancel')}
            </Button>
            <Button variant="primary" loading={savingList} onClick={() => void handleSaveAclList()}>
              {t('common.save')}
            </Button>
          </>
        }
      >
        <div className="ds-form">
          <Field label={bi(locale, 'List name', 'اسم القائمة')} required>
            {({ id }) => <Input id={id} technicalLtr maxLength={64} value={listName} onChange={e => setListName(e.target.value)} />}
          </Field>
          <fieldset className="border border-line rounded-control p-3 space-y-2">
            <legend className="px-1 text-[13px] font-semibold text-text">{bi(locale, 'Privileges', 'الصلاحيات')}</legend>
            <div className="grid grid-cols-1 sm:grid-cols-2 gap-1.5">
              {ALL_RESELLER_ACLS.map(item => (
                <label key={item.key} className="inline-flex items-center gap-2 min-h-[44px] sm:min-h-[28px] text-[13px] cursor-pointer">
                  <input
                    type="checkbox"
                    checked={listAcl.includes(item.key)}
                    onChange={(e) => {
                      setListAcl(prev => e.target.checked ? [...prev, item.key] : prev.filter(k => k !== item.key))
                    }}
                    className="size-4 accent-accent cursor-pointer"
                  />
                  <span>{bi(locale, item.en, item.ar)}</span>
                </label>
              ))}
            </div>
          </fieldset>
        </div>
      </Dialog>

      <Dialog
        open={applyDialogOpen}
        onOpenChange={(open) => { if (!open && !applying) setApplyDialogOpen(false) }}
        title={bi(locale, 'Reset resellers from privilege list', 'إعادة ضبط الموزعين من قائمة الصلاحيات')}
        description={bi(locale, 'Selected resellers will receive the exact privileges in the chosen list.', 'سيحصل الموزعون المحددون على الصلاحيات المحددة في القائمة المختارة.')}
        footer={
          <>
            <Button variant="secondary" onClick={() => setApplyDialogOpen(false)} disabled={applying}>
              {t('common.cancel')}
            </Button>
            <Button variant="primary" loading={applying} onClick={() => void handleApplyAclList()}>
              {t('common.apply')}
            </Button>
          </>
        }
      >
        <div className="ds-form">
          <Field label={bi(locale, 'Privilege list', 'قائمة الصلاحيات')}>
            {({ id }) => (
              <Select
                id={id}
                value={applyListName}
                onValueChange={setApplyListName}
                options={aclLists.map(l => ({ value: l.name, label: l.name }))}
              />
            )}
          </Field>
          <fieldset className="border border-line rounded-control p-3 space-y-2">
            <legend className="px-1 text-[13px] font-semibold text-text">{bi(locale, 'Resellers', 'الموزعون')}</legend>
            <div className="grid grid-cols-1 sm:grid-cols-2 gap-1.5">
              {resellers.map(r => (
                <label key={r.id} className="inline-flex items-center gap-2 min-h-[44px] sm:min-h-[28px] text-[13px] cursor-pointer">
                  <input
                    type="checkbox"
                    checked={applyResellerIds.includes(r.id)}
                    onChange={(e) => {
                      setApplyResellerIds(prev => e.target.checked ? [...prev, r.id] : prev.filter(id => id !== r.id))
                    }}
                    className="size-4 accent-accent cursor-pointer"
                  />
                  <Bdi>{r.username}</Bdi>
                </label>
              ))}
            </div>
          </fieldset>
        </div>
      </Dialog>

      <ConfirmDialog
        open={deleteListTarget !== null}
        onOpenChange={(open) => { if (!open) setDeleteListTarget(null) }}
        title={bi(locale, 'Delete privilege list', 'حذف قائمة الصلاحيات')}
        description={bi(locale, 'The list is deleted and this cannot be undone. Resellers keep their current privileges.', 'تُحذف القائمة ولا يمكن التراجع. يحتفظ الموزعون بصلاحياتهم الحالية.')}
        targetLabel={deleteListTarget?.name}
        destructive
        confirmLabel={t('common.delete')}
        onConfirm={async () => {
          if (!deleteListTarget) return
          await apiDelete(`/api/resellers/acl-lists/${encodeURIComponent(deleteListTarget.name)}`)
          pushToast({ title: bi(locale, 'Privilege list deleted', 'تم حذف قائمة الصلاحيات'), tone: 'ok' })
          await load()
        }}
      />
    </div>
  )
}
