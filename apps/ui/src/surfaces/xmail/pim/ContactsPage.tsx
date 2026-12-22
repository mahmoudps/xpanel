import {
  Download,
  FolderPlus,
  Plus,
  RefreshCw,
  Share2,
  Trash2,
  Upload,
  Users,
} from 'lucide-react'
import { useCallback, useMemo, useState } from 'react'
import { useNavigate } from 'react-router'
import { ActionMenu } from '../../../components/ActionMenu.tsx'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { Card } from '../../../components/Card.tsx'
import { ConfirmDialog } from '../../../components/ConfirmDialog.tsx'
import { DataTable, type DataTableBulkAction, type DataTableColumn } from '../../../components/DataTable.tsx'
import { Dialog } from '../../../components/Dialog.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { Field } from '../../../components/Field.tsx'
import { LiveReadState } from '../../../components/LiveReadState.tsx'
import { PageHeader } from '../../../components/PageHeader.tsx'
import { Select } from '../../../components/Select.tsx'
import { TableSkeleton } from '../../../components/Skeleton.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { ApiError } from '../../../lib/api-client.ts'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { useAuth } from '../../../lib/auth-context.tsx'
import { formatNumber } from '../../../lib/formatters.ts'
import type { WorkspaceViewProps } from '../../WorkspaceView.tsx'
import { endedEarly, sendEach } from '../bulk.ts'
import { ContactDrawer } from './ContactDrawer.tsx'
import { ContactShareDialog } from './ContactShareDialog.tsx'
import {
  deleteContact,
  downloadTextFile,
  exportAllContactsVcard,
  exportContactVcard,
  fetchContactGroups,
  fetchContacts,
  importContactsVcard,
  type PimContact,
  type PimContactGroupsSnapshot,
} from './pim-api.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import './messages.ts'

