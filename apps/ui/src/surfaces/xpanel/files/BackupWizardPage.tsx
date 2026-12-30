import {
  AlertTriangle,
  Archive,
  ArrowUp,
  CalendarClock,
  CheckCircle2,
  Download,
  FileDiff,
  Folder,
  File,
  Plus,
  RefreshCw,
  RotateCcw,
  Trash2,
} from 'lucide-react'
import { useId, useMemo, useState } from 'react'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { Card, CardBody, CardHeader } from '../../../components/Card.tsx'
import { ConfirmDialog } from '../../../components/ConfirmDialog.tsx'
import { CronBuilder } from '../../../components/CronBuilder.tsx'
import { CutNotice } from '../../../components/CutNotice.tsx'
import { DataTable, type DataTableColumn, type RowAction } from '../../../components/DataTable.tsx'
import { Drawer } from '../../../components/Drawer.tsx'
import { EmptyState } from '../../../components/EmptyState.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { Field } from '../../../components/Field.tsx'
import { LiveFormNotice } from '../../../components/LiveFormNotice.tsx'
import { LiveReadState } from '../../../components/LiveReadState.tsx'
import { PageHeader } from '../../../components/PageHeader.tsx'
import { Select } from '../../../components/Select.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { Tabs } from '../../../components/Tabs.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { Wizard, type WizardStep } from '../../../components/Wizard.tsx'
import { apiGet, apiPatch, apiPost } from '../../../lib/api-client.ts'
import { useJobRun, type JobStarted } from '../../../lib/jobs.ts'
import { JobProgress, RunningJobs } from '../../../components/ProgressMeter.tsx'
import { useAuth } from '../../../lib/auth-context.tsx'
import { readableName } from '../../../lib/file-names.ts'
import { formatBytes, formatDateTime, formatNumber } from '../../../lib/formatters.ts'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import { partialResult } from '../../../lib/partial-result.ts'
import {
  FilesCardLoading,
  FilesLoadError,
  FilesTableLoading,
  formatApiError,
  useFilePageMeta,
  type WorkspacePageProps,
} from './shared.tsx'
import { reasonLabel, stateLabel } from '../../../lib/state-labels.ts'
import type { LocaleCode } from '../../../lib/types.ts'
import { translate } from '../../../lib/i18n.tsx'
import './messages.ts'

/** `full` and `differential` come from an incremental schedule; a differential restores over its full. */
interface ArchiveChain {
  readonly kind?: 'standalone' | 'full' | 'differential'
  readonly base?: string | null
  /** Why the archive cannot be restored, when that is known. */
  readonly problem?: string | null
}

interface AccountBackupArchive extends ArchiveChain {
  readonly file: string
  readonly bytes: number
}

interface AccountBackupPreviewRow {
  readonly path: string
  readonly state: 'add' | 'replace' | 'keep' | 'preserve-mail'
  readonly archiveBytes: number | null
  readonly currentBytes: number | null
}

interface AccountBackupPreview {
  readonly file: string
  readonly bytes: number
  readonly revision: string
  readonly rows: readonly AccountBackupPreviewRow[]
  readonly truncated: boolean
  readonly counts: Readonly<Record<AccountBackupPreviewRow['state'], number>>
}

interface RestorationArchiveItem extends ArchiveChain {
  readonly file: string
  readonly bytes: number
  readonly createdAt: string
  readonly integrity: 'unverified' | 'rejected'
  readonly reason: string | null
}

interface RestorationBrowseView {
  readonly archive: {
    readonly file: string
    readonly integrity: 'verified' | 'rejected'
    readonly reason: string | null
    readonly bytes: number | null
    readonly sha256: string | null
  }
  readonly folder: string
  readonly entries: readonly { readonly path: string; readonly bytes: number }[]
}

interface RestorationPreviewView {
  readonly rows: readonly {
    readonly path: string
    readonly destination: string
    readonly bytes: number
    readonly action: 'restore' | 'refuse'
    readonly reason: string | null
    readonly exists: 'yes' | 'no' | 'unchecked'
  }[]
  readonly counts: { readonly restore: number; readonly present: number; readonly refused: number }
  readonly quota: { readonly limitMb: number | 'unlimited'; readonly plannedBytes: number; readonly fits: boolean }
  readonly writer: 'available' | 'unavailable'
  readonly revision: string
}

export interface RestorationResultView {
  readonly results: readonly {
    readonly path: string
    readonly destination: string
    readonly bytes: number
    readonly result: 'restored' | 'skipped-exists' | 'failed' | 'not-attempted'
    readonly reason: string | null
    readonly verificationRequired: boolean
  }[]
  readonly counts: {
    readonly restored: number
    readonly 'skipped-exists': number
    readonly failed: number
    readonly 'not-attempted': number
  }
  readonly complete: boolean
  readonly verificationRequired: boolean
}

const NOT_RESTORED = {
  reserved: 'xpanelFiles.backupWizard.trashNotRestored',
  'mail-preserved': 'xpanelFiles.backupWizard.mailKept',
  'readback-mismatch': 'xpanelFiles.backupWizard.differsFromArchive',
} as const

/** The chosen files that are not in the account now as the archive holds them. */
function notRestored({ results }: RestorationResultView) {
  return results.filter(({ result }) => result === 'failed' || result === 'not-attempted')
}

/** What a restore of chosen files did: amber, with each file it left out and why, unless all are there. */
export function RestoreOutcome({ result, locale, onContinue }: {
  readonly result: RestorationResultView
  readonly locale: LocaleCode
  readonly onContinue: () => void
}) {
  const { counts } = result
  const missing = notRestored(result)
  const Icon = missing.length > 0 ? AlertTriangle : CheckCircle2
  const why = (reason: string | null) => reason && reason in NOT_RESTORED
    ? translate(locale, NOT_RESTORED[reason as keyof typeof NOT_RESTORED])
    : translate(locale, 'xpanelFiles.backupWizard.notAttempted')
  return (
    <div className="space-y-4">
      <div className={`rounded-card border p-4 space-y-2 ${missing.length > 0 ? 'border-warn-line bg-warn-soft' : 'border-ok-line bg-ok-soft'}`}>
        <div role="status" className={`flex items-center gap-2 font-semibold text-[14px] ${missing.length > 0 ? 'text-warn' : 'text-ok'}`}>
          <Icon className="size-4 shrink-0" aria-hidden="true" />
          <span>
            {translate(locale, 'xpanelFiles.backupWizard.restoredRestoredCountsSkippedFailed', { restored: formatNumber(counts.restored, locale), counts: formatNumber(counts['skipped-exists'], locale), failed: formatNumber(missing.length, locale) })}
          </span>
        </div>
        {counts['not-attempted'] > 0 && (
          <Button variant="primary" size="sm" onClick={onContinue}>
            {translate(locale, 'xpanelFiles.backupWizard.continueRemainingFiles')}
          </Button>
        )}
      </div>
      {missing.length > 0 && (
        <DataTable
          rows={missing}
          columns={[
            {
              id: 'path',
              header: translate(locale, 'xpanelFiles.backupWizard.source'),
              mobileRole: 'primary',
              cell: row => <Bdi className="font-mono text-[12px]">{readableName(row.path)}</Bdi>,
            },
            {
              id: 'reason',
              header: translate(locale, 'xpanelFiles.backupWizard.reason'),
              mobileRole: 'metric',
              cell: row => why(row.reason),
            },
          ]}
          getRowId={row => row.path}
          searchable={false}
        />
      )}
    </div>
  )
}

