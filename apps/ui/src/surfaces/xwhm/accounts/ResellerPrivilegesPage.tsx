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
  type RowAction,
} from '../../../components/index.ts'
import { apiDelete, apiGet, apiPatch, apiPost, apiPut } from '../../../lib/api-client.ts'
import { formatNumber } from '../../../lib/formatters.ts'
import { translate, useI18n } from '../../../lib/i18n.tsx'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import {
  buildBreadcrumbs,
  extractErrorMessage,
  type ResellerAclKey,
  type ResellerAclListRecord,
  type ResellerRecord,
  type WorkspacePageProps,
} from './shared.tsx'
import { ALL_RESELLER_ACLS, RESELLER_ACL_GROUPS } from './reseller-acls.ts'
import './messages.ts'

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
        title: translate(locale, 'xwhmAccounts.resellerPrivileges.resellerPrivilegesSaved'),
        description: formatNumber(dirtyResellerIds.length, locale),
        tone: 'ok',
      })
      aclForm.markSaved()
      await load()
    } catch (err) {
      const info = extractErrorMessage(err, locale)
      pushToast({ title: translate(locale, 'xwhmAccounts.common.saveFailed'), description: info.message, tone: 'bad' })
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
      pushToast({ title: translate(locale, 'xwhmAccounts.resellerPrivileges.privilegeListSaved'), tone: 'ok' })
      await load()
    } catch (err) {
      const info = extractErrorMessage(err, locale)
      pushToast({ title: translate(locale, 'xwhmAccounts.common.saveFailed'), description: info.message, tone: 'bad' })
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
        title: translate(locale, 'xwhmAccounts.resellerPrivileges.privilegeListApplied'),
        description: applyListName,
        tone: 'ok',
      })
      await load()
    } catch (err) {
      const info = extractErrorMessage(err, locale)
      pushToast({ title: translate(locale, 'xwhmAccounts.resellerPrivileges.applyFailed'), description: info.message, tone: 'bad' })
    } finally {
      setApplying(false)
    }
  }

  const listColumns = useMemo<DataTableColumn<ResellerAclListRecord>[]>(() => [
    {
      id: 'name',
      header: translate(locale, 'xwhmAccounts.common.listName'),
      sortValue: r => r.name,
      mobileRole: 'primary',
      cell: r => <span className="font-mono font-semibold text-text"><Bdi>{r.name}</Bdi></span>,
    },
    {
      id: 'acls',
      header: translate(locale, 'xwhmAccounts.resellerPrivileges.privileges'),
      mobileRole: 'secondary',
      cell: (r) => {
        const map = new Map(ALL_RESELLER_ACLS.map(a => [a.key, translate(locale, a.label)]))
        return (
          <span className="text-[13px] text-text-2">
            {r.acl.length > 0 ? r.acl.map(k => map.get(k) ?? k).join(', ') : t('common.none')}
          </span>
        )
      },
    },
  ], [locale, t])

  const listActions = useMemo<RowAction<ResellerAclListRecord>[]>(() => [
    {
      id: 'apply',
      action: r => (
        <Button
          variant="secondary"
          size="sm"
          onClick={() => {
            setApplyListName(r.name)
            setApplyResellerIds(resellers.map(res => res.id))
            setApplyDialogOpen(true)
          }}
        >
          {translate(locale, 'common.apply')}
        </Button>
      ),
    },
    {
      id: 'delete',
      action: r => (
        <Button
          variant="ghost"
          size="sm"
          leadingIcon={<Trash2 className="size-3.5 text-bad" />}
          onClick={() => setDeleteListTarget(r)}
        >
          {t('common.delete')}
        </Button>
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
            label: translate(locale, 'xwhmAccounts.resellerPrivileges.savePrivilegeList'),
            icon: <Plus className="size-4" />,
            onSelect: () => {
              setListName('')
              setListAcl([])
              setListDialogOpen(true)
            },
          },
          {
            id: 'apply-list',
            label: translate(locale, 'xwhmAccounts.resellerPrivileges.resetResellersList'),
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
              label: translate(locale, 'xwhmAccounts.resellerPrivileges.privilegeMatrix'),
              content: resellers.length === 0 ? (
                <div className="ds-card">
                  <EmptyState
                    title={translate(locale, 'xwhmAccounts.common.noResellersYet')}
                    description={translate(locale, 'xwhmAccounts.resellerPrivileges.createResellerFirstConfigureTheir')}
                  />
                </div>
              ) : (
                <div className="ds-table-card">
                  <div className="ds-table-wrap" role="region" tabIndex={0} aria-label={pageTitle}>
                    <table className="ds-table ds-table--pinned">
                      <thead>
                        <tr>
                          <th scope="col">{translate(locale, 'xwhmAccounts.resellerPrivileges.privilege')}</th>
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
                            <th scope="rowgroup" colSpan={1 + resellers.length} className="bg-subtle px-4 py-2 text-[12px] font-semibold text-text-2 text-start max-sm:col-span-2">
                              <span>{translate(locale, group.label)}</span>
                            </th>
                          </tr>
                          {group.items.map(item => (
                            <tr key={item.key}>
                              <th scope="row" className="text-start font-medium whitespace-nowrap text-text max-sm:col-span-2 sm:px-4">
                                {translate(locale, item.label)}
                              </th>
                              {resellers.map((r) => {
                                const checked = draftAclByReseller[r.id]?.has(item.key) ?? false
                                return (
                                  <td key={r.id} className="max-sm:-mb-1 sm:text-center">
                                    <label className="inline-flex items-center justify-center gap-2 min-w-[44px] min-h-[44px] sm:min-w-[28px] sm:min-h-[28px] cursor-pointer">
                                      <input
                                        type="checkbox"
                                        checked={checked}
                                        onChange={e => toggleResellerAcl(r.id, item.key, e.target.checked)}
                                        aria-label={translate(locale, 'xwhmAccounts.resellerPrivileges.aclForReseller', { acl: translate(locale, item.label), reseller: r.username })}
                                        className="size-4 accent-accent cursor-pointer"
                                      />
                                      {/* A phone has no header row to name the column. */}
                                      <Bdi className="sm:hidden">{r.username}</Bdi>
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
              label: translate(locale, 'xwhmAccounts.resellerPrivileges.savedPrivilegeLists'),
              content: (
                <DataTable
                  rows={aclLists}
                  columns={listColumns}
                  rowActions={listActions}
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
                      {translate(locale, 'xwhmAccounts.resellerPrivileges.newList')}
                    </Button>
                  }
                  emptyTitle={translate(locale, 'xwhmAccounts.resellerPrivileges.noSavedPrivilegeLists')}
                />
              ),
            },
          ]}
        />
      )}

      <Dialog
        open={listDialogOpen}
        onOpenChange={(open) => { if (!open && !savingList) setListDialogOpen(false) }}
        title={translate(locale, 'xwhmAccounts.resellerPrivileges.savePrivilegeList')}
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
          <Field label={translate(locale, 'xwhmAccounts.common.listName')} required>
            {({ id }) => <Input id={id} technicalLtr maxLength={64} value={listName} onChange={e => setListName(e.target.value)} />}
          </Field>
          <fieldset className="border border-line rounded-control p-3 space-y-2">
            <legend className="px-1 text-[13px] font-semibold text-text">{translate(locale, 'xwhmAccounts.resellerPrivileges.privileges')}</legend>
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
                  <span>{translate(locale, item.label)}</span>
                </label>
              ))}
            </div>
          </fieldset>
        </div>
      </Dialog>

      <Dialog
        open={applyDialogOpen}
        onOpenChange={(open) => { if (!open && !applying) setApplyDialogOpen(false) }}
        title={translate(locale, 'xwhmAccounts.resellerPrivileges.resetResellersPrivilegeList')}
        description={translate(locale, 'xwhmAccounts.resellerPrivileges.selectedResellersReceiveExactPrivileges')}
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
          <Field label={translate(locale, 'xwhmAccounts.resellerPrivileges.privilegeList')}>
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
            <legend className="px-1 text-[13px] font-semibold text-text">{translate(locale, 'xwhmAccounts.resellerPrivileges.resellers')}</legend>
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
        reversible={false}
        open={deleteListTarget !== null}
        onOpenChange={(open) => { if (!open) setDeleteListTarget(null) }}
        title={translate(locale, 'xwhmAccounts.resellerPrivileges.deletePrivilegeList')}
        description={translate(locale, 'xwhmAccounts.resellerPrivileges.listDeletedCannotUndoneResellers')}
        targetLabel={deleteListTarget?.name ?? ''}
        destructive
        confirmLabel={t('common.delete')}
        onConfirm={async () => {
          if (!deleteListTarget) return
          await apiDelete(`/api/resellers/acl-lists/${encodeURIComponent(deleteListTarget.name)}`)
          pushToast({ title: translate(locale, 'xwhmAccounts.resellerPrivileges.privilegeListDeleted'), tone: 'ok' })
          await load()
        }}
      />
    </div>
  )
}