export function ContactsPage({ surface, section, page }: WorkspaceViewProps) {
  const navigate = useNavigate()
  const { mailbox: authMailbox } = useAuth()
  const { locale, t, tPage, tSection } = useI18n()
  const { pushToast } = useToast()

  const pageTitle = tPage(surface, page.id, page.name)
  const sectionTitle = tSection(surface, section.id, section.name)

  const { data, loading, error, stale, reload: loadDirectory } = useLiveResource(async () => {
    const [contactsRes, groups] = await Promise.allSettled([
      fetchContacts(),
      fetchContactGroups(),
    ])
    if (contactsRes.status === 'rejected') throw contactsRes.reason
    return { contactsRes: contactsRes.value, groups }
  })
  const contacts: readonly PimContact[] = data?.contactsRes.contacts ?? []
  const resolvedMailbox = data?.contactsRes.mailbox || null
  const groupsSnapshot: PimContactGroupsSnapshot | null = data?.groups.status === 'fulfilled' ? data.groups.value : null
  const describeFailure = (err: unknown): { readonly message: string; readonly unknownOutcome: boolean; readonly hostGated: boolean } =>
    err instanceof ApiError
      ? {
          message: err.reason === 'dav_store_too_large' ? t('xmailPim.pim.tooLargeError') : err.message,
          unknownOutcome: err.unknownOutcome,
          hostGated: err.hostGated,
        }
      : { message: t('states.errorDefaultBody'), unknownOutcome: false, hostGated: false }
  const loadError = error ? describeFailure(error) : null
  const groupsError = data?.groups.status === 'rejected' ? describeFailure(data.groups.reason) : null

  const [scopeFilter, setScopeFilter] = useState<string>('__all__')
  const [drawerOpen, setDrawerOpen] = useState(false)
  const [editingContact, setEditingContact] = useState<PimContact | null>(null)

  const [importOpen, setImportOpen] = useState(false)
  const [importVcardText, setImportVcardText] = useState('')
  const [importing, setImporting] = useState(false)
  const [importError, setImportError] = useState<string | null>(null)

  const [deleteTarget, setDeleteTarget] = useState<PimContact | null>(null)
  const [shareContactId, setShareContactId] = useState<string | null>(null)
  const shareContact = contacts.find(c => c.id === shareContactId) ?? null
  const [bulkDeleteRows, setBulkDeleteRows] = useState<readonly PimContact[] | null>(null)

  const activeMailbox = resolvedMailbox ?? authMailbox

  const groupNames = useMemo(() => {
    const set = new Set<string>()
    for (const g of groupsSnapshot?.groups ?? []) set.add(g.name)
    for (const c of contacts) {
      for (const g of c.groups) set.add(g)
    }
    return [...set].sort((a, b) => a.localeCompare(b, locale))
  }, [groupsSnapshot, contacts, locale])

  const isOwnedContact = useCallback((contact: PimContact): boolean => {
    if (!activeMailbox) return true
    return contact.owner.toLowerCase() === activeMailbox.toLowerCase()
  }, [activeMailbox])

  const filteredContacts = useMemo(() => {
    if (scopeFilter === '__all__') return contacts
    if (scopeFilter === '__owned__') return contacts.filter(isOwnedContact)
    if (scopeFilter === '__shared__') return contacts.filter(c => !isOwnedContact(c))
    if (scopeFilter.startsWith('group:')) {
      const groupName = scopeFilter.slice('group:'.length)
      return contacts.filter(c => c.groups.includes(groupName))
    }
    return contacts
  }, [contacts, scopeFilter, isOwnedContact])

  const filterOptions = useMemo(() => [
    { value: '__all__', label: t('xmailPim.contacts.filterAll') },
    { value: '__owned__', label: t('xmailPim.contacts.filterOwned') },
    { value: '__shared__', label: t('xmailPim.contacts.filterShared') },
    ...groupNames.map(name => ({
      value: `group:${name}`,
      label: t('xmailPim.contacts.filterGroupPrefix', { name }),
    })),
  ], [t, groupNames])

  const openCreateContact = () => {
    setEditingContact(null)
    setDrawerOpen(true)
  }

  const openEditContact = (contact: PimContact) => {
    setEditingContact(contact)
    setDrawerOpen(true)
  }

  const handleExportOne = async (contact: PimContact) => {
    try {
      const res = await exportContactVcard(contact.id)
      const slug = contact.fullName.toLowerCase().replace(/[^a-z0-9]+/g, '-').replace(/^-|-$/g, '') || 'contact'
      downloadTextFile(`${slug}.vcf`, res.vcard, 'text/vcard;charset=utf-8')
      pushToast({
        title: t('xmailPim.contacts.exportedCount', { count: formatNumber(1, locale) }),
        description: contact.fullName,
        tone: 'ok',
      })
    } catch (err) {
      pushToast({
        title: t('states.actionFailed', { action: t('xmailPim.contacts.exportOne') }),
        description: err instanceof Error ? err.message : t('states.errorDefaultBody'),
        tone: 'bad',
      })
    }
  }

  const handleExportAll = async () => {
    try {
      const res = await exportAllContactsVcard()
      downloadTextFile('contacts.vcf', res.vcard, 'text/vcard;charset=utf-8')
      pushToast({
        title: t('xmailPim.contacts.exportedCount', { count: formatNumber(res.count, locale) }),
        tone: 'ok',
      })
    } catch (err) {
      pushToast({
        title: t('states.actionFailed', { action: t('xmailPim.contacts.exportAll') }),
        description: err instanceof Error ? err.message : t('states.errorDefaultBody'),
        tone: 'bad',
      })
    }
  }

  const handleImportSubmit = async () => {
    if (importing) return
    if (!importVcardText.trim()) {
      setImportError(t('xmailPim.contacts.importRequired'))
      return
    }
    setImporting(true)
    setImportError(null)
    try {
      const res = await importContactsVcard(importVcardText)
      setImportOpen(false)
      setImportVcardText('')
      pushToast({
        title: t('xmailPim.contacts.importedCount', { count: formatNumber(res.importedCount, locale) }),
        tone: 'ok',
      })
      await loadDirectory()
    } catch (err) {
      setImportError(err instanceof Error ? err.message : t('states.errorDefaultBody'))
    } finally {
      setImporting(false)
    }
  }

  const columns = useMemo<DataTableColumn<PimContact>[]>(() => [
    {
      id: 'fullName',
      header: t('xmailPim.contacts.colName'),
      mobileRole: 'primary',
      sortValue: row => row.fullName,
      cell: row => (
        <div className="min-w-0">
          <button
            type="button"
            onClick={() => openEditContact(row)}
            className="text-start font-semibold text-text hover:text-accent hover:underline cursor-pointer"
          >
            {row.fullName}
          </button>
          {row.title && (
            <div className="text-[12px] leading-[18px] text-muted truncate">{row.title}</div>
          )}
        </div>
      ),
    },
    {
      id: 'email',
      header: t('xmailPim.contacts.colEmail'),
      mobileRole: 'secondary',
      sortValue: row => row.email,
      cell: row => (
        row.email
          ? <Bdi className="text-[13px] leading-[20px] text-text-2">{row.email}</Bdi>
          : <span className="text-muted">—</span>
      ),
    },
    {
      id: 'phone',
      header: t('xmailPim.contacts.colPhone'),
      sortValue: row => row.phone,
      cell: row => (
        row.phone
          ? <Bdi className="text-[13px] leading-[20px] text-text-2 tabular-nums">{row.phone}</Bdi>
          : <span className="text-muted">—</span>
      ),
    },
    {
      id: 'organization',
      header: t('xmailPim.contacts.colOrg'),
      sortValue: row => row.organization,
      cell: row => (
        row.organization
          ? <span className="text-[13px] leading-[20px] text-text-2">{row.organization}</span>
          : <span className="text-muted">—</span>
      ),
    },
    {
      id: 'groups',
      header: t('xmailPim.contacts.colGroups'),
      cell: row => (
        row.groups.length > 0 ? (
          <div className="flex flex-wrap gap-1">
            {row.groups.slice(0, 3).map(group => (
              <StatusBadge key={group} tone="neutral" label={group} />
            ))}
            {row.groups.length > 3 && (
              <StatusBadge tone="info" label={`+${formatNumber(row.groups.length - 3, locale)}`} />
            )}
          </div>
        ) : (
          <span className="text-[12px] leading-[18px] text-muted">—</span>
        )
      ),
    },
    {
      id: 'access',
      header: t('xmailPim.contacts.colAccess'),
      mobileRole: 'metric',
      sortValue: row => (isOwnedContact(row) ? 0 : 1),
      cell: row => (
        isOwnedContact(row)
          ? <StatusBadge tone="ok" label={t('xmailPim.pim.owner')} />
          : <StatusBadge tone="info" label={t('xmailPim.pim.shared')} />
      ),
    },
    {
      id: 'actions',
      header: t('xmailPim.contacts.colActions'),
      align: 'end',
      mobileRole: 'actions',
      cell: row => (
        <div className="inline-flex items-center justify-end gap-1">
          <ActionMenu
            label={`${t('xmailPim.contacts.colActions')}: ${row.fullName}`}
            items={[
              {
                id: 'edit',
                label: t('common.edit'),
                onSelect: () => openEditContact(row),
              },
              {
                id: 'export',
                label: t('xmailPim.contacts.exportOne'),
                icon: <Download className="size-4" />,
                onSelect: () => {
                  void handleExportOne(row)
                },
              },
              ...(isOwnedContact(row)
                ? [{
                    id: 'share',
                    label: t('xmailPim.contacts.shareAction'),
                    icon: <Share2 className="size-4" />,
                    onSelect: () => setShareContactId(row.id),
                  }, {
                    id: 'delete',
                    label: t('common.delete'),
                    icon: <Trash2 className="size-4" />,
                    destructive: true,
                    onSelect: () => setDeleteTarget(row),
                  }]
                : []),
            ]}
          />
        </div>
      ),
    },
  ], [t, locale, isOwnedContact])

  const bulkActions = useMemo<DataTableBulkAction<PimContact>[]>(() => [
    {
      id: 'bulk-export',
      label: t('xmailPim.contacts.exportSelected'),
      onAction: (selectedRows) => {
        const vcard = selectedRows.map(c => c.vcard).join('\r\n')
        downloadTextFile('contacts-selected.vcf', vcard, 'text/vcard;charset=utf-8')
        pushToast({
          title: t('xmailPim.contacts.exportedCount', { count: formatNumber(selectedRows.length, locale) }),
          tone: 'ok',
        })
      },
    },
    {
      id: 'bulk-delete',
      label: t('common.delete'),
      variant: 'danger',
      onAction: (selectedRows) => {
        const owned = selectedRows.filter(isOwnedContact)
        if (owned.length > 0) {
          setBulkDeleteRows(owned)
          return
        }
        pushToast({
          title: t('xmailPim.contacts.bulkDeleteTitle'),
          description: t('xmailPim.contacts.bulkDeleteBody', { count: formatNumber(0, locale) }),
          tone: 'warn',
        })
      },
    },
  ], [t, locale, pushToast, isOwnedContact])

  const directoryUnavailable = loading || stale || Boolean(loadError)
  const secondaryActions = useMemo(() => [
    {
      id: 'refresh',
      label: t('common.refresh'),
      icon: <RefreshCw className="size-4" />,
      onSelect: () => {
        void loadDirectory()
      },
    },
    {
      id: 'import',
      label: t('xmailPim.contacts.importVcard'),
      disabled: directoryUnavailable,
      icon: <Upload className="size-4" />,
      onSelect: () => {
        setImportVcardText('')
        setImportError(null)
        setImportOpen(true)
      },
    },
    {
      id: 'export-all',
      label: t('xmailPim.contacts.exportAll'),
      icon: <Download className="size-4" />,
      disabled: directoryUnavailable || contacts.length === 0,
      onSelect: () => {
        void handleExportAll()
      },
    },
    {
      id: 'manage-groups',
      label: t('xmailPim.contacts.manageGroups'),
      icon: <FolderPlus className="size-4" />,
      onSelect: () => {
        void navigate('/mail/settings/calendars')
      },
    },
  ], [t, loadDirectory, contacts.length, navigate, directoryUnavailable])

  const readFailure = loadError ?? groupsError
  const capabilityState = readFailure ? (readFailure.hostGated ? 'host-gated' : 'unavailable') : (page.disposition ?? 'verified')

  return (
    <div className="space-y-4">
      <PageHeader
        title={pageTitle}
        breadcrumbs={[{ label: sectionTitle }, { label: pageTitle }]}
        statusPill={!loading && <LiveReadState state={stale ? 'unavailable' : capabilityState} detail={stale ? t('states.stale') : undefined} />}
        primaryAction={{
          label: t('xmailPim.contacts.addContact'),
          icon: <Plus className="size-4" />,
          disabled: directoryUnavailable,
          onClick: openCreateContact,
        }}
        secondaryActions={secondaryActions}
      />

      {loading && contacts.length === 0 && !loadError ? (
        <TableSkeleton rows={6} columns={5} />
      ) : loadError ? (
        <Card>
          <ErrorState
            message={loadError.message}
            unknownOutcome={loadError.unknownOutcome}
            hostGated={loadError.hostGated}
            onRetry={() => {
              void loadDirectory()
            }}
          />
        </Card>
      ) : (
        <>
          {groupsError && (
            <ErrorState
              tone="warn"
              title={t('states.partialDataTitle')}
              message={groupsError.message}
              unknownOutcome={groupsError.unknownOutcome}
              hostGated={groupsError.hostGated}
              onRetry={loadDirectory}
            />
          )}
          <DataTable
            rows={filteredContacts}
            columns={columns}
            getRowId={row => row.id}
            getRowLabel={row => row.fullName}
            selectable
            bulkActions={bulkActions}
            searchable
            searchPlaceholder={t('xmailPim.contacts.searchPlaceholder')}
            searchMatcher={(row, q) =>
              row.fullName.toLowerCase().includes(q)
              || row.email.toLowerCase().includes(q)
              || row.phone.toLowerCase().includes(q)
              || row.organization.toLowerCase().includes(q)
              || row.title.toLowerCase().includes(q)
              || row.groups.some(g => g.toLowerCase().includes(q))
            }
            toolbarExtra={
              <div className="flex flex-wrap items-center gap-2 min-w-0 sm:min-w-[200px]">
                <Select
                  value={scopeFilter}
                  onValueChange={setScopeFilter}
                  ariaLabel={t('xmailPim.contacts.filterLabel')}
                  options={filterOptions}
                />
              </div>
            }
            pageSize={25}
            emptyTitle={t('xmailPim.contacts.emptyTitle')}
            emptyDescription={t('xmailPim.contacts.emptyBody')}
            emptyAction={
              <div className="flex flex-wrap items-center justify-center gap-2">
                <Button
                  variant="primary"
                  size="sm"
                  leadingIcon={<Users className="size-4" />}
                  onClick={openCreateContact}
                >
                  {t('xmailPim.contacts.addContact')}
                </Button>
                <Button
                  variant="secondary"
                  size="sm"
                  leadingIcon={<Upload className="size-4" />}
                  onClick={() => {
                    setImportVcardText('')
                    setImportError(null)
                    setImportOpen(true)
                  }}
                >
                  {t('xmailPim.contacts.importVcard')}
                </Button>
              </div>
            }
          />
        </>
      )}

      <ContactShareDialog
        open={shareContactId !== null}
        onOpenChange={(next) => { if (!next) setShareContactId(null) }}
        contact={shareContact}
        onChanged={loadDirectory}
      />

      <ContactDrawer
        open={drawerOpen}
        onOpenChange={setDrawerOpen}
        mailbox={activeMailbox}
        editingContact={editingContact}
        availableGroups={groupNames}
        groupsSnapshot={groupsSnapshot}
        onChanged={loadDirectory}
      />

      <Dialog
        open={importOpen}
        onOpenChange={(next) => {
          if (!importing) setImportOpen(next)
        }}
        title={t('xmailPim.contacts.importTitle')}
        description={t('xmailPim.contacts.importDesc')}
        footer={
          <>
            <Button variant="secondary" onClick={() => setImportOpen(false)} disabled={importing}>
              {t('common.cancel')}
            </Button>
            <Button
              variant="primary"
              loading={importing}
              disabled={importing}
              onClick={() => {
                void handleImportSubmit()
              }}
            >
              {t('xmailPim.pim.import')}
            </Button>
          </>
        }
      >
        <div className="ds-form">
          {importError && <ErrorState message={importError} />}

          <Field label={t('xmailPim.contacts.importFileLabel')}>
            {({ id }) => (
              <input
                id={id}
                type="file"
                accept=".vcf,text/vcard"
                disabled={importing}
                onChange={(e) => {
                  const file = e.target.files?.[0]
                  if (!file) return
                  void file.text().then(text => setImportVcardText(text))
                }}
                className="ds-input"
              />
            )}
          </Field>

          <Field label={t('xmailPim.contacts.importTextLabel')} required>
            {({ id }) => (
              <textarea
                id={id}
                rows={6}
                dir="ltr"
                value={importVcardText}
                onChange={(e) => setImportVcardText(e.target.value)}
                placeholder={t('xmailPim.contacts.importPlaceholder')}
                disabled={importing}
                className="ds-input font-mono min-h-[140px] py-2 resize-y"
              />
            )}
          </Field>
        </div>
      </Dialog>

      {deleteTarget && (
        <ConfirmDialog
          reversible={false}
          open={Boolean(deleteTarget)}
          onOpenChange={(next) => {
            if (!next) setDeleteTarget(null)
          }}
          title={t('xmailPim.contacts.deleteTitle')}
          description={t('xmailPim.contacts.deleteBody')}
          targetLabel={deleteTarget.fullName}
          confirmLabel={t('common.delete')}
          destructive
          onConfirm={async () => {
            await deleteContact(deleteTarget.id, deleteTarget.revision)
            pushToast({
              title: t('xmailPim.contacts.deleted'),
              description: deleteTarget.fullName,
              tone: 'ok',
            })
            setDeleteTarget(null)
            await loadDirectory()
          }}
        />
      )}

      {bulkDeleteRows && (
        <ConfirmDialog
          targetLabel={bulkDeleteRows.map(contact => contact.fullName).join(', ')}
          reversible={false}
          open={Boolean(bulkDeleteRows)}
          onOpenChange={(next) => {
            if (!next) setBulkDeleteRows(null)
          }}
          title={t('xmailPim.contacts.bulkDeleteTitle')}
          description={t('xmailPim.contacts.bulkDeleteBody', { count: formatNumber(bulkDeleteRows.length, locale) })}
          confirmLabel={t('common.delete')}
          destructive
          onConfirm={async () => {
            const run = await sendEach(bulkDeleteRows, item => deleteContact(item.id, item.revision))
            const counts = { done: formatNumber(run.done, locale), left: formatNumber(run.left.length, locale) }
            pushToast(run.left.length > 0
              ? endedEarly(run, t('states.actionFailed', { action: t('common.delete') }), t('xmailPim.contacts.bulkCounts', counts), locale)
              : { title: t('xmailPim.contacts.bulkDeleted', { count: counts.done }), tone: 'ok' })
            setBulkDeleteRows(null)
            await loadDirectory()
          }}
        />
      )}
    </div>
  )
}
