import {
  Download,
  Folder,
  FolderOpen,
  FolderPlus,
  Pencil,
  RotateCw,
  Trash2,
} from 'lucide-react'
import { useMemo, useState, type FormEvent } from 'react'
import { useNavigate } from 'react-router'
import {
  ActionMenu,
  type ActionMenuItem,
  Bdi,
  Button,
  ConfirmDialog,
  DataTable,
  type DataTableColumn,
  Dialog,
  ErrorState,
  Field,
  Form,
  Input,
  PageHeader,
  Select,
  StatusBadge,
  Switch,
  TableSkeleton,
  useToast,
} from '../../../components/index.ts'
import { ApiError } from '../../../lib/api-client.ts'
import { translate, useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { mailFolderLabel } from '../../../lib/mail-folders.ts'
import {
  formatMailCount,
  formatMailTimestamp,
} from './i18n-mail.ts'
import {
  createImapFolder,
  deleteImapFolder,
  emptySpecialFolder,
  fetchImapFolders,
  isUncertainApiError,
  renameImapFolder,
  setImapFolderSubscription,
} from './mail-api.ts'
import type { MailFolderView, WorkspacePageProps } from './types.ts'
import { MailImport } from '../../MailImport.tsx'
import '../../mailbox-tools.ts'
import './messages.ts'

const TOP_LEVEL_VALUE = '__top__'
const DEPTH_PADDING_CLASS: readonly string[] = ['ps-0', 'ps-4', 'ps-8', 'ps-12']

export function FoldersPage({ surface, page }: WorkspacePageProps) {
  const { locale, t, tPage } = useI18n()
  const { pushToast } = useToast()
  const navigate = useNavigate()

  const pageTitle = tPage(surface, page.id, page.name)

  const {
    data: view,
    loading,
    stale,
    error: loadFailure,
    reload: loadFolders,
  } = useLiveResource(() => fetchImapFolders(), {
    topics: ['state', 'job', 'mail.received', 'mail.flags', 'mail.changed'],
  })
  const error = loadFailure
    ? {
        message: loadFailure.message || t('states.errorDefaultBody'),
        hostGated: loadFailure instanceof ApiError && loadFailure.hostGated,
      }
    : null
  const [mutating, setMutating] = useState(false)
  const [uncertain, setUncertain] = useState(false)

  const [createOpen, setCreateOpen] = useState(false)
  const [createName, setCreateName] = useState('')
  const [createParent, setCreateParent] = useState(TOP_LEVEL_VALUE)
  const [createError, setCreateError] = useState<string | null>(null)

  const [renameTarget, setRenameTarget] = useState<MailFolderView | null>(null)
  const [renameValue, setRenameValue] = useState('')
  const [importing, setImporting] = useState(false)
  const [renameError, setRenameError] = useState<string | null>(null)

  const [deleteTarget, setDeleteTarget] = useState<MailFolderView | null>(null)
  const [emptyTarget, setEmptyTarget] = useState<'Trash' | 'Junk' | null>(null)

  const handleCreate = async (event: FormEvent) => {
    event.preventDefault()
    if (mutating || uncertain) return
    if (stale) {
      setCreateError(t('states.stale'))
      return
    }
    const trimmed = createName.trim()
    if (!trimmed) {
      setCreateError(t('common.required'))
      return
    }
    setMutating(true)
    setCreateError(null)
    try {
      const res = await createImapFolder(
        trimmed,
        createParent === TOP_LEVEL_VALUE ? null : createParent,
      )
      await loadFolders()
      setCreateOpen(false)
      setCreateName('')
      setCreateParent(TOP_LEVEL_VALUE)
      if (res.outcome === 'unknown' || res.verificationRequired) {
        setUncertain(true)
        pushToast({ title: t('states.unknownOutcomeTitle'), description: t('states.unknownOutcomeBody'), tone: 'warn' })
      } else {
        pushToast({ title: translate(locale, 'xmailMail.folderCreated'), tone: 'ok' })
      }
    } catch (err) {
      if (isUncertainApiError(err)) setUncertain(true)
      setCreateError(err instanceof Error ? err.message : t('states.errorDefaultBody'))
    } finally {
      setMutating(false)
    }
  }

  const handleRename = async (event: FormEvent) => {
    event.preventDefault()
    if (mutating || uncertain || !renameTarget) return
    if (stale) {
      setRenameError(t('states.stale'))
      return
    }
    const trimmed = renameValue.trim()
    if (!trimmed) {
      setRenameError(t('common.required'))
      return
    }
    setMutating(true)
    setRenameError(null)
    try {
      const res = await renameImapFolder(renameTarget.folder, trimmed)
      await loadFolders()
      setRenameTarget(null)
      setRenameValue('')
      if (res.outcome === 'unknown' || res.verificationRequired) {
        setUncertain(true)
        pushToast({ title: t('states.unknownOutcomeTitle'), description: t('states.unknownOutcomeBody'), tone: 'warn' })
      } else {
        pushToast({ title: translate(locale, 'xmailMail.folderRenamed'), tone: 'ok' })
      }
    } catch (err) {
      if (isUncertainApiError(err)) setUncertain(true)
      setRenameError(err instanceof Error ? err.message : t('states.errorDefaultBody'))
    } finally {
      setMutating(false)
    }
  }

  const handleToggleSubscription = async (folder: MailFolderView, nextSubscribed: boolean) => {
    if (mutating || uncertain || stale) return
    setMutating(true)
    try {
      const res = await setImapFolderSubscription(folder.folder, nextSubscribed)
      await loadFolders()
      if (res.outcome === 'unknown' || res.verificationRequired) {
        setUncertain(true)
        pushToast({ title: t('states.unknownOutcomeTitle'), description: t('states.unknownOutcomeBody'), tone: 'warn' })
      } else {
        pushToast({ title: translate(locale, 'xmailMail.folderSubscriptionUpdated'), tone: 'ok' })
      }
    } catch (err) {
      if (isUncertainApiError(err)) setUncertain(true)
      pushToast({
        title: t('states.actionFailed', { action: t('xmailMail.folderSubscriptionStatus') }),
        description: err instanceof Error ? err.message : undefined,
        tone: isUncertainApiError(err) ? 'warn' : 'bad',
      })
    } finally {
      setMutating(false)
    }
  }

  const handleConfirmDelete = async () => {
    if (!deleteTarget) return
    if (stale || uncertain) throw new Error(t('states.stale'))
    const res = await deleteImapFolder(deleteTarget.folder, deleteTarget.messages ?? undefined)
    await loadFolders()
    if (res.outcome === 'unknown' || res.verificationRequired) {
      setUncertain(true)
      pushToast({ title: t('states.unknownOutcomeTitle'), description: t('states.unknownOutcomeBody'), tone: 'warn' })
    } else {
      pushToast({ title: translate(locale, 'xmailMail.folderDeleted'), tone: 'ok' })
    }
  }

  const handleConfirmEmpty = async () => {
    if (!emptyTarget) return
    if (stale || uncertain) throw new Error(t('states.stale'))
    const count = await emptySpecialFolder(emptyTarget)
    await loadFolders()
    pushToast({
      title: translate(locale, 'xmailMail.trashBulkSuccess', { count: formatMailCount(count, locale) }),
      tone: 'ok',
    })
  }

  const parentOptions = useMemo(() => {
    const folders = view?.folders ?? []
    return [
      { value: TOP_LEVEL_VALUE, label: translate(locale, 'xmailMail.topLevel') },
      ...folders
        .filter(item => item.delimiter !== null && !item.readOnly)
        .map(item => ({
          value: item.folder,
          label: item.system ? mailFolderLabel(item.name, locale) : item.name,
        })),
    ]
  }, [locale, view?.folders])

  const folderActions = (row: MailFolderView): ActionMenuItem[] => {
    const items: ActionMenuItem[] = []
    if (row.selectable) {
      items.push({
        id: 'open',
        label: translate(locale, 'xmailMail.folderOpenInbox'),
        icon: <FolderOpen className="size-4" />,
        onSelect: () => {
          void navigate(`/mail/inbox?folder=${encodeURIComponent(row.folder)}`)
        },
      })
    }
    if (!row.system && !row.sharedBy) {
      items.push({
        id: 'rename',
        label: translate(locale, 'xmailMail.folderRenameAction'),
        icon: <Pencil className="size-4" />,
        disabled: mutating || uncertain || stale,
        onSelect: () => {
          setRenameTarget(row)
          setRenameValue(row.leaf)
          setRenameError(null)
        },
      })
    }
    if (row.folder === 'Trash' || row.folder === 'Junk') {
      const specialFolder = row.folder
      items.push({
        id: 'empty',
        label: specialFolder === 'Trash' ? translate(locale, 'xmailMail.emptyTrash') : translate(locale, 'xmailMail.emptyJunk'),
        icon: <Trash2 className="size-4" />,
        destructive: true,
        disabled: mutating || uncertain || stale || row.messages === 0,
        onSelect: () => setEmptyTarget(specialFolder),
      })
    }
    if (!row.system && !row.sharedBy && row.children === 0) {
      items.push({
        id: 'delete',
        label: translate(locale, 'xmailMail.folderDeleteAction'),
        icon: <Trash2 className="size-4" />,
        destructive: true,
        disabled: mutating || uncertain || stale,
        onSelect: () => setDeleteTarget(row),
      })
    }
    return items
  }

  const columns = useMemo<DataTableColumn<MailFolderView>[]>(() => [
    {
      id: 'name',
      header: translate(locale, 'xmailMail.folderColName'),
      sortValue: row => row.name,
      mobileRole: 'primary',
      cell: (row) => {
        const depthIdx = Math.min(3, Math.max(0, row.depth))
        const padClass = DEPTH_PADDING_CLASS[depthIdx] ?? 'ps-0'
        const displayName = row.system ? mailFolderLabel(row.name, locale) : row.name
        return (
          <div className={`flex items-center gap-2 min-w-0 ${padClass}`}>
            <Folder className="size-4 text-muted shrink-0" aria-hidden="true" />
            <div className="min-w-0">
              <div className="font-medium text-text wrap-anywhere">{row.system ? displayName : <Bdi>{displayName}</Bdi>}</div>
              {row.folder !== row.name && (
                <div className="font-mono text-[12px] leading-[18px] text-muted wrap-anywhere">
                  <Bdi>{row.folder}</Bdi>
                </div>
              )}
            </div>
          </div>
        )
      },
    },
    {
      id: 'type',
      header: translate(locale, 'xmailMail.folderColType'),
      sortValue: row => (row.system ? 0 : 1),
      mobileRole: 'secondary',
      phone: 'under',
      cell: (row) => (
        <div className="flex flex-wrap items-center gap-1.5">
          <StatusBadge
            tone={row.system ? 'info' : 'neutral'}
            label={row.system ? translate(locale, 'xmailMail.folderSystem') : translate(locale, 'xmailMail.folderCustom')}
          />
          {row.sharedBy && <StatusBadge tone="info" label={t('mailboxTools.sharing.by', { mailbox: row.sharedBy })} />}
          {row.sharedBy && row.readOnly && <StatusBadge tone="neutral" label={t('mailboxTools.sharing.readOnly')} />}
          {!row.selectable && (
            <StatusBadge tone="warn" label={translate(locale, 'xmailMail.folderNonSelectable')} />
          )}
        </div>
      ),
    },
    {
      id: 'messages',
      header: translate(locale, 'xmailMail.folderColMessages'),
      sortValue: row => row.messages ?? -1,
      numeric: true,
      mobileRole: 'metric',
      phone: 'opposite',
      phoneLabel: true,
      cell: (row) =>
        row.messages !== null ? (
          <Bdi>{formatMailCount(row.messages, locale)}</Bdi>
        ) : (
          <span className="text-muted">{translate(locale, 'xmailMail.folderCountPending')}</span>
        ),
    },
    {
      id: 'unread',
      header: translate(locale, 'xmailMail.folderColUnread'),
      sortValue: row => row.unseen ?? -1,
      numeric: true,
      phone: 'under',
      phoneLabel: true,
      cell: (row) =>
        row.unseen !== null ? (
          <Bdi>{formatMailCount(row.unseen, locale)}</Bdi>
        ) : (
          <span className="text-muted">{translate(locale, 'xmailMail.folderCountPending')}</span>
        ),
    },
    {
      id: 'subscribed',
      header: translate(locale, 'xmailMail.folderColSubscribed'),
      phone: 'under',
      cell: (row) =>
        row.subscribed === null ? (
          <span className="text-muted">{t('common.unavailable')}</span>
        ) : (
          <Switch
            className="w-fit"
            checked={row.subscribed}
            disabled={mutating || uncertain || stale}
            label={row.subscribed ? translate(locale, 'xmailMail.folderShown') : translate(locale, 'xmailMail.folderHidden')}
            onCheckedChange={(checked) => void handleToggleSubscription(row, checked)}
          />
        ),
    },
    // eslint-disable-next-line react-hooks/exhaustive-deps
  ], [locale, mutating, stale, t, uncertain])

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={[{ label: pageTitle }]}
        statusPill={
          view?.mailbox ? (
            <StatusBadge tone={uncertain || stale ? 'warn' : 'neutral'} label={view.mailbox} />
          ) : undefined
        }
        primaryAction={{
          label: translate(locale, 'xmailMail.createFolder'),
          icon: <FolderPlus className="size-4" />,
          disabled: loading || mutating || uncertain || stale || Boolean(error),
          onClick: () => {
            setCreateError(null)
            setCreateOpen(true)
          },
        }}
        secondaryActions={[
          {
            id: 'refresh',
            label: translate(locale, 'xmailMail.refresh'),
            icon: <RotateCw className="size-4" />,
            onSelect: () => {
              setUncertain(false)
              void loadFolders()
            },
          },
          {
            id: 'import-mail',
            label: t('mailboxTools.mailImport.title'),
            icon: <Download className="size-4" />,
            disabled: !view?.mailbox,
            onSelect: () => setImporting(true),
          },
          {
            id: 'empty-trash',
            label: translate(locale, 'xmailMail.emptyTrash'),
            icon: <Trash2 className="size-4" />,
            destructive: true,
            disabled: loading || mutating || uncertain || stale || Boolean(error),
            onSelect: () => setEmptyTarget('Trash'),
          },
          {
            id: 'empty-junk',
            label: translate(locale, 'xmailMail.emptyJunk'),
            icon: <Trash2 className="size-4" />,
            destructive: true,
            disabled: loading || mutating || uncertain || stale || Boolean(error),
            onSelect: () => setEmptyTarget('Junk'),
          },
        ]}
      />

      {importing && view?.mailbox && (
        <MailImport mailbox={view.mailbox} onClose={() => {
          setImporting(false)
          void loadFolders()
        }} />
      )}
      {stale && <ErrorState tone="warn" message={t('states.stale')} onRetry={loadFolders} />}
      {uncertain && (
        <ErrorState
          tone="warn"
          title={t('states.unknownOutcomeTitle')}
          message={t('states.unknownOutcomeBody')}
          onRetry={() => {
            setUncertain(false)
            void loadFolders()
          }}
        />
      )}

      {loading ? (
        <TableSkeleton rows={6} columns={5} />
      ) : error ? (
        <ErrorState
          hostGated={error.hostGated}
          message={error.message}
          onRetry={loadFolders}
        />
      ) : (
        <DataTable
          rows={view?.folders ?? []}
          columns={columns}
          rowActions={[{ id: 'menu', action: row => <ActionMenu items={folderActions(row)} align="end" /> }]}
          getRowId={row => row.folder}
          getRowLabel={row => row.name}
          searchable
          toolbarExtra={
            view ? (
              <div className="flex flex-wrap items-center gap-3 text-[12px] leading-[18px] text-muted tabular-nums">
                <span>
                  {translate(locale, 'xmailMail.folderTotalCount')}:{' '}
                  <Bdi>{formatMailCount(view.folders.length, locale)}</Bdi>
                </span>
                <span>
                  {translate(locale, 'xmailMail.folderObservedAt')}:{' '}
                  <span data-ds-ts="true">
                    <Bdi>{formatMailTimestamp(view.observedAt, locale)}</Bdi>
                  </span>
                </span>
              </div>
            ) : undefined
          }
        />
      )}

      {/* Create Folder Dialog */}
      <Dialog
        open={createOpen}
        onOpenChange={(open) => {
          if (!mutating) setCreateOpen(open)
        }}
        title={translate(locale, 'xmailMail.createFolder')}
        description={translate(locale, 'xmailMail.createFolderDesc')}
        footer={
          <>
            <Button variant="secondary" disabled={mutating} onClick={() => setCreateOpen(false)}>
              {t('common.cancel')}
            </Button>
            <Button
              type="submit"
              form="xmail-create-folder-form"
              variant="primary"
              loading={mutating}
              disabled={mutating || !createName.trim()}
            >
              {translate(locale, 'xmailMail.createFolder')}
            </Button>
          </>
        }
      >
        <Form id="xmail-create-folder-form" onSubmit={(e) => void handleCreate(e)} className="ds-form">
          {createError && <ErrorState message={createError} />}
          <Field
            label={translate(locale, 'xmailMail.folderName')}
            required
            hint={translate(locale, 'xmailMail.folderNameHint')}
          >
            {({ id, describedBy, invalid }) => (
              <Input
                id={id}
                aria-describedby={describedBy}
                aria-invalid={invalid || undefined}
                dir={createName ? 'auto' : undefined}
                maxLength={64}
                value={createName}
                onChange={(e) => setCreateName(e.target.value)}
                disabled={mutating}
                autoFocus
              />
            )}
          </Field>
          <Field label={translate(locale, 'xmailMail.parentFolder')}>
            {({ id, describedBy }) => (
              <Select
                id={id}
                ariaDescribedBy={describedBy}
                value={createParent}
                onValueChange={setCreateParent}
                options={parentOptions}
                disabled={mutating}
              />
            )}
          </Field>
        </Form>
      </Dialog>

      {/* Rename Folder Dialog */}
      <Dialog
        open={renameTarget !== null}
        onOpenChange={(open) => {
          if (!mutating && !open) setRenameTarget(null)
        }}
        title={translate(locale, 'xmailMail.renameFolder')}
        description={renameTarget?.name}
        footer={
          <>
            <Button variant="secondary" disabled={mutating} onClick={() => setRenameTarget(null)}>
              {t('common.cancel')}
            </Button>
            <Button
              type="submit"
              form="xmail-rename-folder-form"
              variant="primary"
              loading={mutating}
              disabled={mutating || !renameValue.trim()}
            >
              {t('common.save')}
            </Button>
          </>
        }
      >
        <Form id="xmail-rename-folder-form" onSubmit={(e) => void handleRename(e)} className="ds-form">
          {renameError && <ErrorState message={renameError} />}
          <Field
            label={translate(locale, 'xmailMail.newFolderName')}
            required
            hint={translate(locale, 'xmailMail.folderNameHint')}
          >
            {({ id, describedBy, invalid }) => (
              <Input
                id={id}
                aria-describedby={describedBy}
                aria-invalid={invalid || undefined}
                dir={renameValue ? 'auto' : undefined}
                maxLength={64}
                value={renameValue}
                onChange={(e) => setRenameValue(e.target.value)}
                disabled={mutating}
                autoFocus
              />
            )}
          </Field>
        </Form>
      </Dialog>

      {/* Delete Folder ConfirmDialog */}
      <ConfirmDialog
        reversible={false}
        open={deleteTarget !== null}
        onOpenChange={(open) => {
          if (!open) setDeleteTarget(null)
        }}
        title={translate(locale, 'xmailMail.deleteFolder')}
        description={
          deleteTarget && deleteTarget.messages !== null && deleteTarget.messages > 0
            ? translate(locale, 'xmailMail.deleteNonEmptyHint', {
                count: formatMailCount(deleteTarget.messages, locale),
              })
            : translate(locale, 'xmailMail.deleteFolderConfirmBody')
        }
        targetLabel={deleteTarget?.folder ?? ''}
        confirmLabel={translate(locale, 'xmailMail.folderDeleteAction')}
        destructive
        onConfirm={handleConfirmDelete}
      />

      {/* Empty Trash / Junk ConfirmDialog */}
      <ConfirmDialog
        reversible={false}
        open={emptyTarget !== null}
        onOpenChange={(open) => {
          if (!open) setEmptyTarget(null)
        }}
        title={translate(locale, 'xmailMail.emptyFolderConfirmTitle', {
          folder: emptyTarget ? mailFolderLabel(emptyTarget, locale) : '',
        })}
        description={translate(locale, 'xmailMail.emptyFolderConfirmBody', {
          folder: emptyTarget ? mailFolderLabel(emptyTarget, locale) : '',
        })}
        targetLabel={emptyTarget ?? ''}
        confirmLabel={emptyTarget === 'Trash' ? translate(locale, 'xmailMail.emptyTrash') : translate(locale, 'xmailMail.emptyJunk')}
        destructive
        onConfirm={handleConfirmEmpty}
      />
    </div>
  )
}