interface WebsiteBackupView {
  readonly domains: readonly { readonly id: string; readonly name: string }[]
  readonly databases: readonly string[]
  readonly contactEmail: string
  readonly job: { readonly kind: string } | null
  /** What a restore replaced and could not put back, or was stopped before it could. */
  readonly recoveries: readonly {
    readonly id: string
    readonly createdAt: string
    readonly bytes: number
    readonly folders: readonly string[]
    readonly databases: readonly string[]
  }[]
  readonly available: boolean
  readonly reason: string | null
  readonly selected: {
    readonly domainId: string
    readonly estimateBytes: number | null
    readonly remainingBytes: number | null
    readonly fits: boolean | null
    readonly backups: readonly {
      readonly id: string
      readonly createdAt: string
      readonly bytes: number
      readonly databases: readonly string[]
    }[]
  } | null
}

/** The scheduled job runs the account backup through the account CLI API, as "Create backup" does. */
const BACKUP_SCHEDULE_COMMAND = '/opt/xpanel/bin/xuapi backups create'
const BACKUP_SCHEDULE_COMMENT = 'xpanel backup schedule'

interface CronListView {
  readonly revision: string
  readonly jobs: readonly {
    readonly id: string
    readonly schedule: string
    readonly command: string
    readonly comment: string
    readonly enabled: boolean
  }[]
}

function ArchiveChainNote({ archive, locale }: { readonly archive: ArchiveChain; readonly locale: LocaleCode }) {
  if (archive.kind !== 'full' && archive.kind !== 'differential') return null
  return (
    <span className="block text-[12px] text-muted">
      {stateLabel(locale, archive.kind)}
      {archive.base ? (
        <>
          {' · '}
          {translate(locale, 'xpanelFiles.backupWizard.restoresOver')} <Bdi className="font-mono">{archive.base}</Bdi>
        </>
      ) : null}
      {archive.problem ? <span className="block text-bad">{stateLabel(locale, archive.problem)}</span> : null}
    </span>
  )
}

function parseArchiveTimestamp(file: string): string | null {
  const match = /-([0-9]{4})([0-9]{2})([0-9]{2})T([0-9]{2})([0-9]{2})([0-9]{2})Z/.exec(file)
  if (!match) return null
  return `${match[1]}-${match[2]}-${match[3]}T${match[4]}:${match[5]}:${match[6]}Z`
}

