import { Archive, CheckCircle2, Download, Plus, RefreshCw, RotateCcw, Search, Trash2, Upload } from 'lucide-react'
import { useMemo, useState } from 'react'
import {
  Bdi,
  Button,
  Card,
  CardBody,
  CardFooter,
  CardHeader,
  CodeBlock,
  ConfirmDialog,
  DataTable,
  ErrorState,
  Field,
  LiveFormNotice,
  LiveReadState,
  PageHeader,
  Skeleton,
  Switch,
  Tabs,
  useToast,
  type DataTableColumn,
} from '../../../components/index.ts'
import { apiGet, apiPost } from '../../../lib/api-client.ts'
import { useJobRun, type JobStarted } from '../../../lib/jobs.ts'
import { JobProgress, RunningJobs } from '../../../components/ProgressMeter.tsx'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import { formatBytes } from '../../../lib/formatters.ts'
import {
  bi,
  extractErrorInfo,
  formatCount,
  formatTimestamp,
  usePageIdentity,
  type ParsedErrorInfo,
  type WorkspacePageProps,
} from './shared.tsx'

interface PanelBackupRow {
  readonly file: string
  readonly bytes: number
  readonly createdAt: string
}

interface PanelBackupsResponse {
  readonly backups: readonly PanelBackupRow[]
}

interface ConfigAsCodeExportResponse {
  readonly files: Record<string, string>
  readonly revision: string
}

