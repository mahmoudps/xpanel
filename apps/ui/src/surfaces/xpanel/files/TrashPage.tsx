import { RefreshCw, RotateCcw, Trash2 } from 'lucide-react'
import { useCallback, useMemo, useState } from 'react'
import { Link } from 'react-router'
import { Bdi, DateCell } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { ConfirmDialog } from '../../../components/ConfirmDialog.tsx'
import { DataTable, type DataTableBulkAction, type DataTableColumn, type RowAction } from '../../../components/DataTable.tsx'
import { Dialog } from '../../../components/Dialog.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { Field } from '../../../components/Field.tsx'
import { Input } from '../../../components/Input.tsx'
import { LiveReadState } from '../../../components/LiveReadState.tsx'
import { PageHeader } from '../../../components/PageHeader.tsx'
import { Select } from '../../../components/Select.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { apiPost } from '../../../lib/api-client.ts'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { useAuth } from '../../../lib/auth-context.tsx'
import { formatBytes, formatDateTime, formatNumber } from '../../../lib/formatters.ts'
import {
  FilesLoadError,
  FilesTableLoading,
  formatApiError,
  useFilePageMeta,
  type WorkspacePageProps,
} from './shared.tsx'
import { readableName } from '../../../lib/file-names.ts'
import { translate } from '../../../lib/i18n.tsx'
import './messages.ts'

export interface TrashItem {
  readonly id: string
  readonly originalPath: string
  readonly name: string
  readonly sizeBytes: number
  readonly deletedAt: string
}

const USERNAME_RE = /^[a-z][a-z0-9]{0,15}$/

