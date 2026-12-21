import { RefreshCw } from 'lucide-react'
import { useCallback, useEffect, useMemo, useState } from 'react'
import {
  Bdi,
  Button,
  Combobox,
  DataTable,
  ErrorState,
  Field,
  LiveReadState,
  PageHeader,
  Select,
  Skeleton,
  StatusBadge,
  Switch,
  Wizard,
  useToast,
  type DataTableColumn,
  type WizardStep,
} from '../../../components/index.ts'
import { useWizardReview } from '../../../components/Wizard.tsx'
import {
  filesReady, inspected, restoreVerified, useArchiveInspection,
  type FilePreview, type InspectedArchive, type PreviewRow, type RestoreDestination, type RestoreResult,
} from './restore-review.ts'
import { ApiError, apiGet, apiPost } from '../../../lib/api-client.ts'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { useJobRun, type JobStarted } from '../../../lib/jobs.ts'
import { JobProgress, RunningJobs } from '../../../components/ProgressMeter.tsx'
import { formatBytes } from '../../../lib/formatters.ts'
import {
  bi,
  extractErrorInfo,
  formatCount,
  usePageIdentity,
  type WorkspacePageProps,
} from './shared.tsx'

interface AccountRef {
  readonly username: string
  readonly primaryDomain: string
}

interface FileListing {
  readonly archive: InspectedArchive
  readonly entries: readonly ArchiveEntry[]
}

interface ArchiveRef {
  readonly file: string
  readonly bytes: number
  readonly integrity: string
}

interface ArchiveEntry {
  readonly path: string
  readonly bytes: number
}

