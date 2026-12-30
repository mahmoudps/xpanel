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
import { readableName } from '../../../lib/file-names.ts'
import { formatBytes, isolate } from '../../../lib/formatters.ts'
import {
  extractErrorInfo,
  formatCount,
  usePageIdentity,
  type WorkspacePageProps,
} from './shared.tsx'
import { translate } from '../../../lib/i18n.tsx'
import { reasonLabel } from '../../../lib/state-labels.ts'
import './messages.ts'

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
  /** The full archive a rejected differential was made against. */
  readonly base?: string | null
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
  const destinations: readonly { readonly value: RestoreDestination; readonly label: string }[] = [
    { value: 'new-folder', label: translate(locale, 'xwhmServer.restoreFiles.newXpanelrestoredFolderSafe') },
    { value: 'in-place', label: translate(locale, 'xwhmServer.restoreFiles.originalPathKeepExistingFiles') },
    { value: 'replace', label: translate(locale, 'xwhmServer.restoreFiles.originalPathReplaceExistingFiles') },
  ]
  const [restoring, setRestoring] = useState(false)
  const submitting = restoring || listing.pending
  const canRestore = Boolean(listing.data && preview && filesReady(preview, listing.data.archive, selectedPaths, destinationMode))
  const previewRows = preview?.rows ?? []

  const restoreJob = useJobRun()

  const setSelectedUser = (username: string) => {
    setUserChoice(username)
    setSelectedArchive('')
  }

  useEffect(() => {
    setSelectedPaths([])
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
    await listing.inspect(async signal => {
      const res = await apiPost<FileListing>(
        `/api/backups/files/${encodeURIComponent(selectedUser)}/browse`,
        { file: selectedArchive }, { signal },
      )
      if (!inspected(res.archive, selectedArchive) || res.archive.integrity !== 'verified' || !Array.isArray(res.entries)) {
        const why = reasonLabel(locale, res.archive?.reason) ?? translate(locale, 'xwhmServer.restoreFiles.archiveCouldNotVerified')
        throw new Error(res.archive?.base ? `${why} (${isolate(res.archive.base, locale)})` : why)
      }
      return res
    }, err => {
      const info = extractErrorInfo(err, locale)
      pushToast({ title: translate(locale, 'xwhmServer.restoreFiles.browseFailed'), description: info.message, tone: 'bad' })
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
        ? translate(locale, 'xwhmServer.restoreFiles.rowscountFilesReviewed', { rowsCount: formatCount(res.rows.length, locale) })
        : res.quota?.fits === false
          ? translate(locale, 'xwhmServer.common.notEnoughDiskQuota')
          : refused > 0
            ? translate(locale, 'xwhmServer.restoreFiles.refusedPathsRefused', { refused: formatCount(refused, locale) })
            : t('wizard.preflightWarning'),
    }
  }, [listing.data, selectedUser, selectedArchive, selectedPaths, destinationMode, locale, publish, t])

  const handleRestore = async () => {
    if (submitting || !canRestore || !preview) return
    setRestoring(true)
    try {
      const res = await restoreJob.follow<RestoreResult>(apiPost<JobStarted>(
        `/api/backups/files/${encodeURIComponent(selectedUser)}/restore`,
        { file: selectedArchive, paths: selectedPaths, destination: destinationMode, expectedRevision: preview.revision },
      ))
      if (!restoreVerified(res, preview)) throw new ApiError(200, t('states.unknownOutcomeBody'), { verificationRequired: true })
      const restored = formatCount(res.counts.restored, locale)
      const kept = formatCount(res.counts['skipped-exists'], locale)
      const message = translate(locale, 'xwhmServer.restoreFiles.restoredRestoredKeptKeptExisting', { restored, kept })
      pushToast({ title: message, tone: 'ok' })
    } catch (err) {
      const info = extractErrorInfo(err, locale)
      const review = info.unknownOutcome || (err instanceof ApiError && err.stateChanged)
      pushToast({ title: review ? t('states.unknownOutcomeTitle') : t('states.actionFailed', { action: t('xwhmServer.restoreFiles.restoreSelectedFiles') }), description: info.message, tone: review ? 'warn' : 'bad' })
    } finally {
      // The restore can change both quota and the destinations that existed during review.
      setSelectedPaths([])
      setRestoring(false)
    }
  }

  const entryColumns = useMemo<DataTableColumn<ArchiveEntry>[]>(() => [
    {
      id: 'select',
      header: translate(locale, 'xwhmServer.restoreFiles.include'),
      cell: row => (
        <Switch
          checked={selectedPaths.includes(row.path)}
          onCheckedChange={(checked) =>
            setSelectedPaths(prev => (checked ? [...prev, row.path] : prev.filter(p => p !== row.path)))
          }
          label={readableName(row.path)}
        />
      ),
      mobileRole: 'primary',
    },
    {
      id: 'bytes',
      header: translate(locale, 'xwhmServer.common.size'),
      cell: row => <span className="tabular-nums">{formatBytes(row.bytes, locale)}</span>,
      sortValue: row => row.bytes,
      numeric: true,
      mobileRole: 'metric',
    },
  ], [locale, selectedPaths])

  const previewColumns = useMemo<DataTableColumn<PreviewRow>[]>(() => [
    {
      id: 'path',
      header: translate(locale, 'xwhmServer.restoreFiles.sourcePath'),
      cell: row => <span className="font-mono text-[13px]"><Bdi>{readableName(row.path)}</Bdi></span>,
      mobileRole: 'primary',
    },
    {
      id: 'destination',
      header: translate(locale, 'xwhmServer.common.destination'),
      cell: row => <span className="font-mono text-[12px] text-text-2"><Bdi>{readableName(row.destination)}</Bdi></span>,
      mobileRole: 'secondary',
    },
    {
      id: 'action',
      header: t('common.status'),
      cell: row => {
        const refused = row.action !== 'restore'
        const keeping = !refused && row.exists === 'yes' && destinationMode !== 'replace'
        return <StatusBadge tone={refused ? 'bad' : keeping ? 'neutral' : 'info'} label={
          refused ? translate(locale, 'xwhmServer.restoreFiles.refused')
            : keeping ? translate(locale, 'xwhmServer.restoreFiles.keepExisting')
              : row.exists === 'yes' ? translate(locale, 'xwhmServer.restoreFiles.replace') : translate(locale, 'xwhmServer.common.restore')
        } />
      },
      mobileRole: 'metric',
    },
  ], [locale, t, destinationMode])

  const steps = useMemo<WizardStep[]>(() => [
    {
      id: 'archive',
      title: translate(locale, 'xwhmServer.restoreFiles.chooseAccountArchive'),
      blockedReason: entries.length || submitting ? undefined
        : translate(locale, 'xwhmServer.restoreFiles.browseArchiveLoadFilesFirst'),
      content: (
        <div className="ds-form">
          <div className="grid grid-cols-1 items-start gap-4 @min-[32rem]/wizard:grid-cols-2">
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
            <Field label={translate(locale, 'xwhmServer.common.backupArchive')} required>
              {({ id }) => (
                <Select
                  id={id}
                  value={selectedArchive}
                  onValueChange={setSelectedArchive}
                  disabled={submitting || archives.length === 0}
                  placeholder={translate(locale, 'xwhmServer.restoreAccounts.noArchivesFoundAccount')}
                  options={archives.map(a => ({ value: a.file, label: `${a.file} (${formatBytes(a.bytes, locale)})` }))}
                />
              )}
            </Field>
            <Field label={translate(locale, 'xwhmServer.restoreFiles.restoreDestination')}>
              {({ id }) => (
                <Select
                  id={id}
                  value={destinationMode}
                  disabled={submitting}
                  onValueChange={(val) => setDestinationMode(val as RestoreDestination)}
                  options={destinations}
                />
              )}
            </Field>
          </div>
          <div>
            <Button variant="secondary" loading={submitting} disabled={!selectedArchive} onClick={() => void browseArchive()}>
              {translate(locale, 'xwhmServer.restoreFiles.browseArchiveFiles')}
            </Button>
            {listing.data && (
              <p role="status" className="mt-2 text-[13px] text-text-2">
                {translate(locale, 'xwhmServer.restoreFiles.filesListedEntriescount', { entriesCount: formatCount(entries.length, locale) })}
              </p>
            )}
          </div>
        </div>
      ),
    },
    {
      id: 'browse',
      title: translate(locale, 'xwhmServer.restoreFiles.selectFiles'),
      blockedReason: selectedPaths.length ? undefined : translate(locale, 'xwhmServer.restoreFiles.selectLeastOneFile'),
      content: (
        <DataTable
          rows={entries}
          columns={entryColumns}
          getRowId={r => r.path}
          getRowLabel={r => readableName(r.path)}
          searchMatcher={(row, q) => readableName(row.path).toLowerCase().includes(q)}
          emptyTitle={translate(locale, 'xwhmServer.restoreFiles.noFilesLoaded')}
          emptyDescription={translate(locale, 'xwhmServer.restoreFiles.clickBrowseArchiveFilesPrevious')}
        />
      ),
    },
    {
      id: 'preview',
      title: translate(locale, 'xwhmServer.restoreFiles.dryrunPreviewRestore'),
      content: (
        <div className="space-y-4">
          {!canRestore && selectedPaths.length > 0 && (
            <Button onClick={refresh} disabled={submitting}>{translate(locale, 'xwhmServer.common.refreshPreview')}</Button>
          )}
          {selectedPaths.length > 0 && <DataTable
            rows={previewRows}
            columns={previewColumns}
            getRowId={r => r.path}
            getRowLabel={r => readableName(r.path)}
            searchable={false}
            emptyTitle={translate(locale, 'xwhmServer.restoreFiles.noCurrentPreview')}
            emptyDescription={translate(locale, 'xwhmServer.restoreFiles.reviewSelectedFilesBeforeRestoring')}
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
            { label: translate(locale, 'xwhmServer.restoreFiles.selectedFiles'), value: formatCount(selectedPaths.length, locale) },
            { label: translate(locale, 'xwhmServer.restoreFiles.mode'), value: destinations.find(destination => destination.value === destinationMode)?.label },
          ]}
          submitting={submitting}
          submitLabel={translate(locale, 'xwhmServer.restoreFiles.restoreSelectedFiles')}
          onSubmit={handleRestore}
        />
      )}
    </div>
  )
}