export function TrashPage(props: WorkspacePageProps) {
  const { locale, t, pageTitle, capabilityState, breadcrumbs } = useFilePageMeta(props)
  const { principal } = useAuth()
  const { pushToast } = useToast()

  const username = principal?.username ?? ''
  const validUsername = USERNAME_RE.test(username)
  const filesEndpoint = `/api/accounts/${encodeURIComponent(username)}/files`

  const [busyId, setBusyId] = useState<string | null>(null)

  const [purgeTarget, setPurgeTarget] = useState<readonly TrashItem[] | null>(null)
  const [overwriteTarget, setOverwriteTarget] = useState<readonly TrashItem[] | null>(null)
  const [emptyDialogOpen, setEmptyDialogOpen] = useState(false)
  const [emptyScope, setEmptyScope] = useState<'all' | 'older'>('all')
  const [olderThanDays, setOlderThanDays] = useState('30')
  const [emptyBusy, setEmptyBusy] = useState(false)
  const [emptyError, setEmptyError] = useState<string | null>(null)

  const callFiles = useCallback(async <T,>(body: Record<string, unknown>): Promise<T> => {
    if (!validUsername) {
      throw new Error(translate(locale, 'xpanelFiles.common.accountUsernameUnavailable'))
    }
    return apiPost<T>(filesEndpoint, body)
  }, [validUsername, filesEndpoint, locale])

  const { data, loading, error: rawLoadError, reload: loadTrash } = useLiveResource(async () => {
    if (!validUsername) {
      throw new Error(translate(locale, 'xpanelFiles.trash.trashRequiresActiveHostingAccount'))
    }
    const res = await callFiles<{ items: TrashItem[] }>({ op: 'list-trash' })
    return [...res.items].sort((a, b) => b.deletedAt.localeCompare(a.deletedAt))
  }, { topics: ['state', 'job'], deps: [validUsername, filesEndpoint] })
  const items = useMemo<readonly TrashItem[]>(() => data ?? [], [data])
  const loadError = useMemo(
    () => (rawLoadError ? formatApiError(rawLoadError, locale) : null),
    [rawLoadError, locale],
  )

  const handleRestore = useCallback(async (targets: readonly TrashItem[], overwrite: boolean) => {
    if (targets.length === 0) return
    setBusyId(targets.length === 1 ? targets[0]!.id : 'bulk')
    try {
      for (const item of targets) {
        await callFiles({ op: 'restore', trashId: item.id, overwrite })
      }
      await loadTrash()
      pushToast({
        title: translate(locale, 'xpanelFiles.trash.restoredTrash'),
        description: targets.length === 1
          ? targets[0]!.originalPath
          : translate(locale, 'xpanelFiles.trash.targetscountItemsRestored', { targetsCount: formatNumber(targets.length, locale) }),
        tone: 'ok',
      })
    } catch (err) {
      const info = formatApiError(err, locale)
      pushToast({
        title: translate(locale, 'xpanelFiles.trash.restoreFailed'),
        description: info.message,
        tone: 'bad',
      })
    } finally {
      setBusyId(null)
    }
  }, [callFiles, loadTrash, pushToast, locale])

  const handleConfirmPurge = async () => {
    if (!purgeTarget || purgeTarget.length === 0) return
    for (const item of purgeTarget) {
      await callFiles({
        op: 'purge-trash',
        trashId: item.id,
        originalPath: item.originalPath,
        deletedAt: item.deletedAt,
      })
    }
    await loadTrash()
    pushToast({
      title: translate(locale, 'xpanelFiles.trash.permanentlyDeleted'),
      description: purgeTarget.length === 1
        ? readableName(purgeTarget[0]!.name)
        : translate(locale, 'xpanelFiles.trash.purgetargetcountItems', { purgeTargetCount: formatNumber(purgeTarget.length, locale) }),
      tone: 'ok',
    })
  }

  const handleEmptyTrash = async () => {
    if (emptyBusy) return
    setEmptyBusy(true)
    setEmptyError(null)
    try {
      const payload: Record<string, unknown> = { op: 'empty-trash' }
      if (emptyScope === 'older') {
        const days = Number.parseInt(olderThanDays.trim(), 10)
        if (!Number.isSafeInteger(days) || days < 0 || days > 36500) {
          throw new Error(translate(locale, 'xpanelFiles.trash.enterRetentionDaysBetween0'))
        }
        payload.olderThanDays = days
      }
      const res = await callFiles<{ removed: number }>(payload)
      setEmptyDialogOpen(false)
      await loadTrash()
      pushToast({
        title: translate(locale, 'xpanelFiles.trash.trashEmptied'),
        description: translate(locale, 'xpanelFiles.trash.removedItemSPermanentlyRemoved', { removed: formatNumber(res.removed, locale) }),
        tone: 'ok',
      })
    } catch (err) {
      setEmptyError(formatApiError(err, locale).message)
    } finally {
      setEmptyBusy(false)
    }
  }

  const columns = useMemo<DataTableColumn<TrashItem>[]>(() => [
    {
      id: 'name',
      header: translate(locale, 'xpanelFiles.trash.nameOriginalPath'),
      sortValue: row => row.originalPath,
      mobileRole: 'primary',
      cell: row => (
        <div className="min-w-0 space-y-0.5">
          <div className="font-mono text-[13px] leading-[20px] font-semibold text-text truncate">
            <Bdi>{readableName(row.name)}</Bdi>
          </div>
          <div className="font-mono text-[12px] leading-[18px] text-muted truncate">
            <Bdi>{readableName(row.originalPath)}</Bdi>
          </div>
        </div>
      ),
    },
    {
      id: 'size',
      header: translate(locale, 'xpanelFiles.common.size'),
      sortValue: row => row.sizeBytes,
      align: 'end',
      numeric: true,
      mobileRole: 'metric',
      cell: row => (
        <Bdi className="text-[13px] leading-[20px] text-text-2 tabular-nums">
          {formatBytes(row.sizeBytes, locale)}
        </Bdi>
      ),
    },
    {
      id: 'deletedAt',
      header: translate(locale, 'xpanelFiles.trash.deleted'),
      sortValue: row => row.deletedAt,
      mobileRole: 'secondary',
      cell: row => (
        <span className="text-[13px] leading-[20px] text-muted">
          <DateCell>{formatDateTime(row.deletedAt, locale)}</DateCell>
        </span>
      ),
    },
  ], [locale])

  const rowActions = useMemo<readonly RowAction<TrashItem>[]>(() => [
    {
      id: 'restore',
      action: row => (
        <Button
          variant="secondary"
          size="sm"
          leadingIcon={<RotateCcw className="size-3.5" />}
          loading={busyId === row.id}
          disabled={busyId !== null}
          onClick={() => {
            void handleRestore([row], false)
          }}
        >
          {translate(locale, 'xpanelFiles.common.restore')}
        </Button>
      ),
    },
    {
      id: 'purge',
      action: row => (
        <Button
          variant="ghost"
          size="sm"
          className="text-bad hover:bg-bad-soft"
          leadingIcon={<Trash2 className="size-3.5" />}
          disabled={busyId !== null}
          onClick={() => setPurgeTarget([row])}
        >
          {translate(locale, 'xpanelFiles.trash.purge')}
        </Button>
      ),
    },
  ], [locale, busyId, handleRestore])

  const bulkActions = useMemo<DataTableBulkAction<TrashItem>[]>(() => [
    {
      id: 'restore',
      label: translate(locale, 'xpanelFiles.common.restore'),
      onAction: rows => {
        void handleRestore(rows, false)
      },
    },
    {
      id: 'restore-overwrite',
      label: translate(locale, 'xpanelFiles.trash.restoreOverwrite'),
      onAction: rows => {
        setOverwriteTarget(rows)
      },
    },
    {
      id: 'purge',
      label: translate(locale, 'xpanelFiles.trash.deletePermanently'),
      variant: 'danger',
      onAction: rows => setPurgeTarget(rows),
    },
  ], [locale, handleRestore])

  const totalBytes = useMemo(() => items.reduce((sum, item) => sum + item.sizeBytes, 0), [items])

  return (
    <div className="space-y-4">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={<LiveReadState state={capabilityState} />}
        primaryAction={{
          label: translate(locale, 'xpanelFiles.trash.emptyTrash'),
          icon: <Trash2 className="size-4" />,
          disabled: !validUsername || items.length === 0,
          onClick: () => {
            setEmptyError(null)
            setEmptyDialogOpen(true)
          },
        }}
        secondaryActions={[
          {
            id: 'refresh',
            label: t('common.refresh'),
            icon: <RefreshCw className="size-4" />,
            onSelect: () => {
              void loadTrash()
            },
          },
        ]}
      />

      {loading ? (
        <FilesTableLoading rows={5} columns={4} />
      ) : loadError ? (
        <FilesLoadError error={loadError} onRetry={loadTrash} />
      ) : (
        <DataTable
          rows={items}
          columns={columns}
          rowActions={rowActions}
          getRowId={row => row.id}
          getRowLabel={row => readableName(row.originalPath)}
          selectable
          bulkActions={bulkActions}
          searchable
          searchPlaceholder={translate(locale, 'xpanelFiles.trash.filterTrashedItems')}
          searchMatcher={(row, q) => readableName(row.originalPath).toLowerCase().includes(q)}
          pageSize={25}
          emptyTitle={translate(locale, 'xpanelFiles.trash.trashEmpty')}
          emptyDescription={translate(locale, 'xpanelFiles.trash.filesMovedTrashFileManager')}
          emptyAction={
            <Link to="/files/manager" className="ds-btn ds-btn--secondary ds-btn--sm">
              {translate(locale, 'xpanelFiles.trash.openFileManager')}
            </Link>
          }
          toolbarExtra={
            <div className="flex items-center gap-3">
              <span className="text-[12px] leading-[18px] text-muted tabular-nums">
                <Bdi>{formatNumber(items.length, locale)}</Bdi>{' '}
                {translate(locale, 'xpanelFiles.trash.items')} · <Bdi>{formatBytes(totalBytes, locale)}</Bdi>
              </span>
              <Link to="/files/manager" className="ds-btn ds-btn--ghost ds-btn--sm">
                {translate(locale, 'xpanelFiles.trash.fileManager')}
              </Link>
            </div>
          }
        />
      )}

      <ConfirmDialog
        reversible={false}
        open={purgeTarget !== null}
        onOpenChange={(open) => {
          if (!open) setPurgeTarget(null)
        }}
        title={translate(locale, 'xpanelFiles.trash.deletePermanentlyTitle')}
        description={translate(locale, 'xpanelFiles.trash.actionPermanentlyDeletesSelectedItem')}
        targetLabel={purgeTarget?.map(item => readableName(item.originalPath)).join(', ') ?? ''}
        confirmLabel={translate(locale, 'xpanelFiles.trash.deletePermanently')}
        destructive
        onConfirm={handleConfirmPurge}
      />

      <ConfirmDialog
        reversible={false}
        open={overwriteTarget !== null}
        onOpenChange={(open) => {
          if (!open) setOverwriteTarget(null)
        }}
        title={translate(locale, 'xpanelFiles.trash.replaceCurrentFiles')}
        description={translate(locale, 'xpanelFiles.trash.fileNowOriginalPlaceReplaced')}
        targetLabel={overwriteTarget?.map(item => readableName(item.originalPath)).join(', ') ?? ''}
        confirmLabel={translate(locale, 'xpanelFiles.trash.restoreReplace')}
        destructive
        onConfirm={() => handleRestore(overwriteTarget ?? [], true)}
      />

      <Dialog
        open={emptyDialogOpen}
        onOpenChange={(open) => {
          if (!emptyBusy) setEmptyDialogOpen(open)
        }}
        title={translate(locale, 'xpanelFiles.trash.emptyTrashTitle')}
        description={translate(locale, 'xpanelFiles.trash.permanentlyRemoveTrashedFilesAction')}
        footer={
          <>
            <Button variant="secondary" onClick={() => setEmptyDialogOpen(false)} disabled={emptyBusy}>
              {t('common.cancel')}
            </Button>
            <Button
              variant="danger"
              loading={emptyBusy}
              disabled={emptyBusy}
              onClick={() => {
                void handleEmptyTrash()
              }}
            >
              {translate(locale, 'xpanelFiles.trash.emptyTrash')}
            </Button>
          </>
        }
      >
        <div className="space-y-4">
          <Field label={translate(locale, 'xpanelFiles.trash.removalScope')}>
            {({ id }) => (
              <Select
                id={id}
                value={emptyScope}
                onValueChange={val => setEmptyScope(val as 'all' | 'older')}
                options={[
                  { value: 'all', label: translate(locale, 'xpanelFiles.trash.allItemsTrash') },
                  { value: 'older', label: translate(locale, 'xpanelFiles.trash.itemsOlderNDays') },
                ]}
              />
            )}
          </Field>

          {emptyScope === 'older' && (
            <Field
              label={translate(locale, 'xpanelFiles.trash.olderDays')}
              hint={translate(locale, 'xpanelFiles.trash.integer036500')}
            >
              {({ id, describedBy }) => (
                <Input
                  id={id}
                  type="number"
                  min={0}
                  max={36500}
                  value={olderThanDays}
                  onChange={e => setOlderThanDays(e.target.value)}
                  aria-describedby={describedBy}
                  technicalLtr
                />
              )}
            </Field>
          )}

          {emptyError && <ErrorState message={emptyError} />}
        </div>
      </Dialog>
    </div>
  )
}