export function BackupWizardPage(props: WorkspacePageProps) {
  const { locale, t, pageTitle, capabilityState, breadcrumbs } = useFilePageMeta(props)
  const { principal, me } = useAuth()
  const canRestoreFiles = me?.disabledFeatures?.includes('file-restoration') === false
  const canRestoreAccount = me?.disabledFeatures?.includes('backup-restoration') === false
  const canBackUpSites = me?.disabledFeatures?.includes('website-backups') === false
  const canSchedule = me?.disabledFeatures?.includes('cron-jobs') === false
  const { pushToast } = useToast()

  const username = principal?.username ?? ''
  const [tab, setTab] = useState(canRestoreFiles ? 'partial-restore' : 'archives')
  // The archives and schedule tabs load the first time they are opened.
  const [archivesOpened, setArchivesOpened] = useState(!canRestoreFiles)
  const [scheduleOpened, setScheduleOpened] = useState(false)
  const selectTab = (next: string) => {
    setTab(next)
    if (next === 'archives') setArchivesOpened(true)
    if (next === 'schedule') setScheduleOpened(true)
  }

  // Partial Restore Wizard State (/api/account/file-restoration)
  const {
    data: restoreData,
    loading: loadingRestoreList,
    error: restoreLoadError,
    reload: loadRestoreArchives,
  } = useLiveResource(
    async signal => canRestoreFiles ? apiGet<{ archives: RestorationArchiveItem[] }>('/api/account/file-restoration', { signal }) : null,
    { topics: ['state', 'job'], deps: [canRestoreFiles] },
  )
  const restoreArchives = useMemo<readonly RestorationArchiveItem[]>(() => restoreData?.archives ?? [], [restoreData])
  const restoreListError = useMemo(
    () => (restoreLoadError ? formatApiError(restoreLoadError, locale) : null),
    [restoreLoadError, locale],
  )
  const [openedArchive, setOpenedArchive] = useState<RestorationBrowseView | null>(null)
  const [browseDir, setBrowseDir] = useState('')
  const [selectedPaths, setSelectedPaths] = useState<ReadonlySet<string>>(() => new Set())
  const [restoreDestMode, setRestoreDestMode] = useState<'new-folder' | 'in-place' | 'replace'>('new-folder')
  const [restorePreview, setRestorePreview] = useState<RestorationPreviewView | null>(null)
  const [restoreResult, setRestoreResult] = useState<RestorationResultView | null>(null)
  const [wizardBusy, setWizardBusy] = useState(false)
  const [wizardError, setWizardError] = useState<string | null>(null)

  // Account Archives State (/api/account/backups)
  const {
    data: archivesData,
    loading: loadingArchives,
    error: archivesLoadError,
    reload: loadAccountArchives,
  } = useLiveResource(async (signal) => {
    if (!archivesOpened) return null
    const res = await apiGet<{ backups: AccountBackupArchive[] }>('/api/account/backups', { signal })
    return [...res.backups].sort((a, b) => b.file.localeCompare(a.file))
  }, { topics: ['state', 'job'], deps: [archivesOpened] })
  const accountArchives = useMemo<readonly AccountBackupArchive[]>(() => archivesData ?? [], [archivesData])
  const archivesError = useMemo(
    () => (archivesLoadError ? formatApiError(archivesLoadError, locale) : null),
    [archivesLoadError, locale],
  )
  const [creatingBackup, setCreatingBackup] = useState(false)
  const backupJob = useJobRun()
  const restoreJob = useJobRun()
  const [websiteDeleteId, setWebsiteDeleteId] = useState<string | null>(null)
  const [recovery, setRecovery] = useState<{ readonly op: 'recover' | 'discard'; readonly id: string } | null>(null)
  const [diffDrawerArchive, setDiffDrawerArchive] = useState<string | null>(null)
  const [diffLoading, setDiffLoading] = useState(false)
  const [diffPreview, setDiffPreview] = useState<AccountBackupPreview | null>(null)
  const [diffError, setDiffError] = useState<string | null>(null)
  const [fullRestoreTarget, setFullRestoreTarget] = useState<AccountBackupPreview | null>(null)

  // Website Backups & Cron Backup Schedule State
  const [websiteDomainChoice, setWebsiteDomainId] = useState('')
  const {
    data: scheduleData,
    loading: loadingWebsite,
    reload: loadWebsiteAndSchedule,
  } = useLiveResource(async (signal) => {
    if (!scheduleOpened) return null
    const siteView = (id: string) =>
      apiGet<WebsiteBackupView>(
        id ? `/api/account/website-backups?domainId=${encodeURIComponent(id)}` : '/api/account/website-backups',
        { signal },
      )
    const sites = async () => {
      const view = await siteView(websiteDomainChoice)
      // Before a choice the first site is shown, so its backups are read too.
      const firstSite = websiteDomainChoice ? '' : (view.domains[0]?.id ?? '')
      return firstSite ? siteView(firstSite) : view
    }
    const [webRes, cronRes] = await Promise.allSettled([
      canBackUpSites ? sites() : null,
      canSchedule ? apiGet<CronListView>('/api/account/cron', { signal }) : null,
    ])
    return {
      websiteView: webRes.status === 'fulfilled' ? webRes.value : null,
      websiteFailure: webRes.status === 'rejected' ? (webRes.reason as unknown) : null,
      cron: cronRes.status === 'fulfilled' ? cronRes.value : null,
      cronFailure: cronRes.status === 'rejected' ? (cronRes.reason as unknown) : null,
    }
  }, { topics: ['state', 'job'], deps: [scheduleOpened, websiteDomainChoice, canSchedule, canBackUpSites] })
  const websiteView = scheduleData?.websiteView ?? null
  const websiteError = scheduleData?.websiteFailure ? formatApiError(scheduleData.websiteFailure, locale) : null
  const cronError = scheduleData?.cronFailure ? formatApiError(scheduleData.cronFailure, locale) : null
  // The server keeps ten of a site, so the list shows them all.
  const snapshots = websiteView?.selected?.backups ?? []
  // The copy of a restore that runs now is still in use.
  const recoveries = websiteView && !websiteView.job ? websiteView.recoveries : []
  const websiteDomainFieldId = useId()
  const websiteDomainId = websiteDomainChoice || (websiteView?.domains[0]?.id ?? '')
  const backupCron = useMemo(() => {
    const cron = scheduleData?.cron
    if (!cron) return null
    const matched = cron.jobs.find(j => j.comment === BACKUP_SCHEDULE_COMMENT)
    return { revision: cron.revision, job: matched ? { id: matched.id, schedule: matched.schedule } : null }
  }, [scheduleData])
  const existingBackupCron = backupCron?.job ?? null
  const savedSchedule = useMemo(
    () => (backupCron ? { schedule: backupCron.job?.schedule ?? '0 2 * * *', revision: backupCron.revision } : null),
    [backupCron],
  )
  const scheduleForm = useLiveForm(savedSchedule, { schedule: '0 2 * * *', revision: '' })
  const backupScheduleExpr = scheduleForm.values.schedule
  const setBackupScheduleExpr = (value: string) => scheduleForm.set('schedule', value)
  const cronRev = scheduleForm.values.revision || null
  const [scheduleBusy, setScheduleBusy] = useState(false)
  const [scheduleError, setScheduleError] = useState<string | null>(null)

  const handleOpenArchiveForBrowse = async (file: string) => {
    if (wizardBusy) return
    setWizardBusy(true)
    setWizardError(null)
    try {
      const res = await apiPost<RestorationBrowseView>('/api/account/file-restoration/browse', { file })
      setOpenedArchive(res)
      setBrowseDir('')
      setSelectedPaths(new Set())
      setRestorePreview(null)
      setRestoreResult(null)
      if (res.archive.integrity !== 'verified') {
        setWizardError(reasonLabel(locale, res.archive.reason) ?? translate(locale, 'xpanelFiles.backupWizard.openVerifiedBackupArchiveBefore'))
        return
      }
      pushToast({
        title: translate(locale, 'xpanelFiles.backupWizard.archiveOpened'),
        description: file,
        tone: 'ok',
      })
    } catch (err) {
      setWizardError(formatApiError(err, locale).message)
    } finally {
      setWizardBusy(false)
    }
  }

  const handlePreviewPartialRestore = async () => {
    if (!openedArchive || selectedPaths.size === 0 || wizardBusy) return
    setWizardBusy(true)
    setWizardError(null)
    try {
      const res = await apiPost<RestorationPreviewView>('/api/account/file-restoration/preview', {
        file: openedArchive.archive.file,
        paths: [...selectedPaths].sort(),
        destination: restoreDestMode,
      })
      setRestorePreview(res)
      setRestoreResult(null)
    } catch (err) {
      setWizardError(formatApiError(err, locale).message)
    } finally {
      setWizardBusy(false)
    }
  }

  const handleExecutePartialRestore = async () => {
    if (!openedArchive || !restorePreview || selectedPaths.size === 0 || wizardBusy) return
    setWizardBusy(true)
    setWizardError(null)
    try {
      const res = await restoreJob.follow<RestorationResultView>(apiPost<JobStarted>('/api/account/file-restoration/restore', {
        file: openedArchive.archive.file,
        paths: [...selectedPaths].sort(),
        destination: restoreDestMode,
        expectedRevision: restorePreview.revision,
      }))
      setRestoreResult(res)
      pushToast(partialResult(locale, {
        title: translate(locale, 'xpanelFiles.backupWizard.partialRestoreCompleted'),
        description: translate(locale, 'xpanelFiles.backupWizard.restoredRestoredCountsSkipped', { restored: formatNumber(res.counts.restored, locale), counts: formatNumber(res.counts['skipped-exists'], locale) }),
        failed: notRestored(res).map(({ path }) => readableName(path)),
      }))
    } catch (err) {
      setWizardError(formatApiError(err, locale).message)
    } finally {
      setWizardBusy(false)
    }
  }

  const visibleArchiveEntries = useMemo(() => {
    if (!openedArchive || openedArchive.archive.integrity !== 'verified') return []
    const prefix = browseDir ? `${browseDir}/` : ''
    const map = new Map<string, { name: string; path: string; folder: boolean; bytes: number; count: number }>()
    for (const entry of openedArchive.entries) {
      if (!entry.path.startsWith(prefix)) continue
      const rest = entry.path.slice(prefix.length)
      const slash = rest.indexOf('/')
      const name = slash < 0 ? rest : rest.slice(0, slash)
      const full = `${prefix}${name}`
      const existing = map.get(name) ?? { name, path: full, folder: slash >= 0, bytes: 0, count: 0 }
      existing.bytes += entry.bytes
      existing.count += 1
      map.set(name, existing)
    }
    return [...map.values()].sort((a, b) => (a.folder !== b.folder ? (a.folder ? -1 : 1) : a.name.localeCompare(b.name)))
  }, [openedArchive, browseDir])

  const handleCreateAccountBackup = async () => {
    setCreatingBackup(true)
    try {
      const res = await backupJob.follow<{ backup: AccountBackupArchive }>(apiPost<JobStarted>('/api/account/backups', {}))
      await loadAccountArchives()
      pushToast({
        title: translate(locale, 'xpanelFiles.backupWizard.backupArchiveCreated'),
        description: `${res.backup.file} (${formatBytes(res.backup.bytes, locale)})`,
        tone: 'ok',
      })
    } catch (err) {
      pushToast({ title: formatApiError(err, locale).message, tone: 'bad' })
    } finally {
      setCreatingBackup(false)
    }
  }

  const handleOpenArchiveDiff = async (file: string) => {
    setDiffDrawerArchive(file)
    setDiffLoading(true)
    setDiffPreview(null)
    setDiffError(null)
    try {
      const res = await apiPost<{ preview: AccountBackupPreview }>(
        `/api/account/backups/${encodeURIComponent(file)}/preview`,
        {},
      )
      setDiffPreview(res.preview)
    } catch (err) {
      setDiffError(formatApiError(err, locale).message)
    } finally {
      setDiffLoading(false)
    }
  }

  const handleConfirmFullRestore = async () => {
    if (!fullRestoreTarget || !username) return
    // A refusal before the restore starts stays in the dialog; the restore itself runs as a job.
    const started = apiPost<JobStarted>(`/api/account/backups/${encodeURIComponent(fullRestoreTarget.file)}/restore`, {
      expectedRevision: fullRestoreTarget.revision,
    })
    await started
    setDiffDrawerArchive(null)
    void restoreJob.follow(started).then(async () => {
      await loadAccountArchives()
      pushToast({
        title: translate(locale, 'xpanelFiles.backupWizard.homeFilesRestored'),
        description: translate(locale, 'xpanelFiles.backupWizard.separateRecoveryArchiveRetainedBefore'),
        tone: 'ok',
      })
    }, (err: unknown) => {
      pushToast({ title: formatApiError(err, locale).message, tone: 'bad' })
    })
  }

  const handleSaveBackupSchedule = async () => {
    if (!cronRev || scheduleBusy) return
    setScheduleBusy(true)
    setScheduleError(null)
    try {
      const job = { schedule: backupScheduleExpr, command: BACKUP_SCHEDULE_COMMAND, enabled: true }
      if (existingBackupCron) {
        await apiPatch(`/api/account/cron/${encodeURIComponent(existingBackupCron.id)}`, job)
      } else {
        await apiPost('/api/account/cron', { ...job, expectedRevision: scheduleForm.values.revision, comment: BACKUP_SCHEDULE_COMMENT })
      }
      scheduleForm.markSaved()
      await loadWebsiteAndSchedule()
      pushToast({ title: translate(locale, 'xpanelFiles.backupWizard.backupScheduleSaved'), tone: 'ok' })
    } catch (err) {
      setScheduleError(formatApiError(err, locale).message)
    } finally {
      setScheduleBusy(false)
    }
  }

  const destinations = useMemo(() => [
    { value: 'new-folder', label: translate(locale, 'xpanelFiles.backupWizard.extractNewXpanelrestoredFolderSafest') },
    { value: 'in-place', label: translate(locale, 'xpanelFiles.backupWizard.originalLocationSkipExistingFiles') },
    { value: 'replace', label: translate(locale, 'xpanelFiles.backupWizard.originalLocationReplaceExistingFiles') },
  ], [locale])

  const wizardSteps = useMemo<WizardStep[]>(() => [
    {
      id: 'archive',
      title: translate(locale, 'xpanelFiles.backupWizard.selectBackup'),
      description: translate(locale, 'xpanelFiles.backupWizard.chooseServerBackupArchiveBrowse'),
      validate: () => {
        if (!openedArchive || openedArchive.archive.integrity !== 'verified') {
          setWizardError(translate(locale, 'xpanelFiles.backupWizard.openVerifiedBackupArchiveBefore'))
          return false
        }
        return true
      },
      content: (
        <div className="space-y-4">
          {loadingRestoreList ? (
            <FilesTableLoading rows={4} columns={4} />
          ) : restoreListError ? (
            <FilesLoadError error={restoreListError} onRetry={loadRestoreArchives} />
          ) : (
            <DataTable
              rows={restoreArchives}
              columns={[
                {
                  id: 'file',
                  header: translate(locale, 'xpanelFiles.backupWizard.archive'),
                  sortValue: row => row.file,
                  mobileRole: 'primary',
                  cell: row => (
                    <div className="space-y-0.5">
                      <Bdi className="font-mono text-[13px] font-semibold text-text block">{row.file}</Bdi>
                      <Bdi className="text-[12px] text-muted tabular-nums" data-ds-ts="true">
                        {formatDateTime(row.createdAt, locale)}
                      </Bdi>
                      <ArchiveChainNote archive={{ ...row, problem: row.reason }} locale={locale} />
                    </div>
                  ),
                },
                {
                  id: 'bytes',
                  header: translate(locale, 'xpanelFiles.common.size'),
                  sortValue: row => row.bytes,
                  align: 'end',
                  numeric: true,
                  mobileRole: 'metric',
                  cell: row => <Bdi className="tabular-nums text-[13px]">{formatBytes(row.bytes, locale)}</Bdi>,
                },
                {
                  id: 'status',
                  header: t('common.status'),
                  cell: row => (
                    <StatusBadge
                      tone={openedArchive?.archive.file === row.file ? 'ok' : row.integrity === 'rejected' ? 'bad' : 'info'}
                      label={
                        openedArchive?.archive.file === row.file
                          ? translate(locale, 'xpanelFiles.backupWizard.opened')
                          : row.integrity === 'rejected'
                            ? translate(locale, 'xpanelFiles.backupWizard.rejected')
                            : translate(locale, 'xpanelFiles.backupWizard.readyOpen')
                      }
                    />
                  ),
                },
              ]}
              rowActions={[
                {
                  id: 'open',
                  action: row => (
                    <Button
                      variant={openedArchive?.archive.file === row.file ? 'primary' : 'secondary'}
                      size="sm"
                      loading={wizardBusy && openedArchive?.archive.file === row.file}
                      disabled={wizardBusy || row.integrity === 'rejected'}
                      onClick={() => {
                        void handleOpenArchiveForBrowse(row.file)
                      }}
                    >
                      {translate(locale, 'xpanelFiles.backupWizard.openArchive')}
                    </Button>
                  ),
                },
              ]}
              getRowId={row => row.file}
              getRowLabel={row => row.file}
              searchable={false}
              pageSize={10}
              emptyTitle={translate(locale, 'xpanelFiles.backupWizard.noServerBackupArchivesFound')}
              emptyDescription={translate(locale, 'xpanelFiles.backupWizard.createAccountArchiveAccountArchives')}
            />
          )}
          {wizardError && <ErrorState message={wizardError} />}
        </div>
      ),
    },
    {
      id: 'files',
      title: translate(locale, 'xpanelFiles.backupWizard.selectFiles'),
      description: translate(locale, 'xpanelFiles.backupWizard.browseInsideVerifiedArchiveSelect'),
      validate: () => {
        if (selectedPaths.size === 0) {
          setWizardError(translate(locale, 'xpanelFiles.backupWizard.selectLeastOneFileFolder'))
          return false
        }
        return true
      },
      content: (
        <div className="space-y-4">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <div className="flex items-center gap-2">
              <Button
                variant="secondary"
                size="sm"
                leadingIcon={<ArrowUp className="size-3.5" />}
                disabled={!browseDir}
                onClick={() => {
                  const idx = browseDir.lastIndexOf('/')
                  setBrowseDir(idx < 0 ? '' : browseDir.slice(0, idx))
                }}
              >
                {translate(locale, 'xpanelFiles.common.up')}
              </Button>
              <Bdi className="font-mono text-[13px] text-text-2">{`/${readableName(browseDir)}`}</Bdi>
            </div>
            <span className="text-[12px] text-muted tabular-nums">
              {translate(locale, 'xpanelFiles.backupWizard.selectedpathscount500Selected', { selectedPathsCount: formatNumber(selectedPaths.size, locale) })}
            </span>
          </div>

          <DataTable
            key={browseDir}
            rows={visibleArchiveEntries}
            columns={[
              {
                id: 'pick',
                header: translate(locale, 'xpanelFiles.backupWizard.pick'),
                className: 'sm:w-12',
                mobileRole: 'metric',
                cell: item => (
                  <label className="ds-table-check">
                    <input
                      type="checkbox"
                      checked={selectedPaths.has(item.path)}
                      aria-label={readableName(item.path)}
                      onChange={(e) => {
                        const picked = e.target.checked
                        setSelectedPaths((prev) => {
                          const next = new Set(prev)
                          if (picked && next.size < 500) next.add(item.path)
                          else next.delete(item.path)
                          return next
                        })
                        setRestorePreview(null)
                      }}
                      className="size-4 accent-accent cursor-pointer"
                    />
                  </label>
                ),
              },
              {
                id: 'entry',
                header: translate(locale, 'xpanelFiles.backupWizard.entry'),
                mobileRole: 'primary',
                cell: item => item.folder ? (
                  <button
                    type="button"
                    onClick={() => setBrowseDir(item.path)}
                    className="inline-flex items-center gap-2 font-mono text-[13px] font-semibold text-accent hover:underline cursor-pointer min-h-[44px] sm:min-h-0"
                  >
                    <Folder className="size-4 shrink-0" aria-hidden="true" />
                    <Bdi>{`${readableName(item.name)}/`}</Bdi>
                  </button>
                ) : (
                  <span className="inline-flex items-center gap-2 font-mono text-[13px] text-text">
                    <File className="size-4 shrink-0 text-muted" aria-hidden="true" />
                    <Bdi>{readableName(item.name)}</Bdi>
                  </span>
                ),
              },
              {
                id: 'bytes',
                header: translate(locale, 'xpanelFiles.common.size'),
                align: 'end',
                numeric: true,
                mobileRole: 'secondary',
                cell: item => <Bdi className="text-[13px] text-text-2">{formatBytes(item.bytes, locale)}</Bdi>,
              },
            ]}
            getRowId={item => item.path}
            searchable={false}
            emptyTitle={translate(locale, 'xpanelFiles.backupWizard.noEntriesFolder')}
          />

          <Field label={translate(locale, 'xpanelFiles.backupWizard.restoreDestination')}>
            {({ id }) => (
              <Select
                id={id}
                value={restoreDestMode}
                onValueChange={(val) => {
                  setRestoreDestMode(val as 'new-folder' | 'in-place' | 'replace')
                  setRestorePreview(null)
                }}
                options={destinations}
              />
            )}
          </Field>

          {wizardError && <ErrorState message={wizardError} />}
        </div>
      ),
    },
    {
      id: 'review',
      title: translate(locale, 'xpanelFiles.backupWizard.reviewPlan'),
      description: translate(locale, 'xpanelFiles.backupWizard.verifyQuotaFitPlannedFile'),
      content: (
        <div className="space-y-4">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <Button
              variant="secondary"
              size="sm"
              loading={wizardBusy}
              onClick={() => {
                void handlePreviewPartialRestore()
              }}
            >
              {translate(locale, 'xpanelFiles.backupWizard.computeRestorePreview')}
            </Button>
            {restorePreview && (
              <StatusBadge
                tone={restorePreview.quota.fits && restorePreview.writer === 'available' ? 'ok' : 'bad'}
                label={
                  !restorePreview.quota.fits
                    ? translate(locale, 'xpanelFiles.backupWizard.exceedsDiskQuota')
                    : restorePreview.writer !== 'available'
                      ? translate(locale, 'xpanelFiles.backupWizard.writerUnavailable')
                      : translate(locale, 'xpanelFiles.backupWizard.restoreReadyRestore', { restore: formatNumber(restorePreview.counts.restore, locale) })
                }
              />
            )}
          </div>

          {restorePreview && (
            <>
              <DataTable
                rows={restorePreview.rows}
                columns={[
                  {
                    id: 'source',
                    header: translate(locale, 'xpanelFiles.backupWizard.source'),
                    mobileRole: 'primary',
                    cell: row => <Bdi className="font-mono text-[12px]">{readableName(row.path)}</Bdi>,
                  },
                  {
                    id: 'destination',
                    header: translate(locale, 'xpanelFiles.backupWizard.destination'),
                    mobileRole: 'secondary',
                    cell: row => <Bdi className="font-mono text-[12px] text-muted">{row.destination}</Bdi>,
                  },
                  {
                    id: 'action',
                    header: translate(locale, 'xpanelFiles.backupWizard.action'),
                    mobileRole: 'metric',
                    cell: row => (
                      <StatusBadge
                        tone={row.action === 'refuse' ? 'bad' : row.exists === 'yes' ? 'warn' : 'ok'}
                        label={row.action === 'refuse' ? translate(locale, row.reason === 'reserved' ? 'xpanelFiles.backupWizard.trashNotRestored' : 'xpanelFiles.backupWizard.mailKept') : row.exists === 'yes' ? translate(locale, 'xpanelFiles.backupWizard.existing') : translate(locale, 'xpanelFiles.common.restore')}
                      />
                    ),
                  },
                ]}
                getRowId={row => row.path}
                searchable={false}
              />

              {restoreDestMode === 'replace' && (
                <p className="text-[13px] leading-[20px] text-warn">
                  {translate(locale, 'xpanelFiles.backupWizard.existingFilesReplacedCopiesArchive')}
                </p>
              )}
            </>
          )}

          {restoreResult && (
            <RestoreOutcome result={restoreResult} locale={locale} onContinue={() => { void handleExecutePartialRestore() }} />
          )}

          {wizardError && <ErrorState message={wizardError} />}
        </div>
      ),
    },
  ], [
    locale,
    t,
    openedArchive,
    loadingRestoreList,
    restoreListError,
    restoreArchives,
    wizardBusy,
    wizardError,
    loadRestoreArchives,
    browseDir,
    visibleArchiveEntries,
    selectedPaths,
    destinations,
    restoreDestMode,
    restorePreview,
    restoreResult,
  ])

  const archiveColumns = useMemo<DataTableColumn<AccountBackupArchive>[]>(() => [
    {
      id: 'file',
      header: translate(locale, 'xpanelFiles.backupWizard.archiveFile'),
      sortValue: row => row.file,
      mobileRole: 'primary',
      cell: row => {
        const ts = parseArchiveTimestamp(row.file)
        return (
          <div className="space-y-0.5">
            <Bdi className="font-mono text-[13px] font-semibold text-text block">{row.file}</Bdi>
            {ts && (
              <Bdi className="text-[12px] text-muted tabular-nums" data-ds-ts="true">
                {formatDateTime(ts, locale)}
              </Bdi>
            )}
            <ArchiveChainNote archive={row} locale={locale} />
          </div>
        )
      },
    },
    {
      id: 'bytes',
      header: translate(locale, 'xpanelFiles.common.size'),
      sortValue: row => row.bytes,
      align: 'end',
      numeric: true,
      mobileRole: 'metric',
      cell: row => <Bdi className="tabular-nums text-[13px]">{formatBytes(row.bytes, locale)}</Bdi>,
    },
  ], [locale])

  const archiveActions = useMemo<readonly RowAction<AccountBackupArchive>[]>(() => [
    {
      id: 'download',
      action: row => (
        <a
          href={`/api/account/backups/${encodeURIComponent(row.file)}/download`}
          download={row.file}
          className="ds-btn ds-btn--secondary ds-btn--sm"
        >
          <Download className="size-3.5" aria-hidden="true" />
          <span>{translate(locale, 'xpanelFiles.common.download')}</span>
        </a>
      ),
    },
    {
      id: 'compare',
      action: row => canRestoreAccount && (
        <Button
          variant="ghost"
          size="sm"
          leadingIcon={<FileDiff className="size-3.5" />}
          onClick={() => {
            void handleOpenArchiveDiff(row.file)
          }}
        >
          {translate(locale, 'xpanelFiles.backupWizard.compareRestore')}
        </Button>
      ),
    },
  ], [locale, canRestoreAccount])

  return (
    <div className="space-y-4">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={<LiveReadState state={capabilityState} />}
        primaryAction={{
          label: creatingBackup ? translate(locale, 'xpanelFiles.backupWizard.backingUp') : translate(locale, 'xpanelFiles.backupWizard.backUpNow'),
          icon: <Plus className="size-4" />,
          disabled: creatingBackup,
          onClick: () => { void handleCreateAccountBackup() },
        }}
        secondaryActions={[
          {
            id: 'refresh',
            label: t('common.refresh'),
            icon: <RefreshCw className="size-4" />,
            onSelect: () => {
              if (tab === 'archives') void loadAccountArchives()
              else if (tab === 'schedule') void loadWebsiteAndSchedule()
              else void loadRestoreArchives()
            },
          },
        ]}
      />
      {backupJob.job && <JobProgress job={backupJob.job} />}
      {restoreJob.job && <JobProgress job={restoreJob.job} />}
      <RunningJobs kindPrefix="backup." except={backupJob.job?.id} />
      <RunningJobs kindPrefix="restore." except={restoreJob.job?.id} />

      <Tabs
        value={tab}
        onValueChange={selectTab}
        items={[
          {
            value: 'partial-restore',
            label: translate(locale, 'xpanelFiles.backupWizard.partialRestoreWizard'),
            content: (
              <Wizard
                steps={wizardSteps}
                summaryItems={[
                  {
                    label: translate(locale, 'xpanelFiles.backupWizard.selectedArchive'),
                    value: openedArchive ? <Bdi className="font-mono text-[12px]">{openedArchive.archive.file}</Bdi> : '—',
                  },
                  {
                    label: translate(locale, 'xpanelFiles.backupWizard.selectedPaths'),
                    value: <Bdi className="tabular-nums">{formatNumber(selectedPaths.size, locale)}</Bdi>,
                  },
                  {
                    label: translate(locale, 'xpanelFiles.backupWizard.destinationMode'),
                    value: destinations.find(option => option.value === restoreDestMode)?.label,
                  },
                  {
                    label: translate(locale, 'xpanelFiles.backupWizard.mailboxSettings'),
                    value: <StatusBadge tone="ok" label={translate(locale, 'xpanelFiles.backupWizard.preservedSeparately')} />,
                  },
                ]}
                dryRunPlan={
                  restorePreview
                    ? [
                        translate(locale, 'xpanelFiles.backupWizard.filesRestoreRestore', { restore: formatNumber(restorePreview.counts.restore, locale) }),
                        translate(locale, 'xpanelFiles.backupWizard.alreadyPresentPresent', { present: formatNumber(restorePreview.counts.present, locale) }),
                        translate(locale, 'xpanelFiles.backupWizard.plannedSizePlannedbytes', { plannedBytes: formatBytes(restorePreview.quota.plannedBytes, locale) }),
                      ]
                    : undefined
                }
                submitLabel={translate(locale, 'xpanelFiles.backupWizard.restoreSelectedFiles')}
                submitting={wizardBusy}
                onSubmit={() => {
                  if (!restorePreview) {
                    return handlePreviewPartialRestore()
                  }
                  return handleExecutePartialRestore()
                }}
              />
            ),
          },
          {
            value: 'archives',
            label: translate(locale, 'xpanelFiles.backupWizard.accountArchives'),
            content: loadingArchives ? (
              <FilesTableLoading rows={4} columns={3} />
            ) : archivesError ? (
              <FilesLoadError error={archivesError} onRetry={loadAccountArchives} />
            ) : (
              <DataTable
                rows={accountArchives}
                columns={archiveColumns}
                rowActions={archiveActions}
                getRowId={row => row.file}
                getRowLabel={row => row.file}
                searchable
                searchPlaceholder={translate(locale, 'xpanelFiles.backupWizard.filterArchives')}
                searchMatcher={(row, q) => row.file.toLowerCase().includes(q)}
                pageSize={25}
                emptyTitle={translate(locale, 'xpanelFiles.backupWizard.noAccountBackupArchivesYet')}
                emptyDescription={translate(locale, 'xpanelFiles.backupWizard.createFullHomefileArchiveUp')}
                emptyAction={
                  <Button variant="primary" size="sm" loading={creatingBackup} onClick={() => { void handleCreateAccountBackup() }}>
                    {translate(locale, 'xpanelFiles.backupWizard.backUpNow')}
                  </Button>
                }
              />
            ),
          },
          {
            value: 'schedule',
            label: canBackUpSites && canSchedule
              ? translate(locale, 'xpanelFiles.backupWizard.websiteBackupsSchedule')
              : canSchedule ? translate(locale, 'xpanelFiles.backupWizard.backupSchedule') : translate(locale, 'xpanelFiles.backupWizard.websiteBackups'),
            content: loadingWebsite ? (
              <FilesCardLoading lines={5} />
            ) : (
              // Beside each other only where a snapshot and its three buttons fit on one line.
              <div className="grid items-start gap-6 @min-[70rem]/page:grid-cols-[minmax(0,5fr)_minmax(0,7fr)] [&>:only-child]:col-span-full">
                {canSchedule && <Card>
                  <CardHeader
                    title={translate(locale, 'xpanelFiles.backupWizard.backupSchedule')}
                    subtitle={translate(locale, 'xpanelFiles.backupWizard.createAccountArchiveScheduleCreate')}
                    actions={
                      existingBackupCron ? (
                        <StatusBadge tone="ok" label={translate(locale, 'xpanelFiles.backupWizard.scheduled')} icon={<CalendarClock className="size-3.5" />} />
                      ) : undefined
                    }
                  />
                  <CardBody className="space-y-4">
                    {cronError ? (
                      <FilesLoadError error={cronError} onRetry={loadWebsiteAndSchedule} />
                    ) : (
                      <>
                        <LiveFormNotice form={scheduleForm} />
                        <CronBuilder
                          value={backupScheduleExpr}
                          onChange={setBackupScheduleExpr}
                          disabled={!cronRev || scheduleBusy}
                        />
                        {scheduleError && <ErrorState message={scheduleError} />}
                        <div className="flex justify-end">
                          <Button
                            variant="primary"
                            loading={scheduleBusy}
                            disabled={!cronRev || scheduleBusy}
                            onClick={() => {
                              void handleSaveBackupSchedule()
                            }}
                          >
                            {translate(locale, 'xpanelFiles.backupWizard.saveSchedule')}
                          </Button>
                        </div>
                      </>
                    )}
                  </CardBody>
                </Card>}

                {canBackUpSites && <Card>
                  <CardHeader
                    title={translate(locale, 'xpanelFiles.backupWizard.perwebsiteSnapshots')}
                    subtitle={translate(locale, 'xpanelFiles.backupWizard.sitescopedFileDatabaseSnapshots')}
                    actions={websiteView && websiteView.domains.length > 0 ? (
                      <>
                        <label htmlFor={websiteDomainFieldId} className="text-[14px] leading-(--ds-lh-14) font-medium text-text">
                          {translate(locale, 'xpanelFiles.common.domain')}
                        </label>
                        <Select
                          id={websiteDomainFieldId}
                          className="w-auto"
                          value={websiteDomainId}
                          onValueChange={setWebsiteDomainId}
                          options={websiteView.domains.map(d => ({ value: d.id, label: d.name }))}
                        />
                        <Button
                          variant="primary"
                          size="sm"
                          disabled={!websiteView.available || Boolean(websiteView.job)}
                          onClick={() => {
                            const started = apiPost<JobStarted>('/api/account/website-backups', {
                              op: 'create',
                              domainId: websiteDomainId,
                              databases: websiteView.databases,
                              notify: websiteView.contactEmail || null,
                            })
                            void started.then(() => loadWebsiteAndSchedule(), () => undefined)
                            void backupJob.follow(started).catch((err: unknown) => {
                              pushToast({ title: formatApiError(err, locale).message, tone: 'bad' })
                            }).finally(() => void loadWebsiteAndSchedule())
                          }}
                        >
                          {translate(locale, 'xpanelFiles.backupWizard.snapshotSite')}
                        </Button>
                      </>
                    ) : undefined}
                  />
                  <CardBody className="space-y-4">
                    {websiteError && <FilesLoadError error={websiteError} onRetry={loadWebsiteAndSchedule} />}
                    {websiteView && !websiteView.available && (
                      <p className="text-[13px] text-muted">
                        {translate(locale, 'xpanelFiles.backupWizard.persiteSnapshotsNotAvailableServer')}
                      </p>
                    )}
                    {recoveries.map(copy => (
                      <div key={copy.id} role="status" className="rounded-control border border-warn-line bg-warn-soft p-3 space-y-2">
                        <p className="text-[13px] font-medium text-text">
                          {translate(locale, 'xpanelFiles.backupWizard.restoreDidNotFinish')}
                        </p>
                        <p className="flex flex-wrap items-baseline gap-x-3 text-[12px] text-muted">
                          <Bdi className="tabular-nums" data-ds-ts="true">{formatDateTime(copy.createdAt, locale)}</Bdi>
                          <Bdi className="tabular-nums">{formatBytes(copy.bytes, locale)}</Bdi>
                          {[...copy.folders, ...copy.databases].map(name => <Bdi key={name}>{name}</Bdi>)}
                        </p>
                        <div className="flex flex-wrap gap-2">
                          <Button
                            variant="secondary"
                            size="sm"
                            leadingIcon={<RotateCcw className="size-3.5" />}
                            onClick={() => setRecovery({ op: 'recover', id: copy.id })}
                          >
                            {translate(locale, 'xpanelFiles.backupWizard.putBack')}
                          </Button>
                          <Button
                            variant="ghost"
                            size="sm"
                            leadingIcon={<Trash2 className="size-3.5" />}
                            onClick={() => setRecovery({ op: 'discard', id: copy.id })}
                          >
                            {translate(locale, 'common.delete')}
                          </Button>
                        </div>
                      </div>
                    ))}
                    {snapshots.length > 0 ? (
                      <div className="space-y-2">
                        {snapshots.map(snap => (
                          <div
                            key={snap.id}
                            className="rounded-control border border-line px-3 py-1 flex flex-wrap items-center justify-between gap-2"
                          >
                            <div className="flex flex-wrap items-baseline gap-x-3">
                              <Bdi className="text-[13px] font-medium text-text" data-ds-ts="true">
                                {formatDateTime(snap.createdAt, locale)}
                              </Bdi>
                              <Bdi className="text-[12px] text-muted tabular-nums">
                                {formatBytes(snap.bytes, locale)}
                              </Bdi>
                            </div>
                            <div className="inline-flex flex-wrap items-center gap-2">
                              <a
                                href={`/api/account/website-backups/download?domainId=${encodeURIComponent(websiteDomainId)}&id=${encodeURIComponent(snap.id)}`}
                                download
                                className="ds-btn ds-btn--secondary ds-btn--sm"
                              >
                                <Download className="size-3.5" aria-hidden="true" />
                                <span>{translate(locale, 'xpanelFiles.common.download')}</span>
                              </a>
                              <Button
                                variant="secondary"
                                size="sm"
                                leadingIcon={<RotateCcw className="size-3.5" />}
                                disabled={!websiteView?.available || Boolean(websiteView.job)}
                                onClick={() => {
                                  const started = apiPost<JobStarted>('/api/account/website-backups', {
                                    op: 'extract',
                                    domainId: websiteDomainId,
                                    id: snap.id,
                                  })
                                  void started.then(() => loadWebsiteAndSchedule(), () => undefined)
                                  void restoreJob.follow(started).catch((err: unknown) => {
                                    pushToast({ title: formatApiError(err, locale).message, tone: 'bad' })
                                  }).finally(() => void loadWebsiteAndSchedule())
                                }}
                              >
                                {translate(locale, 'xpanelFiles.backupWizard.extract')}
                              </Button>
                              <Button
                                variant="ghost"
                                size="sm"
                                leadingIcon={<Trash2 className="size-3.5" />}
                                disabled={Boolean(websiteView?.job)}
                                onClick={() => setWebsiteDeleteId(snap.id)}
                              >
                                {translate(locale, 'common.delete')}
                              </Button>
                            </div>
                          </div>
                        ))}
                      </div>
                    ) : websiteView && websiteView.domains.length > 0 ? (
                      <EmptyState title={translate(locale, 'xpanelFiles.backupWizard.noSnapshotsRecordedSiteYet')} />
                    ) : !websiteError && (
                      <p className="text-[13px] text-muted">
                        {translate(locale, 'xpanelFiles.backupWizard.noSiteSnapshotsAvailableAccount')}
                      </p>
                    )}
                  </CardBody>
                </Card>}
              </div>
            ),
          },
        ].filter(item => (item.value !== 'partial-restore' || canRestoreFiles)
          && (item.value !== 'schedule' || canBackUpSites || canSchedule))}
      />

      <ConfirmDialog
        reversible={false}
        open={websiteDeleteId !== null}
        onOpenChange={(open) => {
          if (!open) setWebsiteDeleteId(null)
        }}
        title={translate(locale, 'xpanelFiles.backupWizard.deleteWebsiteSnapshot')}
        description={translate(locale, 'xpanelFiles.backupWizard.snapshotFilesDatabaseDumpsDeleted')}
        targetLabel={websiteDeleteId ?? ''}
        confirmLabel={translate(locale, 'xpanelFiles.backupWizard.deleteSnapshot')}
        destructive
        onConfirm={async () => {
          if (!websiteDeleteId) return
          await apiPost('/api/account/website-backups', { op: 'delete', domainId: websiteDomainId, ids: [websiteDeleteId] })
          pushToast({ title: translate(locale, 'xpanelFiles.backupWizard.snapshotDeleted'), tone: 'ok' })
          setWebsiteDeleteId(null)
          void loadWebsiteAndSchedule()
        }}
      />

      <ConfirmDialog
        reversible={false}
        open={recovery !== null}
        onOpenChange={(open) => {
          if (!open) setRecovery(null)
        }}
        title={translate(locale, recovery?.op === 'discard' ? 'xpanelFiles.backupWizard.deleteRecoveryCopy' : 'xpanelFiles.backupWizard.putBackWhatRestoreReplaced')}
        description={translate(locale, recovery?.op === 'discard' ? 'xpanelFiles.backupWizard.recoveryCopyDeleted' : 'xpanelFiles.backupWizard.currentContentReplaced')}
        targetLabel={recovery?.id ?? ''}
        confirmLabel={recovery?.op === 'discard' ? translate(locale, 'common.delete') : translate(locale, 'xpanelFiles.backupWizard.putBack')}
        destructive
        onConfirm={async () => {
          if (!recovery) return
          setRecovery(null)
          try {
            if (recovery.op === 'discard') {
              await apiPost('/api/account/website-backups', { op: 'discard', id: recovery.id })
            } else {
              await restoreJob.follow(apiPost<JobStarted>('/api/account/website-backups', { op: 'recover', id: recovery.id }))
            }
          } catch (err) {
            pushToast({ title: formatApiError(err, locale).message, tone: 'bad' })
          }
          void loadWebsiteAndSchedule()
        }}
      />

      {/* Compare Diff & Full Home Restore Drawer */}
      <Drawer
        open={diffDrawerArchive !== null}
        onOpenChange={(open) => {
          if (!open) setDiffDrawerArchive(null)
        }}
        title={diffDrawerArchive ?? ''}
        description={translate(locale, 'xpanelFiles.backupWizard.compareArchiveContentsCurrentHome')}
        footer={
          diffPreview ? (
            <>
              <a
                href={`/api/account/backups/${encodeURIComponent(diffPreview.file)}/preview.csv?revision=${diffPreview.revision}`}
                className="ds-btn ds-btn--secondary"
              >
                <Download className="size-4" aria-hidden="true" />
                <span>{translate(locale, 'xpanelFiles.backupWizard.downloadCsvDiff')}</span>
              </a>
              <Button
                variant="danger"
                disabled={diffPreview.counts.add + diffPreview.counts.replace === 0}
                onClick={() => setFullRestoreTarget(diffPreview)}
              >
                {translate(locale, 'xpanelFiles.backupWizard.restoreHomeFiles')}
              </Button>
            </>
          ) : (
            <Button variant="secondary" onClick={() => setDiffDrawerArchive(null)}>
              {t('common.close')}
            </Button>
          )
        }
      >
        {diffLoading ? (
          <FilesCardLoading lines={5} />
        ) : diffError ? (
          <ErrorState message={diffError} />
        ) : diffPreview ? (
          <div className="space-y-4">
            <div className="grid grid-cols-2 gap-3">
              <div className="rounded-control border border-line bg-subtle p-3">
                <div className="text-[12px] text-muted">{translate(locale, 'xpanelFiles.backupWizard.added')}</div>
                <div className="text-[18px] font-bold tabular-nums">{formatNumber(diffPreview.counts.add, locale)}</div>
              </div>
              <div className="rounded-control border border-line bg-subtle p-3">
                <div className="text-[12px] text-muted">{translate(locale, 'xpanelFiles.backupWizard.replaced')}</div>
                <div className="text-[18px] font-bold tabular-nums">{formatNumber(diffPreview.counts.replace, locale)}</div>
              </div>
            </div>
            <DataTable
              rows={diffPreview.rows}
              columns={[
                {
                  id: 'path',
                  header: translate(locale, 'xpanelFiles.backupWizard.path'),
                  mobileRole: 'primary',
                  cell: row => <Bdi className="font-mono text-[12px]">{readableName(row.path)}</Bdi>,
                },
                {
                  id: 'change',
                  header: translate(locale, 'xpanelFiles.backupWizard.change'),
                  mobileRole: 'metric',
                  cell: row => (
                    <StatusBadge
                      tone={row.state === 'replace' ? 'warn' : row.state === 'add' ? 'info' : 'neutral'}
                      label={stateLabel(locale, row.state)}
                    />
                  ),
                },
              ]}
              getRowId={row => row.path}
              searchable={false}
              toolbarExtra={diffPreview.truncated && <CutNotice shown={diffPreview.rows.length} />}
            />
          </div>
        ) : (
          <div className="flex items-center gap-2 text-muted text-[13px]">
            <Archive className="size-4" aria-hidden="true" />
            <span>{translate(locale, 'xpanelFiles.backupWizard.selectArchiveCompare')}</span>
          </div>
        )}
      </Drawer>

      <ConfirmDialog
        reversible
        open={fullRestoreTarget !== null}
        onOpenChange={(open) => {
          if (!open) setFullRestoreTarget(null)
        }}
        title={translate(locale, 'xpanelFiles.backupWizard.restoreHomeFilesArchive')}
        description={translate(locale, 'xpanelFiles.backupWizard.filesArchiveReplaceCurrentHome')}
        targetLabel={fullRestoreTarget?.file ?? ''}
        confirmLabel={translate(locale, 'xpanelFiles.backupWizard.restoreHomeFilesConfirmlabel')}
        destructive
        onConfirm={handleConfirmFullRestore}
      />
    </div>
  )
}
