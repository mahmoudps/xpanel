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
  DateCell,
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
  type RowAction,
} from '../../../components/index.ts'
import { apiGet, apiPost } from '../../../lib/api-client.ts'
import { useJobRun, type JobStarted } from '../../../lib/jobs.ts'
import { JobProgress, RunningJobs } from '../../../components/ProgressMeter.tsx'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import { formatBytes } from '../../../lib/formatters.ts'
import {
  RECOVERY_KEY_PATH,
  encryptedArchive,
  extractErrorInfo,
  formatCount,
  formatTimestamp,
  usePageIdentity,
  type ParsedErrorInfo,
  type RecoveryKeyState,
  type WorkspacePageProps,
} from './shared.tsx'
import { translate } from '../../../lib/i18n.tsx'
import './messages.ts'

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

interface SnapshotRestored {
  readonly restored: number
  readonly skipped: number
  readonly reconcile: 'applied' | 'noop' | 'failed'
  /** Why the server did not apply the restored settings. */
  readonly message: string | null
  /** Accounts came back without files: their scheduled tasks wait for them. */
  readonly tasksWait: boolean
  readonly backupScheduleOff: boolean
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
  const key = useLiveResource(signal => apiGet<RecoveryKeyState>(RECOVERY_KEY_PATH, { signal }))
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
  const createJob = useJobRun()
  const restoreJob = useJobRun()
  const [restoreTarget, setRestoreTarget] = useState<PanelBackupRow | null>(null)
  const [deleteTarget, setDeleteTarget] = useState<PanelBackupRow | null>(null)
  const [previewing, setPreviewing] = useState(false)
  const [applyingCac, setApplyingCac] = useState(false)
  const [rebuildingIndex, setRebuildingIndex] = useState(false)

