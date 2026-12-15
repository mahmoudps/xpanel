import { Eraser, RefreshCw, Trash2 } from 'lucide-react'
import { useCallback, useEffect, useMemo, useState, type FormEvent } from 'react'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { Card, CardBody } from '../../../components/Card.tsx'
import { DataTable, type DataTableColumn } from '../../../components/DataTable.tsx'
import { Dialog } from '../../../components/Dialog.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { Field } from '../../../components/Field.tsx'
import { Input } from '../../../components/Input.tsx'
import { PageHeader } from '../../../components/PageHeader.tsx'
import { Select } from '../../../components/Select.tsx'
import { StatStrip, type StatItem } from '../../../components/StatStrip.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { Switch } from '../../../components/Switch.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { apiGet, apiPost } from '../../../lib/api-client.ts'
import { formatBytes, formatNumber, formatPercent } from '../../../lib/formatters.ts'
import {
  bi,
  formatApiError,
  SettingsLoadError,
  SettingsTableLoading,
  useXmailPageMeta,
  type WorkspacePageProps,
} from './shared.tsx'

type FolderSize =
  | { readonly state: 'measured'; readonly bytes: number; readonly method: 'status-size' | 'message-sizes' }
  | { readonly state: 'not-measured'; readonly reason: 'too-many-messages' | 'changed' | 'unavailable' }

interface MailboxUsageFolder {
  readonly folder: string
  readonly name: string
  readonly specialUse: string | null
  readonly messages: number | null
  readonly unseen: number | null
  readonly size: FolderSize
}

type MailboxQuota =
  | {
      readonly state: 'read'
      readonly root: string
      readonly usedBytes: number
      readonly limitBytes: number | null
      readonly messages: { readonly used: number; readonly limit: number | null } | null
    }
  | { readonly state: 'no-storage-limit' | 'not-advertised' | 'unavailable' }

interface MailboxUsageView {
  readonly mailbox: string
  readonly observedAt: string
  readonly quota: MailboxQuota
  readonly folders: readonly MailboxUsageFolder[]
  readonly omittedFolders: number
  readonly trash: string | null
  readonly limits: { readonly measureMessages: number; readonly actionMessages: number }
}

interface CleanupPreviewView {
  readonly folder: string
  readonly name: string
  readonly uidValidity: number
  readonly matched: number
  readonly matchedBytes: number
  readonly batch: { readonly uids: readonly number[]; readonly count: number; readonly bytes: number }
  readonly actionLimit: number
  readonly trash: string | null
  readonly isTrash: boolean
}

interface CleanupResultView {
  readonly operation: 'move-to-trash' | 'delete-permanently'
  readonly folder: string
  readonly requested: number
  readonly completed: number
  readonly outcome: 'confirmed' | 'partial' | 'unknown'
  readonly verificationRequired?: true
}