export default function PanelDataPage(props: WorkspacePageProps) {
  const { locale, t, pageTitle, breadcrumbs, capabilityState } = usePageIdentity(props)
  const { pushToast } = useToast()

  const { data, loading, error: loadError, reload: loadAll } = useLiveResource(async (signal) => {
    const [backupsRes, exportRes] = await Promise.allSettled([
      apiGet<PanelBackupsResponse>('/api/server/panel-backups', { signal }),
      apiGet<ConfigAsCodeExportResponse>('/api/server/config-as-code/export', { signal }),
    ])
    if (backupsRes.status === 'rejected') throw backupsRes.reason
    return {
      backupsData: backupsRes.value,
      cacExport: exportRes.status === 'fulfilled' ? exportRes.value : null,
      cacFailure: exportRes.status === 'rejected' ? (exportRes.reason as unknown) : null,
    }
  })
  const backupsData = data?.backupsData ?? null
  const cacExport = data?.cacExport ?? null
  const error = loadError ? extractErrorInfo(loadError, locale) : null
  const cacError = data?.cacFailure ? extractErrorInfo(data.cacFailure, locale) : null

  const savedBundle = useMemo(
    () => (cacExport ? { bundleJsonText: JSON.stringify(cacExport.files, null, 2), revision: cacExport.revision } : null),
    [cacExport],
  )
  const bundleForm = useLiveForm(savedBundle, { bundleJsonText: '', revision: '' })
  const { bundleJsonText } = bundleForm.values
  const setBundleJsonText = (value: string) => bundleForm.set('bundleJsonText', value)
  const [previewOutput, setPreviewOutput] = useState<string | ParsedErrorInfo | null>(null)
  const [overwriteRestore, setOverwriteRestore] = useState(false)

  const [creatingBackup, setCreatingBackup] = useState(false)
  const restoreJob = useJobRun()
  const [restoreTarget, setRestoreTarget] = useState<PanelBackupRow | null>(null)
  const [deleteTarget, setDeleteTarget] = useState<PanelBackupRow | null>(null)
  const [previewing, setPreviewing] = useState(false)
  const [applyingCac, setApplyingCac] = useState(false)
  const [rebuildingIndex, setRebuildingIndex] = useState(false)

  const handleCreateSnapshot = async () => {
    setCreatingBackup(true)
    try {
      await apiPost('/api/server/panel-backups', { op: 'create' })
      pushToast({
        tone: 'ok',
        title: bi(locale, 'Control snapshot created', 'تم إنشاء لقطة بيانات اللوحة'),
      })
      await loadAll()
    } catch (err) {
      const parsed = extractErrorInfo(err, locale)
      pushToast({
        tone: parsed.unknownOutcome ? 'warn' : 'bad',
        title: bi(locale, 'Failed to create snapshot', 'تعذر إنشاء اللقطة'),
        description: parsed.message,
      })
    } finally {
      setCreatingBackup(false)
    }
  }

  const handleRestoreSnapshot = async () => {
    if (!restoreTarget) return
    // A refusal before the restore starts stays in the dialog; the restore itself runs as a job.
    const started = apiPost<JobStarted>('/api/server/panel-backups', {
      op: 'restore',
      file: restoreTarget.file,
      overwrite: overwriteRestore,
    })
    await started
    void restoreJob.follow<{ restored: number; skipped: number; reconcile: 'applied' | 'noop' | 'failed' }>(started)
      .then(restoredSnapshot, (err: unknown) => {
        pushToast({ tone: 'bad', title: extractErrorInfo(err, locale).message })
      })
  }

  const restoredSnapshot = async (res: { restored: number; skipped: number; reconcile: 'applied' | 'noop' | 'failed' }) => {
    const applied = res.reconcile !== 'failed'
    pushToast({
      tone: applied ? 'ok' : 'warn',
      title: applied
        ? bi(locale, 'Control snapshot restored', 'تمت استعادة لقطة اللوحة')
        : bi(locale, 'Snapshot restored, but the server did not apply it', 'تمت استعادة اللقطة لكن الخادم لم يطبقها'),
      description: bi(
        locale,
        `Restored ${formatCount(res.restored, locale)}, skipped ${formatCount(res.skipped, locale)}.${applied ? '' : ' Review the configuration log before relying on it.'}`,
        `تمت استعادة ${formatCount(res.restored, locale)} وتخطي ${formatCount(res.skipped, locale)}.${applied ? '' : ' راجع سجل الإعدادات قبل الاعتماد عليها.'}`,
      ),
    })
    await loadAll()
  }

  const handleDeleteSnapshot = async () => {
    if (!deleteTarget) return
    await apiPost('/api/server/panel-backups', {
      op: 'delete',
      file: deleteTarget.file,
    })
    pushToast({
      tone: 'ok',
      title: bi(locale, 'Snapshot deleted', 'تم حذف اللقطة'),
    })
    await loadAll()
  }

  const parseBundleFiles = (): Record<string, string> | null => {
    try {
      const parsed = JSON.parse(bundleJsonText) as unknown
      if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) return null
      return parsed as Record<string, string>
    } catch {
      return null
    }
  }

  const handlePreviewCac = async () => {
    const files = parseBundleFiles()
    if (!files) {
      pushToast({
        tone: 'bad',
        title: bi(locale, 'Invalid configuration JSON', 'تنسيق JSON للإعدادات غير صالح'),
      })
      return
    }
    setPreviewing(true)
    try {
      const res = await apiPost<Record<string, unknown>>('/api/server/config-as-code/preview', { files })
      setPreviewOutput(JSON.stringify(res, null, 2))
      pushToast({
        tone: 'ok',
        title: bi(locale, 'Dry-run preview complete', 'اكتملت المعاينة التجريبية'),
      })
    } catch (err) {
      const parsed = extractErrorInfo(err, locale)
      setPreviewOutput(parsed)
      pushToast({
        tone: parsed.unknownOutcome ? 'warn' : 'bad',
        title: bi(locale, 'Preview failed', 'فشلت المعاينة'),
        description: parsed.message,
      })
    } finally {
      setPreviewing(false)
    }
  }

  const handleApplyCac = async () => {
    if (!cacExport) return
    const files = parseBundleFiles()
    if (!files) {
      pushToast({
        tone: 'bad',
        title: bi(locale, 'Invalid configuration JSON', 'تنسيق JSON للإعدادات غير صالح'),
      })
      return
    }
    setApplyingCac(true)
    try {
      await apiPost('/api/server/config-as-code/apply', {
        files,
        expectedRevision: bundleForm.values.revision,
      })
      bundleForm.markSaved()
      pushToast({
        tone: 'ok',
        title: bi(locale, 'Configuration bundle applied', 'تم تطبيق حزمة الإعدادات'),
      })
      await loadAll()
    } catch (err) {
      const parsed = extractErrorInfo(err, locale)
      pushToast({
        tone: parsed.unknownOutcome ? 'warn' : 'bad',
        title: bi(locale, 'Apply failed', 'فشل التطبيق'),
        description: parsed.message,
      })
    } finally {
      setApplyingCac(false)
    }
  }

  const handleRebuildSearchIndex = async () => {
    setRebuildingIndex(true)
    try {
      const res = await apiPost<{ ok: boolean; counts?: Record<string, number> }>('/api/server/search-index/rebuild', {
        confirm: true,
      })
      pushToast({
        tone: 'ok',
        title: bi(locale, 'Search index rebuilt', 'تمت إعادة بناء فهرس البحث'),
        description: res.counts ? JSON.stringify(res.counts) : undefined,
      })
    } catch (err) {
      const parsed = extractErrorInfo(err, locale)
      pushToast({
        tone: parsed.unknownOutcome ? 'warn' : 'bad',
        title: bi(locale, 'Index rebuild failed', 'فشلت إعادة بناء الفهرس'),
        description: parsed.message,
      })
    } finally {
      setRebuildingIndex(false)
    }
  }

  const columns = useMemo<DataTableColumn<PanelBackupRow>[]>(
    () => [
      {
        id: 'file',
        header: bi(locale, 'Snapshot archive', 'أرشيف اللقطة'),
        mobileRole: 'primary',
        sortValue: (row) => row.file,
        cell: (row) => <span className="font-mono text-[13px]"><Bdi>{row.file}</Bdi></span>,
      },
      {
        id: 'size',
        header: bi(locale, 'Size', 'الحجم'),
        mobileRole: 'metric',
        numeric: true,
        align: 'end',
        sortValue: (row) => row.bytes,
        cell: (row) => <Bdi>{formatBytes(row.bytes, locale)}</Bdi>,
      },
      {
        id: 'createdAt',
        header: bi(locale, 'Created', 'تاريخ الإنشاء'),
        mobileRole: 'secondary',
        sortValue: (row) => row.createdAt,
        cell: (row) => <Bdi>{formatTimestamp(row.createdAt, locale)}</Bdi>,
      },
      {
        id: 'actions',
        header: t('common.actions'),
        align: 'end',
        mobileRole: 'actions',
        cell: (row) => (
          <div className="flex items-center justify-end gap-1">
            <a
              href={`/api/server/panel-backups/${encodeURIComponent(row.file)}`}
              download={row.file}
              className="ds-btn ds-btn-ghost ds-btn-sm"
              aria-label={bi(locale, 'Download snapshot', 'تنزيل اللقطة')}
            >
              <Download className="size-4" />
            </a>
            <Button
              size="sm"
              variant="ghost"
              onClick={() => setRestoreTarget(row)}
            >
              <RotateCcw className="size-4 me-1" />
              {bi(locale, 'Restore', 'استعادة')}
            </Button>
            <Button
              size="sm"
              variant="ghost"
              aria-label={t('common.delete')}
              onClick={() => setDeleteTarget(row)}
            >
              <Trash2 className="size-4" />
            </Button>
          </div>
        ),
      },
    ],
    [locale, t],
  )

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={<LiveReadState state={capabilityState} />}
        primaryAction={{
          label: bi(locale, 'Create control snapshot', 'إنشاء لقطة تحكم'),
          icon: <Plus className="size-4" />,
          onClick: () => void handleCreateSnapshot(),
          disabled: loading || creatingBackup || backupsData === null,
        }}
        secondaryActions={[
          {
            id: 'rebuild-index',
            label: bi(locale, 'Rebuild search index', 'إعادة بناء فهرس البحث'),
            icon: <Search className="size-4" />,
            onSelect: () => void handleRebuildSearchIndex(),
            disabled: loading || rebuildingIndex,
          },
          {
            id: 'refresh',
            label: t('common.refresh'),
            icon: <RefreshCw className="size-4" />,
            onSelect: () => void loadAll(),
          },
        ]}
      />
      {restoreJob.job && <JobProgress job={restoreJob.job} />}
      <RunningJobs kindPrefix="restore.panel" except={restoreJob.job?.id} />

      {loading ? (
        <Skeleton heightClass="h-60" />
      ) : error ? (
        <ErrorState
          message={error.message}
          unknownOutcome={error.unknownOutcome}
          onRetry={() => void loadAll()}
        />
      ) : (
        <Tabs
          defaultValue="snapshots"
          items={[
            {
              value: 'snapshots',
              label: bi(locale, 'Control-plane snapshots', 'لقطات بيانات اللوحة'),
              content: (
                <div className="space-y-4">
                  <DataTable
                    rows={[...(backupsData?.backups ?? [])]}
                    columns={columns}
                    getRowId={(r) => r.file}
                    getRowLabel={(r) => r.file}
                    searchable
                    toolbarExtra={
                      <Switch
                        checked={overwriteRestore}
                        onCheckedChange={setOverwriteRestore}
                        label={bi(locale, 'Overwrite existing files on restore', 'الكتابة فوق الملفات الموجودة عند الاستعادة')}
                      />
                    }
                    emptyTitle={bi(locale, 'No control snapshots stored', 'لا توجد لقطات تحكم محفوظة')}
                    emptyDescription={bi(
                      locale,
                      'Create an on-demand snapshot of xPanel control state files before major changes.',
                      'أنشئ لقطة عند الطلب لحالة ملفات التحكم قبل إجراء تغييرات كبيرة.',
                    )}
                    emptyAction={backupsData !== null ? (
                      <Button variant="primary" onClick={() => void handleCreateSnapshot()}>
                        {bi(locale, 'Create control snapshot', 'إنشاء لقطة تحكم')}
                      </Button>
                    ) : undefined}
                  />
                </div>
              ),
            },
            {
              value: 'config-as-code',
              label: bi(locale, 'Config-as-code bundle', 'حزمة الإعدادات كشيفرة'),
              content: (
                <Card>
                  <CardHeader
                    title={bi(locale, 'Export & apply panel configuration bundle', 'تصدير وتطبيق حزمة إعدادات اللوحة')}
                    subtitle={bi(
                      locale,
                      'Preview differences before applying declarative JSON state across the control plane.',
                      'عاين الفروقات قبل تطبيق حالة JSON التصريحية على اللوحة.',
                    )}
                    actions={<Archive className="size-4 text-text-2" />}
                  />
                  <CardBody className="ds-form">
                    <LiveFormNotice form={bundleForm} />
                    {cacError && (
                      <ErrorState
                        tone="warn"
                        title={t('states.partialDataTitle')}
                        message={cacError.message}
                        unknownOutcome={cacError.unknownOutcome}
                        onRetry={() => void loadAll()}
                      />
                    )}
                    <Field label={bi(locale, 'Configuration files map (JSON)', 'خريطة ملفات الإعدادات (JSON)')}>
                      {({ id }) => (
                        <textarea
                          id={id}
                          rows={12}
                          dir="ltr"
                          value={bundleJsonText}
                          onChange={(e) => setBundleJsonText(e.target.value)}
                          className="ds-input font-mono text-[12px]"
                        />
                      )}
                    </Field>

                    {typeof previewOutput === 'string' ? (
                      // The diff may include arbitrary values from the operator's edited bundle.
                      <CodeBlock title={bi(locale, 'Preview diff', 'معاينة الفروقات')} language="JSON" code={previewOutput} copyable={false} />
                    ) : previewOutput ? (
                      <ErrorState message={previewOutput.message} unknownOutcome={previewOutput.unknownOutcome} />
                    ) : null}
                  </CardBody>
                  <CardFooter className="flex flex-wrap items-center gap-3">
                    <Button
                      variant="secondary"
                      leadingIcon={<CheckCircle2 className="size-4" />}
                      loading={previewing}
                      onClick={() => void handlePreviewCac()}
                    >
                      {bi(locale, 'Preview diff', 'معاينة الفروقات')}
                    </Button>
                    <Button
                      variant="primary"
                      leadingIcon={<Upload className="size-4" />}
                      loading={applyingCac}
                      disabled={!cacExport}
                      onClick={() => void handleApplyCac()}
                    >
                      {bi(locale, 'Apply bundle', 'تطبيق الحزمة')}
                    </Button>
                  </CardFooter>
                </Card>
              ),
            },
          ]}
        />
      )}

      <ConfirmDialog
        open={restoreTarget !== null}
        onOpenChange={(open) => {
          if (!open) setRestoreTarget(null)
        }}
        title={bi(locale, 'Restore control snapshot', 'استعادة لقطة التحكم')}
        description={bi(
          locale,
          overwriteRestore
            ? 'The saved panel data replaces the current data. This cannot be undone.'
            : 'Saved files that are missing now come back. Files that exist stay as they are. This cannot be undone.',
          overwriteRestore
            ? 'تحل بيانات اللوحة المحفوظة محل البيانات الحالية، ولا يمكن التراجع.'
            : 'تعود الملفات المحفوظة غير الموجودة الآن، وتبقى الملفات الموجودة كما هي. لا يمكن التراجع.',
        )}
        targetLabel={restoreTarget?.file}
        confirmLabel={bi(locale, 'Restore snapshot', 'استعادة اللقطة')}
        destructive
        onConfirm={handleRestoreSnapshot}
      />

      <ConfirmDialog
        open={deleteTarget !== null}
        onOpenChange={(open) => {
          if (!open) setDeleteTarget(null)
        }}
        title={bi(locale, 'Delete control snapshot', 'حذف لقطة التحكم')}
        description={bi(
          locale,
          'The snapshot is deleted and can no longer be restored. This cannot be undone.',
          'تُحذف اللقطة ولا يمكن استعادتها بعد ذلك. لا يمكن التراجع.',
        )}
        targetLabel={deleteTarget?.file}
        confirmLabel={t('common.delete')}
        destructive
        onConfirm={handleDeleteSnapshot}
      />
    </div>
  )
}