export default function RestoreFilesPage(props: WorkspacePageProps) {
  const { locale, t, pageTitle, breadcrumbs, capabilityState } = usePageIdentity(props)
  const { pushToast } = useToast()

  const { data, loading, error: loadError, reload: loadAccounts } = useLiveResource((signal) =>
    apiGet<{ accounts: readonly AccountRef[] }>('/api/backups/files', { signal }),
  )
  const accounts = useMemo(() => data?.accounts ?? [], [data])
  const error = loadError ? extractErrorInfo(loadError, locale) : null
  const [userChoice, setUserChoice] = useState('')
  const selectedUser = userChoice || accounts[0]?.username || ''

  const archivesResource = useLiveResource(
    async (signal) => {
      if (!selectedUser) return null
      const res = await apiGet<{ archives: readonly ArchiveRef[] }>(
        `/api/backups/files/${encodeURIComponent(selectedUser)}`,
        { signal },
      )
      return { user: selectedUser, archives: res.archives }
    },
    { deps: [selectedUser] },
  )
  // A new account's first read is still running while the previous account's list is held.
  const archives = useMemo(
    () => (archivesResource.data?.user === selectedUser ? archivesResource.data.archives : []),
    [archivesResource.data, selectedUser],
  )
  const [archiveChoice, setSelectedArchive] = useState('')
  const selectedArchive = archiveChoice ? archives.find(a => a.file === archiveChoice)?.file ?? '' : archives[0]?.file ?? ''
  const listing = useArchiveInspection<FileListing>(selectedUser, selectedArchive)
  const entries = listing.data?.entries ?? []
  const [selectedPaths, setSelectedPaths] = useState<readonly string[]>([])
  const [destinationMode, setDestinationMode] = useState<RestoreDestination>('new-folder')
  const { review: preview, publish, preflightKey, refresh } = useWizardReview<FilePreview>(
    selectedUser, selectedArchive, listing.data?.archive.sha256, destinationMode, selectedPaths,
  )
  const [restoring, setRestoring] = useState(false)
  const submitting = restoring || listing.pending
  const [jobProgress, setJobProgress] = useState<{ status: 'running' | 'succeeded' | 'failed' | 'warning'; message: string } | null>(null)
  const canRestore = Boolean(listing.data && preview && filesReady(preview, listing.data.archive, selectedPaths, destinationMode))
  const previewRows = preview?.rows ?? []

  const restoreJob = useJobRun()

  const setSelectedUser = (username: string) => {
    setUserChoice(username)
    setSelectedArchive('')
  }

  useEffect(() => {
    setSelectedPaths([])
    setJobProgress(null)
    restoreJob.clear()
  }, [selectedUser, selectedArchive])

  const archivesError = archivesResource.error
  useEffect(() => {
    if (!archivesError || !selectedUser) return
    const info = extractErrorInfo(archivesError, locale)
    pushToast({ title: selectedUser, description: info.message, tone: 'warn' })
    // Toast once per failed read, not on every render.
  }, [archivesError])

  const browseArchive = async () => {
    if (!selectedUser || !selectedArchive || submitting) return
    setSelectedPaths([])
    setJobProgress(null)
    await listing.inspect(async signal => {
      const res = await apiPost<FileListing>(
        `/api/backups/files/${encodeURIComponent(selectedUser)}/browse`,
        { file: selectedArchive }, { signal },
      )
      if (!inspected(res.archive, selectedArchive) || res.archive.integrity !== 'verified' || !Array.isArray(res.entries)) {
        throw new Error(bi(locale, 'The archive could not be verified.', 'تعذّر التحقق من الأرشيف.'))
      }
      return res
    }, err => {
      const info = extractErrorInfo(err, locale)
      pushToast({ title: bi(locale, 'Browse failed', 'تعذر استعراض الأرشيف'), description: info.message, tone: 'bad' })
    })
  }

  const runPreflight = useCallback(async (signal: AbortSignal) => {
    if (!listing.data || !selectedPaths.length) return { ok: false, message: t('wizard.preflightWarning') }
    const res = await apiPost<FilePreview>(
      `/api/backups/files/${encodeURIComponent(selectedUser)}/preview`,
      { file: selectedArchive, paths: selectedPaths, destination: destinationMode }, { signal },
    )
    const ready = filesReady(res, listing.data.archive, selectedPaths, destinationMode)
    const refused = res.rows.filter(row => row.action === 'refuse').length
    publish(signal, res)
    return {
      ok: ready,
      message: ready
        ? bi(locale, `${formatCount(res.rows.length, locale)} files reviewed`, `تمت مراجعة ${formatCount(res.rows.length, locale)} من الملفات`)
        : res.quota?.fits === false
          ? bi(locale, 'Not enough disk quota.', 'المساحة المخصصة للحساب لا تكفي.')
          : refused > 0
            ? bi(locale, `${formatCount(refused, locale)} paths refused`, `عدد المسارات المرفوضة ${formatCount(refused, locale)}`)
            : t('wizard.preflightWarning'),
    }
  }, [listing.data, selectedUser, selectedArchive, selectedPaths, destinationMode, locale, publish, t])

  const handleRestore = async () => {
    if (submitting || !canRestore || !preview) return
    setRestoring(true)
    setJobProgress(null)
    try {
      const res = await restoreJob.follow<RestoreResult>(apiPost<JobStarted>(
        `/api/backups/files/${encodeURIComponent(selectedUser)}/restore`,
        { file: selectedArchive, paths: selectedPaths, destination: destinationMode, expectedRevision: preview.revision },
      ))
      if (!restoreVerified(res, preview)) throw new ApiError(200, t('states.unknownOutcomeBody'), { verificationRequired: true })
      const restored = formatCount(res.counts.restored, locale)
      const kept = formatCount(res.counts['skipped-exists'], locale)
      const message = bi(locale, `Restored ${restored}, kept ${kept} existing files.`, `عدد الملفات المستعادة ${restored}، والملفات التي أبقيناها ${kept}.`)
      setJobProgress({ status: 'succeeded', message })
      pushToast({ title: message, tone: 'ok' })
    } catch (err) {
      const info = extractErrorInfo(err, locale)
      const review = info.unknownOutcome || (err instanceof ApiError && err.stateChanged)
      setJobProgress({ status: review ? 'warning' : 'failed', message: review ? t('states.unknownOutcomeBody') : info.message })
      pushToast({ title: review ? t('states.unknownOutcomeTitle') : t('states.errorDefaultTitle'), description: info.message, tone: review ? 'warn' : 'bad' })
    } finally {
      // The restore can change both quota and the destinations that existed during review.
      setSelectedPaths([])
      setRestoring(false)
    }
  }

  const entryColumns = useMemo<DataTableColumn<ArchiveEntry>[]>(() => [
    {
      id: 'select',
      header: bi(locale, 'Include', 'تضمين'),
      cell: row => (
        <Switch
          checked={selectedPaths.includes(row.path)}
          onCheckedChange={(checked) =>
            setSelectedPaths(prev => (checked ? [...prev, row.path] : prev.filter(p => p !== row.path)))
          }
          label={row.path}
        />
      ),
      mobileRole: 'primary',
    },
    {
      id: 'bytes',
      header: bi(locale, 'Size', 'الحجم'),
      cell: row => <span className="tabular-nums">{formatBytes(row.bytes, locale)}</span>,
      sortValue: row => row.bytes,
      numeric: true,
      mobileRole: 'metric',
    },
  ], [locale, selectedPaths])

  const previewColumns = useMemo<DataTableColumn<PreviewRow>[]>(() => [
    {
      id: 'path',
      header: bi(locale, 'Source path', 'المسار المصدر'),
      cell: row => <span className="font-mono text-[13px]"><Bdi>{row.path}</Bdi></span>,
      mobileRole: 'primary',
    },
    {
      id: 'destination',
      header: bi(locale, 'Destination', 'الوجهة'),
      cell: row => <span className="font-mono text-[12px] text-text-2"><Bdi>{row.destination}</Bdi></span>,
      mobileRole: 'secondary',
    },
    {
      id: 'action',
      header: t('common.status'),
      cell: row => {
        const refused = row.action !== 'restore'
        const keeping = !refused && row.exists === 'yes' && destinationMode !== 'replace'
        return <StatusBadge tone={refused ? 'bad' : keeping ? 'neutral' : 'info'} label={
          refused ? bi(locale, 'Refused', 'مرفوض')
            : keeping ? bi(locale, 'Keep existing', 'إبقاء الملف الحالي')
              : row.exists === 'yes' ? bi(locale, 'Replace', 'استبدال') : bi(locale, 'Restore', 'استعادة')
        } />
      },
      mobileRole: 'metric',
    },
  ], [locale, t, destinationMode])

  const steps = useMemo<WizardStep[]>(() => [
    {
      id: 'archive',
      title: bi(locale, 'Choose account & archive', 'اختيار الحساب والأرشيف'),
      blockedReason: entries.length || submitting ? undefined
        : bi(locale, 'Browse the archive to load its files first.', 'استعرض الأرشيف لتحميل ملفاته أولًا.'),
      content: (
        <div className="ds-form">
          <Field label={t('auth.usernameLabel')} required>
            {({ id }) => (
              <Combobox
                id={id}
                value={selectedUser}
                onChange={setSelectedUser}
                disabled={submitting}
                options={accounts.map(a => ({ value: a.username, label: a.username, description: a.primaryDomain }))}
              />
            )}
          </Field>
          <Field label={bi(locale, 'Backup archive', 'أرشيف النسخ الاحتياطي')} required>
            {({ id }) => (
              <Select
                id={id}
                value={selectedArchive}
                onValueChange={setSelectedArchive}
                disabled={submitting || archives.length === 0}
                options={archives.map(a => ({ value: a.file, label: `${a.file} (${formatBytes(a.bytes, locale)})` }))}
              />
            )}
          </Field>
          <Field label={bi(locale, 'Restore destination', 'وجهة الاستعادة')}>
            {({ id }) => (
              <Select
                id={id}
                value={destinationMode}
                disabled={submitting}
                onValueChange={(val) => setDestinationMode(val as RestoreDestination)}
                options={[
                  { value: 'new-folder', label: bi(locale, 'New xpanel-restored folder (safe)', 'مجلد xpanel-restored جديد (آمن)') },
                  { value: 'in-place', label: bi(locale, 'Original path (keep existing files)', 'المسار الأصلي (الإبقاء على الملفات الموجودة)') },
                  { value: 'replace', label: bi(locale, 'Original path (replace existing files)', 'المسار الأصلي (استبدال الملفات الموجودة)') },
                ]}
              />
            )}
          </Field>
          <div>
            <Button variant="secondary" loading={submitting} disabled={!selectedArchive} onClick={() => void browseArchive()}>
              {bi(locale, 'Browse archive files', 'استعراض ملفات الأرشيف')}
            </Button>
            {listing.data && (
              <p role="status" className="mt-2 text-[13px] text-text-2">
                {bi(locale, `Files listed: ${formatCount(entries.length, locale)}`, `عدد الملفات المعروضة: ${formatCount(entries.length, locale)}`)}
              </p>
            )}
          </div>
        </div>
      ),
    },
    {
      id: 'browse',
      title: bi(locale, 'Select files', 'اختيار الملفات'),
      blockedReason: selectedPaths.length ? undefined : bi(locale, 'Select at least one file.', 'حدّد ملفًا واحدًا على الأقل.'),
      content: (
        <DataTable
          rows={entries}
          columns={entryColumns}
          getRowId={r => r.path}
          getRowLabel={r => r.path}
          searchMatcher={(row, q) => row.path.toLowerCase().includes(q)}
          emptyTitle={bi(locale, 'No files loaded', 'لم يتم تحميل ملفات')}
          emptyDescription={bi(locale, 'Click Browse archive files in the previous step.', 'اضغط على استعراض ملفات الأرشيف في الخطوة السابقة.')}
        />
      ),
    },
    {
      id: 'preview',
      title: bi(locale, 'Dry-run preview & restore', 'المعاينة والاستعادة'),
      content: (
        <div className="space-y-4">
          {!canRestore && selectedPaths.length > 0 && (
            <Button onClick={refresh} disabled={submitting}>{bi(locale, 'Refresh preview', 'تحديث المعاينة')}</Button>
          )}
          {selectedPaths.length > 0 && <DataTable
            rows={previewRows}
            columns={previewColumns}
            getRowId={r => r.path}
            getRowLabel={r => r.path}
            searchable={false}
            emptyTitle={bi(locale, 'No current preview', 'لا توجد معاينة حالية')}
            emptyDescription={bi(locale, 'Review the selected files before restoring.', 'راجع الملفات المحددة قبل الاستعادة.')}
          />}
        </div>
      ),
    },
  ], [locale, t, accounts, selectedUser, archives, selectedArchive, destinationMode, submitting, entries, entryColumns, selectedPaths, canRestore, previewRows, previewColumns, listing.data, refresh])

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={<LiveReadState state={capabilityState} />}
        secondaryActions={[
          {
            id: 'refresh',
            label: t('common.refresh'),
            icon: <RefreshCw className="size-4" />,
            onSelect: () => {
              void loadAccounts()
            },
          },
        ]}
      />
      {restoreJob.job && <JobProgress job={restoreJob.job} />}
      <RunningJobs kindPrefix="restore.files" except={restoreJob.job?.id} />

      {error ? (
        <ErrorState message={error.message} unknownOutcome={error.unknownOutcome} onRetry={() => void loadAccounts()} />
      ) : loading ? (
        <Skeleton heightClass="h-72" />
      ) : (
        <Wizard
          steps={steps}
          preflightKey={preflightKey}
          onPreflight={listing.data && selectedPaths.length > 0 ? runPreflight : undefined}
          submitDisabled={!canRestore}
          summaryItems={[
            { label: t('auth.usernameLabel'), value: selectedUser ? <Bdi>{selectedUser}</Bdi> : '—' },
            { label: bi(locale, 'Selected files', 'الملفات المختارة'), value: formatCount(selectedPaths.length, locale) },
            { label: bi(locale, 'Mode', 'الوضع'), value: destinationMode },
          ]}
          jobProgress={jobProgress}
          submitting={submitting}
          submitLabel={bi(locale, 'Restore selected files', 'استعادة الملفات المحددة')}
          onSubmit={handleRestore}
        />
      )}
    </div>
  )
}