export function DiskUsagePage(props: WorkspacePageProps) {
  const { locale, t, pageTitle, breadcrumbs } = useXmailPageMeta(props)
  const { pushToast } = useToast()

  const [loading, setLoading] = useState(true)
  const [loadError, setLoadError] = useState<{ message: string; unknownOutcome: boolean } | null>(null)
  const [view, setView] = useState<MailboxUsageView | null>(null)

  const [cleanupOpen, setCleanupOpen] = useState(false)
  const [selectedFolder, setSelectedFolder] = useState('')
  const [olderThanDays, setOlderThanDays] = useState('365')
  const [largerThanMb, setLargerThanMb] = useState('')
  const [seenOnly, setSeenOnly] = useState(true)
  const [previewing, setPreviewing] = useState(false)
  const [executing, setExecuting] = useState(false)
  const [cleanupError, setCleanupError] = useState<{ message: string; unknownOutcome: boolean } | null>(null)
  const [preview, setPreview] = useState<CleanupPreviewView | null>(null)
  const [purgeConfirmText, setPurgeConfirmText] = useState('')

  const loadUsage = useCallback(async () => {
    setLoading(true)
    setLoadError(null)
    try {
      const res = await apiGet<MailboxUsageView>('/api/webmail/disk-usage')
      setView(res)
      if (!selectedFolder && res.folders.length > 0) {
        setSelectedFolder(res.folders[0]?.folder ?? '')
      }
    } catch (err) {
      setLoadError(formatApiError(err, locale))
    } finally {
      setLoading(false)
    }
  }, [locale, selectedFolder])

  useEffect(() => {
    void loadUsage()
  }, [loadUsage])

  const openCleanupFor = (folderName: string) => {
    setSelectedFolder(folderName)
    setPreview(null)
    setCleanupError(null)
    setPurgeConfirmText('')
    setCleanupOpen(true)
  }

  const buildCriteria = () => {
    const criteria: { olderThanDays?: number; largerThanMb?: number; seen?: true } = {}
    if (olderThanDays.trim()) {
      const d = Number(olderThanDays.trim())
      if (!Number.isSafeInteger(d) || d < 1 || d > 36500) {
        throw new Error(bi(locale, 'Age must be between 1 and 36500 days.', 'يجب أن يكون العمر بين 1 و 36500 يومًا.'))
      }
      criteria.olderThanDays = d
    }
    if (largerThanMb.trim()) {
      const m = Number(largerThanMb.trim())
      if (!Number.isSafeInteger(m) || m < 1 || m > 10240) {
        throw new Error(bi(locale, 'Minimum size must be between 1 and 10240 MB.', 'يجب أن يكون الحجم الأدنى بين 1 و 10240 ميجابايت.'))
      }
      criteria.largerThanMb = m
    }
    if (seenOnly) {
      criteria.seen = true
    }
    if (Object.keys(criteria).length === 0) {
      throw new Error(bi(locale, 'Choose at least one cleanup criterion.', 'اختر معيار تنظيف واحدًا على الأقل.'))
    }
    return criteria
  }

  const handlePreview = async (e: FormEvent) => {
    e.preventDefault()
    if (previewing || executing || !selectedFolder) return
    setCleanupError(null)
    setPreview(null)
    setPurgeConfirmText('')

    let criteria: ReturnType<typeof buildCriteria>
    try {
      criteria = buildCriteria()
    } catch (err) {
      setCleanupError(formatApiError(err, locale))
      return
    }

    const params = new URLSearchParams({ folder: selectedFolder })
    if (criteria.olderThanDays !== undefined) params.set('olderThanDays', String(criteria.olderThanDays))
    if (criteria.largerThanMb !== undefined) params.set('largerThanMb', String(criteria.largerThanMb))
    if (criteria.seen) params.set('seen', 'true')

    setPreviewing(true)
    try {
      const res = await apiGet<CleanupPreviewView>(`/api/webmail/disk-usage/preview?${params.toString()}`)
      setPreview(res)
    } catch (err) {
      setCleanupError(formatApiError(err, locale))
    } finally {
      setPreviewing(false)
    }
  }

  const handleExecuteCleanup = async () => {
    if (!preview || executing || preview.batch.uids.length === 0) return
    setCleanupError(null)
    let criteria: ReturnType<typeof buildCriteria>
    try {
      criteria = buildCriteria()
    } catch (err) {
      setCleanupError(formatApiError(err, locale))
      return
    }

    setExecuting(true)
    try {
      const endpoint = preview.isTrash ? '/api/webmail/disk-usage/purge' : '/api/webmail/disk-usage/cleanup'
      const body = preview.isTrash
        ? {
            folder: preview.folder,
            uidValidity: preview.uidValidity,
            criteria,
            uids: preview.batch.uids,
            confirm: { folder: preview.folder, count: preview.batch.count },
          }
        : {
            folder: preview.folder,
            uidValidity: preview.uidValidity,
            criteria,
            uids: preview.batch.uids,
          }
      const res = await apiPost<CleanupResultView>(endpoint, body)
      if (res.outcome !== 'confirmed') {
        setCleanupError({
          message: bi(
            locale,
            `Completed ${res.completed} of ${res.requested} messages (${res.outcome}). Reloading usage to verify.`,
            `تم تنفيذ ${res.completed} من أصل ${res.requested} رسالة (${res.outcome}). جارٍ إعادة التحميل للتحقق.`,
          ),
          unknownOutcome: true,
        })
      } else {
        pushToast({
          title: preview.isTrash
            ? bi(locale, 'Messages permanently deleted', 'تم حذف الرسائل نهائيًا')
            : bi(locale, 'Messages moved to Trash', 'تم نقل الرسائل إلى المهملات'),
          tone: 'ok',
        })
        setCleanupOpen(false)
      }
      await loadUsage()
    } catch (err) {
      setCleanupError(formatApiError(err, locale))
    } finally {
      setExecuting(false)
    }
  }

  const totalMeasuredBytes = useMemo(() => {
    if (!view) return 0
    return view.folders.reduce((sum, f) => sum + (f.size.state === 'measured' ? f.size.bytes : 0), 0)
  }, [view])

  const stats = useMemo<StatItem[]>(() => {
    if (!view) return []
    const quota = view.quota
    const usedVal = quota.state === 'read' ? formatBytes(quota.usedBytes, locale) : formatBytes(totalMeasuredBytes, locale)
    const limitVal = quota.state === 'read'
      ? (quota.limitBytes !== null ? formatBytes(quota.limitBytes, locale) : bi(locale, 'Unlimited', 'غير محدود'))
      : quota.state === 'no-storage-limit'
        ? bi(locale, 'Unlimited', 'غير محدود')
        : t('common.unavailable')
    const pct = quota.state === 'read' && quota.limitBytes ? Math.min(100, (quota.usedBytes / quota.limitBytes) * 100) : null

    return [
      {
        id: 'quota-used',
        label: bi(locale, 'Storage used', 'المساحة المستخدمة'),
        value: usedVal,
        badge: pct !== null
          ? { tone: pct >= 90 ? 'bad' : pct >= 75 ? 'warn' : 'ok', label: formatPercent(pct, locale) }
          : undefined,
      },
      {
        id: 'quota-limit',
        label: bi(locale, 'Quota limit', 'حد المساحة'),
        value: limitVal,
      },
      {
        id: 'measured-total',
        label: bi(locale, 'Measured folders', 'المجلدات المقاسة'),
        value: formatBytes(totalMeasuredBytes, locale),
      },
      {
        id: 'folder-count',
        label: bi(locale, 'Folders', 'المجلدات'),
        value: formatNumber(view.folders.length, locale),
      },
    ]
  }, [view, locale, totalMeasuredBytes, t])

  const columns = useMemo<DataTableColumn<MailboxUsageFolder>[]>(() => [
    {
      id: 'folder',
      header: bi(locale, 'Folder', 'المجلد'),
      mobileRole: 'primary',
      sortValue: row => row.name,
      cell: row => (
        <div className="flex flex-wrap items-center gap-2">
          <Bdi className="font-medium text-text">{row.name}</Bdi>
          {row.specialUse && <StatusBadge tone="neutral" label={row.specialUse} />}
        </div>
      ),
    },
    {
      id: 'messages',
      header: bi(locale, 'Messages', 'الرسائل'),
      numeric: true,
      sortValue: row => row.messages ?? -1,
      cell: row => (
        <span className="tabular-nums text-text">
          {row.messages !== null ? formatNumber(row.messages, locale) : '—'}
        </span>
      ),
    },
    {
      id: 'unseen',
      header: bi(locale, 'Unread', 'غير مقروءة'),
      numeric: true,
      sortValue: row => row.unseen ?? -1,
      cell: row => (
        <span className="tabular-nums text-text-2">
          {row.unseen !== null ? formatNumber(row.unseen, locale) : '—'}
        </span>
      ),
    },
    {
      id: 'size',
      header: bi(locale, 'Size', 'الحجم'),
      numeric: true,
      mobileRole: 'metric',
      sortValue: row => (row.size.state === 'measured' ? row.size.bytes : -1),
      cell: row =>
        row.size.state === 'measured' ? (
          <span className="tabular-nums font-medium text-text">{formatBytes(row.size.bytes, locale)}</span>
        ) : (
          <StatusBadge
            tone="warn"
            label={
              row.size.reason === 'too-many-messages'
                ? bi(locale, 'Too many messages', 'رسائل كثيرة جدًا')
                : row.size.reason === 'changed'
                  ? bi(locale, 'Folder changed', 'تغير المجلد')
                  : t('common.unavailable')
            }
          />
        ),
    },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: row => (
        <Button
          variant="secondary"
          size="sm"
          leadingIcon={row.folder === view?.trash ? <Trash2 className="size-3.5" /> : <Eraser className="size-3.5" />}
          onClick={() => openCleanupFor(row.folder)}
        >
          {row.folder === view?.trash ? bi(locale, 'Purge', 'إفراغ') : bi(locale, 'Clean up', 'تنظيف')}
        </Button>
      ),
    },
  ], [locale, t, view?.trash])

  const purgeNeedsConfirm = Boolean(preview?.isTrash)
  const purgeConfirmed = !purgeNeedsConfirm || purgeConfirmText.trim() === preview?.folder

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        primaryAction={{
          label: bi(locale, 'Clean up', 'تنظيف'),
          icon: <Eraser className="size-4" />,
          disabled: loading || Boolean(loadError) || !view?.folders.length,
          onClick: () => openCleanupFor(view?.folders[0]?.folder ?? 'INBOX'),
        }}
        secondaryActions={[
          {
            id: 'refresh-usage',
            label: t('common.refresh'),
            icon: <RefreshCw className="size-4" />,
            onSelect: () => {
              void loadUsage()
            },
          },
        ]}
      />

      {loading ? (
        <SettingsTableLoading rows={5} columns={5} />
      ) : loadError ? (
        <SettingsLoadError error={loadError} onRetry={() => { void loadUsage() }} />
      ) : view ? (
        <div className="space-y-6">
          <StatStrip items={stats} />
          <DataTable
            rows={view.folders}
            columns={columns}
            getRowId={row => row.folder}
            getRowLabel={row => row.name}
            searchable
            searchMatcher={(row, q) => row.name.toLowerCase().includes(q) || row.folder.toLowerCase().includes(q)}
            emptyTitle={bi(locale, 'No folders found', 'لم يُعثر على مجلدات')}
          />
        </div>
      ) : null}

      <Dialog
        open={cleanupOpen}
        onOpenChange={(open) => {
          if (!previewing && !executing) setCleanupOpen(open)
        }}
        title={bi(locale, 'Mailbox cleanup', 'تنظيف صندوق البريد')}
        description={bi(
          locale,
          'Preview matching messages before moving them to Trash or permanently deleting from Trash.',
          'عاين الرسائل المطابقة قبل نقلها إلى المهملات أو حذفها نهائيًا من المهملات.',
        )}
        footer={
          <>
            <Button variant="secondary" onClick={() => setCleanupOpen(false)} disabled={previewing || executing}>
              {t('common.cancel')}
            </Button>
            {preview && preview.batch.count > 0 && (
              <Button
                variant={preview.isTrash ? 'danger' : 'primary'}
                loading={executing}
                disabled={executing || !purgeConfirmed}
                onClick={() => {
                  void handleExecuteCleanup()
                }}
              >
                {preview.isTrash
                  ? bi(locale, `Delete ${formatNumber(preview.batch.count, locale)} permanently`, `حذف ${formatNumber(preview.batch.count, locale)} نهائيًا`)
                  : bi(locale, `Move ${formatNumber(preview.batch.count, locale)} to Trash`, `نقل ${formatNumber(preview.batch.count, locale)} إلى المهملات`)}
              </Button>
            )}
          </>
        }
      >
        <div className="space-y-4">
          {cleanupError && <ErrorState message={cleanupError.message} unknownOutcome={cleanupError.unknownOutcome} />}

          <form className="ds-form" onSubmit={(e) => { void handlePreview(e) }} noValidate>
            <Field label={bi(locale, 'Folder', 'المجلد')}>
              {({ id }) => (
                <Select
                  id={id}
                  value={selectedFolder}
                  onValueChange={(val) => {
                    setSelectedFolder(val)
                    setPreview(null)
                  }}
                  options={(view?.folders ?? []).map(f => ({ value: f.folder, label: f.name }))}
                  disabled={previewing || executing}
                />
              )}
            </Field>

            <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
              <Field label={bi(locale, 'Older than (days)', 'أقدم من (أيام)')}>
                {({ id }) => (
                  <Input
                    id={id}
                    type="number"
                    min={1}
                    max={36500}
                    value={olderThanDays}
                    onChange={e => {
                      setOlderThanDays(e.target.value)
                      setPreview(null)
                    }}
                    disabled={previewing || executing}
                    technicalLtr
                  />
                )}
              </Field>

              <Field label={bi(locale, 'Larger than (MB)', 'أكبر من (ميجابايت)')}>
                {({ id }) => (
                  <Input
                    id={id}
                    type="number"
                    min={1}
                    max={10240}
                    value={largerThanMb}
                    onChange={e => {
                      setLargerThanMb(e.target.value)
                      setPreview(null)
                    }}
                    disabled={previewing || executing}
                    technicalLtr
                    placeholder={bi(locale, 'Optional', 'اختياري')}
                  />
                )}
              </Field>
            </div>

            <Switch
              label={bi(locale, 'Only read messages', 'الرسائل المقروءة فقط')}
              checked={seenOnly}
              onCheckedChange={(checked) => {
                setSeenOnly(checked)
                setPreview(null)
              }}
              disabled={previewing || executing}
            />

            <div className="flex justify-end">
              <Button type="submit" variant="secondary" loading={previewing} disabled={previewing || executing}>
                {bi(locale, 'Preview matching messages', 'معاينة الرسائل المطابقة')}
              </Button>
            </div>
          </form>

          {preview && (
            <Card>
              <CardBody>
                <div className="space-y-3">
                  <div className="flex items-center justify-between gap-2">
                    <span className="text-[14px] leading-[22px] font-semibold text-text">
                      {bi(locale, 'Preview result', 'نتيجة المعاينة')}
                    </span>
                    <StatusBadge
                      tone={preview.matched > 0 ? (preview.isTrash ? 'bad' : 'warn') : 'ok'}
                      label={`${formatNumber(preview.matched, locale)} (${formatBytes(preview.matchedBytes, locale)})`}
                    />
                  </div>
                  {preview.matched > preview.batch.count && (
                    <p className="m-0 text-[13px] leading-[20px] text-muted">
                      {bi(
                        locale,
                        `First batch includes ${formatNumber(preview.batch.count, locale)} messages (${formatBytes(preview.batch.bytes, locale)}).`,
                        `تشمل الدفعة الأولى ${formatNumber(preview.batch.count, locale)} رسالة (${formatBytes(preview.batch.bytes, locale)}).`,
                      )}
                    </p>
                  )}
                  {preview.isTrash && preview.batch.count > 0 && (
                    <Field
                      label={bi(
                        locale,
                        `Type "${preview.folder}" to confirm permanent deletion`,
                        `اكتب "${preview.folder}" لتأكيد الحذف النهائي`,
                      )}
                      required
                    >
                      {({ id }) => (
                        <Input
                          id={id}
                          value={purgeConfirmText}
                          onChange={e => setPurgeConfirmText(e.target.value)}
                          placeholder={preview.folder}
                          technicalLtr
                          disabled={executing}
                        />
                      )}
                    </Field>
                  )}
                </div>
              </CardBody>
            </Card>
          )}
        </div>
      </Dialog>
    </div>
  )
}