  const handleCreateSnapshot = async () => {
    setCreatingBackup(true)
    try {
      await createJob.follow(apiPost<JobStarted>('/api/server/panel-backups', { op: 'create' }))
      pushToast({
        tone: 'ok',
        title: translate(locale, 'xwhmServer.panelData.controlSnapshotCreated'),
      })
      await loadAll()
    } catch (err) {
      const parsed = extractErrorInfo(err, locale)
      pushToast({
        tone: parsed.unknownOutcome ? 'warn' : 'bad',
        title: translate(locale, 'xwhmServer.panelData.failedCreateSnapshot'),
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
    void restoreJob.follow<SnapshotRestored>(started)
      .then(restoredSnapshot, (err: unknown) => {
        pushToast({ tone: 'bad', title: extractErrorInfo(err, locale).message })
      })
  }

  const restoredSnapshot = async (res: SnapshotRestored) => {
    const applied = res.reconcile !== 'failed'
    pushToast({
      tone: applied && !res.tasksWait ? 'ok' : 'warn',
      title: applied
        ? translate(locale, 'xwhmServer.panelData.controlSnapshotRestored')
        : translate(locale, 'xwhmServer.panelData.snapshotRestoredButServerDid'),
      description: [
        translate(locale, applied ? 'xwhmServer.panelData.restoredSkipped' : 'xwhmServer.panelData.restoredSkippedReviewLog', {
          restored: formatCount(res.restored, locale),
          skipped: formatCount(res.skipped, locale),
        }),
        res.message,
        res.tasksWait && translate(locale, 'xwhmServer.panelData.tasksWait'),
        res.backupScheduleOff && translate(locale, 'xwhmServer.panelData.backupScheduleOff'),
      ].filter(Boolean).join(' '),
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
      title: translate(locale, 'xwhmServer.panelData.snapshotDeleted'),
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
        title: translate(locale, 'xwhmServer.panelData.invalidConfigurationJson'),
      })
      return
    }
    setPreviewing(true)
    try {
      const res = await apiPost<Record<string, unknown>>('/api/server/config-as-code/preview', { files })
      setPreviewOutput(JSON.stringify(res, null, 2))
      pushToast({
        tone: 'ok',
        title: translate(locale, 'xwhmServer.panelData.dryrunPreviewComplete'),
      })
    } catch (err) {
      const parsed = extractErrorInfo(err, locale)
      setPreviewOutput(parsed)
      pushToast({
        tone: parsed.unknownOutcome ? 'warn' : 'bad',
        title: translate(locale, 'xwhmServer.panelData.previewFailed'),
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
        title: translate(locale, 'xwhmServer.panelData.invalidConfigurationJson'),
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
        title: translate(locale, 'xwhmServer.panelData.configurationBundleApplied'),
      })
      await loadAll()
    } catch (err) {
      const parsed = extractErrorInfo(err, locale)
      pushToast({
        tone: parsed.unknownOutcome ? 'warn' : 'bad',
        title: translate(locale, 'xwhmServer.common.applyFailed'),
        description: parsed.message,
      })
    } finally {
      setApplyingCac(false)
    }
  }

  const handleRebuildSearchIndex = async () => {
    setRebuildingIndex(true)
    try {
      const res = await apiPost<{ ok: boolean; counts?: Record<string, number> }>('/api/server/search-index/rebuild')
      pushToast({
        tone: 'ok',
        title: translate(locale, 'xwhmServer.panelData.searchIndexRebuilt'),
        description: res.counts ? JSON.stringify(res.counts) : undefined,
      })
    } catch (err) {
      const parsed = extractErrorInfo(err, locale)
      pushToast({
        tone: parsed.unknownOutcome ? 'warn' : 'bad',
        title: translate(locale, 'xwhmServer.panelData.indexRebuildFailed'),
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
        header: translate(locale, 'xwhmServer.panelData.snapshotArchive'),
        mobileRole: 'primary',
        sortValue: (row) => row.file,
        cell: (row) => <span className="font-mono text-[13px]"><Bdi>{row.file}</Bdi></span>,
      },
      {
        id: 'size',
        header: translate(locale, 'xwhmServer.common.size'),
        mobileRole: 'metric',
        numeric: true,
        align: 'end',
        sortValue: (row) => row.bytes,
        cell: (row) => <Bdi>{formatBytes(row.bytes, locale)}</Bdi>,
      },
      {
        id: 'createdAt',
        header: translate(locale, 'xwhmServer.common.created'),
        mobileRole: 'secondary',
        sortValue: (row) => row.createdAt,
        cell: (row) => <DateCell>{formatTimestamp(row.createdAt, locale)}</DateCell>,
      },
    ],
    [locale],
  )

  const rowActions: readonly RowAction<PanelBackupRow>[] = [
    {
      id: 'restore',
      action: row => (
        <Button size="sm" variant="ghost" leadingIcon={<RotateCcw className="size-4" />} onClick={() => setRestoreTarget(row)}>
          {translate(locale, 'xwhmServer.common.restore')}
        </Button>
      ),
    },
    {
      id: 'download',
      action: row => (
        <a
          href={key.data?.savedAt ? encryptedArchive('_control', row.file) : `/api/server/panel-backups/${encodeURIComponent(row.file)}`}
          download
          className="ds-btn ds-btn--ghost ds-btn--sm"
          aria-label={translate(locale, 'xwhmServer.panelData.downloadSnapshot')}
        >
          <Download className="size-4" />
        </a>
      ),
    },
    {
      id: 'delete',
      action: row => (
        <Button size="sm" variant="ghost" aria-label={t('common.delete')} onClick={() => setDeleteTarget(row)}>
          <Trash2 className="size-4" />
        </Button>
      ),
    },
  ]

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={<LiveReadState state={capabilityState} />}
        primaryAction={{
          label: translate(locale, 'xwhmServer.panelData.createControlSnapshot'),
          icon: <Plus className="size-4" />,
          onClick: () => void handleCreateSnapshot(),
          disabled: loading || creatingBackup || backupsData === null,
        }}
        secondaryActions={[
          {
            id: 'rebuild-index',
            label: translate(locale, 'xwhmServer.panelData.rebuildSearchIndex'),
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
      {createJob.job && <JobProgress job={createJob.job} />}
      <RunningJobs kindPrefix="backup.panel" except={createJob.job?.id} />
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
              label: translate(locale, 'xwhmServer.panelData.controlplaneSnapshots'),
              content: (
                <div className="space-y-4">
                  <DataTable
                    rows={[...(backupsData?.backups ?? [])]}
                    columns={columns}
                    rowActions={rowActions}
                    getRowId={(r) => r.file}
                    getRowLabel={(r) => r.file}
                    searchable
                    toolbarExtra={
                      <Switch
                        checked={overwriteRestore}
                        onCheckedChange={setOverwriteRestore}
                        label={translate(locale, 'xwhmServer.panelData.overwriteExistingFilesRestore')}
                      />
                    }
                    emptyTitle={translate(locale, 'xwhmServer.panelData.noControlSnapshotsStored')}
                    emptyDescription={translate(locale, 'xwhmServer.panelData.createOndemandSnapshotXpanelControl')}
                    emptyAction={backupsData !== null ? (
                      <Button variant="primary" onClick={() => void handleCreateSnapshot()}>
                        {translate(locale, 'xwhmServer.panelData.createControlSnapshot')}
                      </Button>
                    ) : undefined}
                  />
                </div>
              ),
            },
            {
              value: 'config-as-code',
              label: translate(locale, 'xwhmServer.panelData.configascodeBundle'),
              content: (
                <Card>
                  <CardHeader
                    title={translate(locale, 'xwhmServer.panelData.exportApplyPanelConfigurationBundle')}
                    subtitle={translate(locale, 'xwhmServer.panelData.previewDifferencesBeforeApplyingDeclarative')}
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
                    <Field label={translate(locale, 'xwhmServer.panelData.configurationFilesMapJson')}>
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
                      <CodeBlock title={translate(locale, 'xwhmServer.panelData.previewDiff')} language="JSON" code={previewOutput} copyable={false} />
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
                      {translate(locale, 'xwhmServer.panelData.previewDiff')}
                    </Button>
                    <Button
                      variant="primary"
                      leadingIcon={<Upload className="size-4" />}
                      loading={applyingCac}
                      disabled={!cacExport}
                      onClick={() => void handleApplyCac()}
                    >
                      {translate(locale, 'xwhmServer.panelData.applyBundle')}
                    </Button>
                  </CardFooter>
                </Card>
              ),
            },
          ]}
        />
      )}

      <ConfirmDialog
        reversible={false}
        open={restoreTarget !== null}
        onOpenChange={(open) => {
          if (!open) setRestoreTarget(null)
        }}
        title={translate(locale, 'xwhmServer.panelData.restoreControlSnapshot')}
        description={overwriteRestore ? translate(locale, 'xwhmServer.panelData.savedPanelDataReplacesCurrent') : translate(locale, 'xwhmServer.panelData.savedFilesMissingNowCome')}
        targetLabel={restoreTarget?.file ?? ''}
        confirmLabel={translate(locale, 'xwhmServer.panelData.restoreSnapshot')}
        destructive
        onConfirm={handleRestoreSnapshot}
      />

      <ConfirmDialog
        reversible={false}
        open={deleteTarget !== null}
        onOpenChange={(open) => {
          if (!open) setDeleteTarget(null)
        }}
        title={translate(locale, 'xwhmServer.panelData.deleteControlSnapshot')}
        description={translate(locale, 'xwhmServer.panelData.snapshotDeletedNoLongerRestored')}
        targetLabel={deleteTarget?.file ?? ''}
        confirmLabel={t('common.delete')}
        destructive
        onConfirm={handleDeleteSnapshot}
      />
    </div>
  )
}
