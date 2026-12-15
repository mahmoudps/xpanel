import { RefreshCw, RotateCcw, Trash2 } from 'lucide-react'
import { useCallback, useEffect, useMemo, useState } from 'react'
import { Link } from 'react-router'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { ConfirmDialog } from '../../../components/ConfirmDialog.tsx'
import { DataTable, type DataTableBulkAction, type DataTableColumn } from '../../../components/DataTable.tsx'
import { Dialog } from '../../../components/Dialog.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { Field } from '../../../components/Field.tsx'
import { Input } from '../../../components/Input.tsx'
import { LiveReadState } from '../../../components/LiveReadState.tsx'
import { PageHeader } from '../../../components/PageHeader.tsx'
import { Select } from '../../../components/Select.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { apiPost } from '../../../lib/api-client.ts'
import { useAuth } from '../../../lib/auth-context.tsx'
import { formatBytes, formatDateTime, formatNumber } from '../../../lib/formatters.ts'
import {
  bi,
  FilesLoadError,
  FilesTableLoading,
  formatApiError,
  useFilePageMeta,
  type WorkspacePageProps,
} from './shared.tsx'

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

  const [items, setItems] = useState<readonly TrashItem[]>([])
  const [loading, setLoading] = useState(true)
  const [loadError, setLoadError] = useState<{ message: string; unknownOutcome: boolean } | null>(null)
  const [busyId, setBusyId] = useState<string | null>(null)

  const [purgeTarget, setPurgeTarget] = useState<readonly TrashItem[] | null>(null)
  const [emptyDialogOpen, setEmptyDialogOpen] = useState(false)
  const [emptyScope, setEmptyScope] = useState<'all' | 'older'>('all')
  const [olderThanDays, setOlderThanDays] = useState('30')
  const [emptyConfirmText, setEmptyConfirmText] = useState('')
  const [emptyBusy, setEmptyBusy] = useState(false)
  const [emptyError, setEmptyError] = useState<string | null>(null)

  const callFiles = useCallback(async <T,>(body: Record<string, unknown>): Promise<T> => {
    if (!validUsername) {
      throw new Error(bi(locale, 'Account username is unavailable.', 'اسم مستخدم الحساب غير متاح.'))
    }
    return apiPost<T>(filesEndpoint, body)
  }, [validUsername, filesEndpoint, locale])

  const loadTrash = useCallback(async () => {
    if (!validUsername) {
      setLoading(false)
      setLoadError({
        message: bi(locale, 'Trash requires an active hosting account context.', 'تتطلب سلة المحذوفات سياق حساب استضافة نشط.'),
        unknownOutcome: false,
      })
      return
    }
    setLoading(true)
    setLoadError(null)
    try {
      const res = await callFiles<{ items: TrashItem[] }>({ op: 'list-trash' })
      const sorted = [...res.items].sort((a, b) => b.deletedAt.localeCompare(a.deletedAt))
      setItems(sorted)
    } catch (err) {
      setLoadError(formatApiError(err, locale))
    } finally {
      setLoading(false)
    }
  }, [validUsername, callFiles, locale])

  useEffect(() => {
    void loadTrash()
  }, [loadTrash])

  const handleRestore = useCallback(async (targets: readonly TrashItem[], overwrite: boolean) => {
    if (targets.length === 0) return
    setBusyId(targets.length === 1 ? targets[0]!.id : 'bulk')
    try {
      for (const item of targets) {
        await callFiles({ op: 'restore', trashId: item.id, overwrite })
      }
      await loadTrash()
      pushToast({
        title: bi(locale, 'Restored from Trash', 'تمت الاستعادة من السلة'),
        description: targets.length === 1
          ? targets[0]!.originalPath
          : bi(locale, `${formatNumber(targets.length, locale)} items restored`, `تمت استعادة ${formatNumber(targets.length, locale)} عناصر`),
        tone: 'ok',
      })
    } catch (err) {
      const info = formatApiError(err, locale)
      pushToast({
        title: bi(locale, 'Restore failed', 'فشلت الاستعادة'),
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
      title: bi(locale, 'Permanently deleted', 'تم الحذف النهائي'),
      description: purgeTarget.length === 1
        ? purgeTarget[0]!.name
        : bi(locale, `${formatNumber(purgeTarget.length, locale)} items`, `${formatNumber(purgeTarget.length, locale)} عناصر`),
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
          throw new Error(bi(locale, 'Enter retention days between 0 and 36500.', 'أدخل عدد الأيام بين 0 و 36500.'))
        }
        payload.olderThanDays = days
      }
      const res = await callFiles<{ removed: number }>(payload)
      setEmptyDialogOpen(false)
      setEmptyConfirmText('')
      await loadTrash()
      pushToast({
        title: bi(locale, 'Trash emptied', 'تم إفراغ سلة المحذوفات'),
        description: bi(
          locale,
          `${formatNumber(res.removed, locale)} item(s) permanently removed`,
          `تم حذف ${formatNumber(res.removed, locale)} عنصر نهائياً`,
        ),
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
      header: bi(locale, 'Name & original path', 'الاسم والمسار الأصلي'),
      sortValue: row => row.originalPath,
      mobileRole: 'primary',
      cell: row => (
        <div className="min-w-0 space-y-0.5">
          <div className="font-mono text-[13px] leading-[20px] font-semibold text-text truncate">
            <Bdi>{row.name}</Bdi>
          </div>
          <div className="font-mono text-[12px] leading-[18px] text-muted truncate">
            <Bdi>{row.originalPath}</Bdi>
          </div>
        </div>
      ),
    },
    {
      id: 'size',
      header: bi(locale, 'Size', 'الحجم'),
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
      header: bi(locale, 'Deleted', 'تاريخ الحذف'),
      sortValue: row => row.deletedAt,
      mobileRole: 'secondary',
      cell: row => (
        <Bdi className="text-[13px] leading-[20px] text-muted tabular-nums" data-ds-ts="true">
          {formatDateTime(row.deletedAt, locale)}
        </Bdi>
      ),
    },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: row => (
        <div className="inline-flex items-center justify-end gap-2">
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
            {bi(locale, 'Restore', 'استعادة')}
          </Button>
          <Button
            variant="ghost"
            size="sm"
            className="text-bad hover:bg-bad-soft"
            leadingIcon={<Trash2 className="size-3.5" />}
            disabled={busyId !== null}
            onClick={() => setPurgeTarget([row])}
          >
            {bi(locale, 'Purge', 'حذف نهائي')}
          </Button>
        </div>
      ),
    },
  ], [locale, t, busyId, handleRestore])

  const bulkActions = useMemo<DataTableBulkAction<TrashItem>[]>(() => [
    {
      id: 'restore',
      label: bi(locale, 'Restore', 'استعادة'),
      onAction: rows => {
        void handleRestore(rows, false)
      },
    },
    {
      id: 'restore-overwrite',
      label: bi(locale, 'Restore (overwrite)', 'استعادة مع الاستبدال'),
      onAction: rows => {
        void handleRestore(rows, true)
      },
    },
    {
      id: 'purge',
      label: bi(locale, 'Delete permanently', 'حذف نهائي'),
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
          label: bi(locale, 'Empty trash', 'إفراغ السلة'),
          icon: <Trash2 className="size-4" />,
          disabled: !validUsername || items.length === 0,
          onClick: () => {
            setEmptyError(null)
            setEmptyConfirmText('')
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
        <FilesLoadError error={loadError} onRetry={() => { void loadTrash() }} />
      ) : (
        <DataTable
          rows={items}
          columns={columns}
          getRowId={row => row.id}
          getRowLabel={row => row.originalPath}
          selectable
          bulkActions={bulkActions}
          searchable
          searchPlaceholder={bi(locale, 'Filter trashed items...', 'تصفية العناصر المحذوفة...')}
          searchMatcher={(row, q) => row.originalPath.toLowerCase().includes(q) || row.name.toLowerCase().includes(q)}
          pageSize={25}
          emptyTitle={bi(locale, 'Trash is empty', 'سلة المحذوفات فارغة')}
          emptyDescription={bi(
            locale,
            'Files moved to Trash from File Manager appear here until restored or permanently deleted.',
            'تظهر الملفات المنقولة إلى السلة من مدير الملفات هنا حتى يتم استعادتها أو حذفها نهائياً.',
          )}
          emptyAction={
            <Link to="/files/manager" className="ds-btn ds-btn--secondary ds-btn--sm">
              {bi(locale, 'Open File manager', 'فتح مدير الملفات')}
            </Link>
          }
          toolbarExtra={
            <div className="flex items-center gap-3">
              <span className="text-[12px] leading-[18px] text-muted tabular-nums">
                <Bdi>{formatNumber(items.length, locale)}</Bdi>{' '}
                {bi(locale, 'items', 'عنصر')} · <Bdi>{formatBytes(totalBytes, locale)}</Bdi>
              </span>
              <Link to="/files/manager" className="ds-btn ds-btn--ghost ds-btn--sm">
                {bi(locale, 'File manager', 'مدير الملفات')}
              </Link>
            </div>
          }
        />
      )}

      <ConfirmDialog
        open={purgeTarget !== null}
        onOpenChange={(open) => {
          if (!open) setPurgeTarget(null)
        }}
        title={bi(locale, 'Delete permanently?', 'حذف نهائي؟')}
        description={bi(
          locale,
          'This action permanently deletes the selected item(s) from Trash and cannot be undone.',
          'يحذف هذا الإجراء العناصر المحددة نهائياً من السلة ولا يمكن التراجع عنه.',
        )}
        targetLabel={purgeTarget?.length === 1 ? purgeTarget[0]!.originalPath : undefined}
        requireTypedTarget={purgeTarget?.length === 1}
        confirmLabel={bi(locale, 'Delete permanently', 'حذف نهائي')}
        destructive
        onConfirm={handleConfirmPurge}
      />

      <Dialog
        open={emptyDialogOpen}
        onOpenChange={(open) => {
          if (!emptyBusy) setEmptyDialogOpen(open)
        }}
        title={bi(locale, 'Empty Trash', 'إفراغ سلة المحذوفات')}
        description={bi(
          locale,
          'Permanently remove trashed files. This action cannot be undone.',
          'إزالة الملفات المحذوفة نهائياً. لا يمكن التراجع عن هذا الإجراء.',
        )}
        footer={
          <>
            <Button variant="secondary" onClick={() => setEmptyDialogOpen(false)} disabled={emptyBusy}>
              {t('common.cancel')}
            </Button>
            <Button
              variant="danger"
              loading={emptyBusy}
              disabled={emptyBusy || emptyConfirmText.trim() !== 'EMPTY'}
              onClick={() => {
                void handleEmptyTrash()
              }}
            >
              {bi(locale, 'Empty trash', 'إفراغ السلة')}
            </Button>
          </>
        }
      >
        <div className="space-y-4">
          <Field label={bi(locale, 'Removal scope', 'نطاق الإزالة')}>
            {({ id }) => (
              <Select
                id={id}
                value={emptyScope}
                onValueChange={val => setEmptyScope(val as 'all' | 'older')}
                options={[
                  { value: 'all', label: bi(locale, 'All items in Trash', 'جميع العناصر في السلة') },
                  { value: 'older', label: bi(locale, 'Items older than N days', 'العناصر الأقدم من عدد أيام محدد') },
                ]}
              />
            )}
          </Field>

          {emptyScope === 'older' && (
            <Field
              label={bi(locale, 'Older than (days)', 'أقدم من (أيام)')}
              hint={bi(locale, 'Integer from 0 to 36500.', 'عدد صحيح من 0 إلى 36500.')}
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

          <Field
            label={bi(locale, 'Type EMPTY to confirm', 'اكتب EMPTY للتأكيد')}
            required
          >
            {({ id }) => (
              <Input
                id={id}
                value={emptyConfirmText}
                onChange={e => setEmptyConfirmText(e.target.value)}
                placeholder="EMPTY"
                technicalLtr
              />
            )}
          </Field>

          {emptyError && <ErrorState message={emptyError} />}
        </div>
      </Dialog>
    </div>
  )
}
