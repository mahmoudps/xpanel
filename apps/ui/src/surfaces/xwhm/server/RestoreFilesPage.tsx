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
import { apiGet, apiPost } from '../../../lib/api-client.ts'
import { useLiveResource } from '../../../lib/live-resource.ts'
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

interface ArchiveRef {
  readonly file: string
  readonly bytes: number
  readonly integrity: string
}

interface ArchiveEntry {
  readonly path: string
  readonly bytes: number
}

type RestoreDestination = 'new-folder' | 'in-place' | 'replace'

interface PreviewRow {
  readonly path: string
  readonly destination: string
  readonly bytes: number
  readonly action: 'restore' | 'refuse'
  readonly exists: 'yes' | 'no' | 'unchecked'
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
  const selectedArchive = archiveChoice || archives[0]?.file || ''
  const [entries, setEntries] = useState<readonly ArchiveEntry[]>([])
  const [selectedPaths, setSelectedPaths] = useState<readonly string[]>([])
  const [destinationMode, setDestinationMode] = useState<RestoreDestination>('new-folder')
  const [previewRevision, setPreviewRevision] = useState<string | null>(null)
  const [previewRows, setPreviewRows] = useState<readonly PreviewRow[]>([])
  const [submitting, setSubmitting] = useState(false)
  const [jobProgress, setJobProgress] = useState<{ status: 'running' | 'succeeded' | 'failed'; message: string; percent?: number } | null>(null)

  const setSelectedUser = (username: string) => {
    setUserChoice(username)
    setSelectedArchive('')
    setEntries([])
    setSelectedPaths([])
    setPreviewRevision(null)
    setPreviewRows([])
  }

  const archivesError = archivesResource.error
  useEffect(() => {
    if (!archivesError || !selectedUser) return
    const info = extractErrorInfo(archivesError, locale)
    pushToast({ title: selectedUser, description: info.message, tone: 'warn' })
    // Toast once per failed read, not on every render.
  }, [archivesError])

  const browseArchive = async () => {
    if (!selectedUser || !selectedArchive) return
    setSubmitting(true)
    try {
      const res = await apiPost<{ entries: readonly ArchiveEntry[] }>(
        `/api/backups/files/${encodeURIComponent(selectedUser)}/browse`,
        { file: selectedArchive },
      )
      setEntries(res.entries)
      setSelectedPaths([])
      setPreviewRevision(null)
      setPreviewRows([])
    } catch (err) {
      const info = extractErrorInfo(err, locale)
      pushToast({ title: bi(locale, 'Browse failed', 'تعذر استعراض الأرشيف'), description: info.message, tone: 'bad' })
    } finally {
      setSubmitting(false)
    }
  }

  const runPreflight = useCallback(async () => {
    if (!selectedUser || !selectedArchive || selectedPaths.length === 0) {
      return { ok: false, message: bi(locale, 'Select at least one file path', 'اختر مسار ملف واحداً على الأقل') }
    }
    const res = await apiPost<{ revision: string; rows: readonly PreviewRow[] }>(
      `/api/backups/files/${encodeURIComponent(selectedUser)}/preview`,
      { file: selectedArchive, paths: selectedPaths, destination: destinationMode },
    )
    setPreviewRevision(res.revision)
    setPreviewRows(res.rows)
    const refused = res.rows.filter(r => r.action === 'refuse').length
    return {
      ok: refused === 0,
      message: refused > 0
        ? bi(locale, `${formatCount(refused, locale)} paths refused`, `تم رفض ${formatCount(refused, locale)} مسارات`)
        : bi(locale, `${formatCount(res.rows.length, locale)} files ready`, `${formatCount(res.rows.length, locale)} ملفاً جاهزاً`),
    }
  }, [selectedUser, selectedArchive, selectedPaths, destinationMode, locale])

  const handleRestore = async () => {
    if (!selectedUser || !selectedArchive || !previewRevision) return
    setSubmitting(true)
    setJobProgress({ status: 'running', message: bi(locale, 'Restoring files...', 'جارٍ استعادة الملفات...'), percent: 45 })
    try {
      const res = await apiPost<{ counts: Record<string, number> }>(
        `/api/backups/files/${encodeURIComponent(selectedUser)}/restore`,
        {
          file: selectedArchive,
          paths: selectedPaths,
          destination: destinationMode,
          expectedRevision: previewRevision,
        },
      )
      setJobProgress({
        status: 'succeeded',
        message: bi(locale, `${formatCount(res.counts.restored ?? 0, locale)} restored`, `تمت استعادة ${formatCount(res.counts.restored ?? 0, locale)}`),
        percent: 100,
      })
      pushToast({ title: bi(locale, 'Files restored', 'تمت استعادة الملفات'), tone: 'ok' })
    } catch (err) {
      const info = extractErrorInfo(err, locale)
      setJobProgress({ status: 'failed', message: info.message })
      pushToast({ title: t('states.errorDefaultTitle'), description: info.message, tone: info.unknownOutcome ? 'warn' : 'bad' })
    } finally {
      setSubmitting(false)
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
      cell: row => <StatusBadge tone={row.action === 'restore' ? 'ok' : 'bad'} label={row.action} />,
      mobileRole: 'metric',
    },
  ], [locale, t])

  const steps = useMemo<WizardStep[]>(() => [
    {
      id: 'archive',
      title: bi(locale, 'Choose account & archive', 'اختيار الحساب والأرشيف'),
      validate: () => Boolean(selectedUser && selectedArchive),
      content: (
        <div className="ds-form">
          <Field label={t('auth.usernameLabel')} required>
            {({ id }) => (
              <Combobox
                id={id}
                value={selectedUser}
                onChange={setSelectedUser}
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
                disabled={archives.length === 0}
                options={archives.map(a => ({ value: a.file, label: `${a.file} (${formatBytes(a.bytes, locale)})` }))}
              />
            )}
          </Field>
          <Field label={bi(locale, 'Restore destination', 'وجهة الاستعادة')}>
            {({ id }) => (
              <Select
                id={id}
                value={destinationMode}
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
          </div>
        </div>
      ),
    },
    {
      id: 'browse',
      title: bi(locale, 'Select files', 'اختيار الملفات'),
      validate: () => selectedPaths.length > 0,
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
      validate: () => Boolean(previewRevision),
      content: (
        <DataTable
          rows={previewRows}
          columns={previewColumns}
          getRowId={r => r.path}
          getRowLabel={r => r.path}
          searchable={false}
          emptyTitle={bi(locale, 'Preview pending', 'المعاينة قيد التحضير')}
          emptyDescription={bi(locale, 'Waiting for file restore preview.', 'بانتظار معاينة استعادة الملفات.')}
        />
      ),
    },
  ], [locale, t, accounts, selectedUser, archives, selectedArchive, destinationMode, submitting, entries, entryColumns, selectedPaths, previewRevision, previewRows, previewColumns])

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

      {error ? (
        <ErrorState message={error.message} unknownOutcome={error.unknownOutcome} onRetry={() => void loadAccounts()} />
      ) : loading ? (
        <Skeleton heightClass="h-72" />
      ) : (
        <Wizard
          steps={steps}
          preflightKey={`${selectedUser}:${selectedArchive}:${destinationMode}:${selectedPaths.join(',')}`}
          onPreflight={selectedPaths.length > 0 ? runPreflight : undefined}
          dryRunPlan={previewRows.slice(0, 8).map(r => `${r.action}: ${r.path} -> ${r.destination}`)}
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
