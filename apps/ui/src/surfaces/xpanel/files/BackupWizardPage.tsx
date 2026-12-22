import {
  Archive,
  ArrowUp,
  CalendarClock,
  CheckCircle2,
  Download,
  FileDiff,
  Folder,
  FolderOpen,
  Plus,
  RefreshCw,
  RotateCcw,
  Trash2,
} from 'lucide-react'
import { useMemo, useState } from 'react'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { Card, CardBody, CardHeader } from '../../../components/Card.tsx'
import { ConfirmDialog } from '../../../components/ConfirmDialog.tsx'
import { CronBuilder } from '../../../components/CronBuilder.tsx'
import { DataTable, type DataTableColumn } from '../../../components/DataTable.tsx'
import { Drawer } from '../../../components/Drawer.tsx'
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
import { formatBytes, formatDateTime, formatNumber } from '../../../lib/formatters.ts'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import {
  bi,
  FilesCardLoading,
  FilesLoadError,
  FilesTableLoading,
  formatApiError,
  useFilePageMeta,
  type WorkspacePageProps,
} from './shared.tsx'
import { stateLabel } from '../../../lib/state-labels.ts'
import type { LocaleCode } from '../../../lib/types.ts'

/** `full` and `differential` come from an incremental schedule; a differential restores over its full. */
interface ArchiveChain {
  readonly kind?: 'standalone' | 'full' | 'differential'
  readonly base?: string | null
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

interface RestorationResultView {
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

interface WebsiteBackupView {
  readonly domains: readonly { readonly id: string; readonly name: string }[]
  readonly databases: readonly string[]
  readonly contactEmail: string
  readonly job: { readonly kind: string } | null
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
          {bi(locale, 'restores over', 'تُستعاد فوق')} <Bdi className="font-mono">{archive.base}</Bdi>
        </>
      ) : null}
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
      pushToast({
        title: bi(locale, 'Archive opened', 'تم فتح الأرشيف'),
        description: file,
        tone: res.archive.integrity === 'verified' ? 'ok' : 'bad',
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
      pushToast({
        title: bi(locale, 'Partial restore completed', 'اكتملت الاستعادة الجزئية'),
        description: bi(
          locale,
          `${formatNumber(res.counts.restored, locale)} restored, ${formatNumber(res.counts['skipped-exists'], locale)} skipped`,
          `تمت استعادة ${formatNumber(res.counts.restored, locale)} وتخطي ${formatNumber(res.counts['skipped-exists'], locale)}`,
        ),
        tone: res.counts.failed > 0 || res.verificationRequired ? 'warn' : 'ok',
      })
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
        title: bi(locale, 'Backup archive created', 'تم إنشاء نسخة احتياطية'),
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
      confirmation: username,
    })
    await started
    setDiffDrawerArchive(null)
    void restoreJob.follow(started).then(async () => {
      await loadAccountArchives()
      pushToast({
        title: bi(locale, 'Home files restored', 'تمت استعادة ملفات الحساب'),
        description: bi(locale, 'A separate recovery archive was retained before replacement.', 'تم حفظ نسخة استرداد منفصلة قبل الاستبدال.'),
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
      pushToast({ title: bi(locale, 'Backup schedule saved', 'تم حفظ جدول النسخ الاحتياطي'), tone: 'ok' })
    } catch (err) {
      setScheduleError(formatApiError(err, locale).message)
    } finally {
      setScheduleBusy(false)
    }
  }

  const wizardSteps = useMemo<WizardStep[]>(() => [
    {
      id: 'archive',
      title: bi(locale, 'Select backup', 'اختيار النسخة'),
      description: bi(locale, 'Choose a server backup archive to browse and restore specific files or folders.', 'اختر أرشيف نسخ احتياطي لاستعراض واستعادة ملفات أو مجلدات محددة.'),
      validate: () => {
        if (!openedArchive || openedArchive.archive.integrity !== 'verified') {
          setWizardError(bi(locale, 'Open a verified backup archive before continuing.', 'افتح أرشيف نسخ احتياطي موثق قبل المتابعة.'))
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
                  header: bi(locale, 'Archive', 'الأرشيف'),
                  sortValue: row => row.file,
                  mobileRole: 'primary',
                  cell: row => (
                    <div className="space-y-0.5">
                      <Bdi className="font-mono text-[13px] font-semibold text-text block">{row.file}</Bdi>
                      <Bdi className="text-[12px] text-muted tabular-nums" data-ds-ts="true">
                        {formatDateTime(row.createdAt, locale)}
                      </Bdi>
                      <ArchiveChainNote archive={row} locale={locale} />
                    </div>
                  ),
                },
                {
                  id: 'bytes',
                  header: bi(locale, 'Size', 'الحجم'),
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
                          ? bi(locale, 'Opened', 'مفتوح')
                          : row.integrity === 'rejected'
                            ? bi(locale, 'Rejected', 'مرفوض')
                            : bi(locale, 'Ready to open', 'جاهز للفتح')
                      }
                    />
                  ),
                },
                {
                  id: 'action',
                  header: t('common.actions'),
                  align: 'end',
                  mobileRole: 'actions',
                  cell: row => (
                    <Button
                      variant={openedArchive?.archive.file === row.file ? 'primary' : 'secondary'}
                      size="sm"
                      loading={wizardBusy && openedArchive?.archive.file === row.file}
                      disabled={wizardBusy || row.integrity === 'rejected'}
                      onClick={() => {
                        void handleOpenArchiveForBrowse(row.file)
                      }}
                    >
                      {bi(locale, 'Open archive', 'فتح الأرشيف')}
                    </Button>
                  ),
                },
              ]}
              getRowId={row => row.file}
              getRowLabel={row => row.file}
              searchable={false}
              pageSize={10}
              emptyTitle={bi(locale, 'No server backup archives found', 'لا توجد نسخ احتياطية على الخادم')}
              emptyDescription={bi(locale, 'Create an account archive from the Account archives tab or wait for scheduled backups.', 'أنشئ نسخة من تبويب أرشيف الحساب أو انتظر النسخ المجدول.')}
            />
          )}
          {wizardError && <ErrorState message={wizardError} />}
        </div>
      ),
    },
    {
      id: 'files',
      title: bi(locale, 'Select files', 'تحديد الملفات'),
      description: bi(locale, 'Browse inside the verified archive and select up to 500 files or folders to restore.', 'تصفح داخل الأرشيف وحدد حتى 500 ملف أو مجلد للاستعادة.'),
      validate: () => {
        if (selectedPaths.size === 0) {
          setWizardError(bi(locale, 'Select at least one file or folder.', 'حدد ملفاً أو مجلداً واحداً على الأقل.'))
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
                {bi(locale, 'Up', 'أعلى')}
              </Button>
              <Bdi className="font-mono text-[13px] text-text-2">{`/${browseDir}`}</Bdi>
            </div>
            <span className="text-[12px] text-muted tabular-nums">
              {bi(locale, `${formatNumber(selectedPaths.size, locale)} / 500 selected`, `${formatNumber(selectedPaths.size, locale)} / 500 محدد`)}
            </span>
          </div>

          <div className="rounded-card border border-line overflow-hidden">
            <table className="ds-table">
              <thead>
                <tr>
                  <th scope="col" className="w-12">{bi(locale, 'Pick', 'تحديد')}</th>
                  <th scope="col">{bi(locale, 'Entry', 'العنصر')}</th>
                  <th scope="col" className="text-end">{bi(locale, 'Size', 'الحجم')}</th>
                </tr>
              </thead>
              <tbody>
                {visibleArchiveEntries.slice(0, 25).map((item) => {
                  const checked = selectedPaths.has(item.path)
                  return (
                    <tr key={item.path}>
                      <td>
                        <label className="inline-flex items-center justify-center min-w-[44px] min-h-[44px] sm:min-w-[24px] sm:min-h-[24px] cursor-pointer">
                          <input
                            type="checkbox"
                            checked={checked}
                            aria-label={item.path}
                            onChange={(e) => {
                              setSelectedPaths((prev) => {
                                const next = new Set(prev)
                                if (e.target.checked && next.size < 500) next.add(item.path)
                                else next.delete(item.path)
                                return next
                              })
                              setRestorePreview(null)
                            }}
                            className="size-4 accent-accent cursor-pointer"
                          />
                        </label>
                      </td>
                      <td>
                        {item.folder ? (
                          <button
                            type="button"
                            onClick={() => setBrowseDir(item.path)}
                            className="inline-flex items-center gap-2 font-mono text-[13px] font-semibold text-accent hover:underline cursor-pointer min-h-[44px] sm:min-h-0"
                          >
                            <Folder className="size-4 shrink-0" aria-hidden="true" />
                            <Bdi>{`${item.name}/`}</Bdi>
                          </button>
                        ) : (
                          <span className="inline-flex items-center gap-2 font-mono text-[13px] text-text">
                            <FolderOpen className="size-4 shrink-0 text-muted" aria-hidden="true" />
                            <Bdi>{item.name}</Bdi>
                          </span>
                        )}
                      </td>
                      <td className="text-end tabular-nums">
                        <Bdi className="text-[13px] text-text-2">{formatBytes(item.bytes, locale)}</Bdi>
                      </td>
                    </tr>
                  )
                })}
                {visibleArchiveEntries.length === 0 && (
                  <tr>
                    <td colSpan={3} className="text-center text-[13px] text-muted py-6">
                      {bi(locale, 'No entries in this folder.', 'لا توجد عناصر في هذا المجلد.')}
                    </td>
                  </tr>
                )}
              </tbody>
            </table>
          </div>

          <Field label={bi(locale, 'Restore destination', 'وجهة الاستعادة')}>
            {({ id }) => (
              <Select
                id={id}
                value={restoreDestMode}
                onValueChange={(val) => {
                  setRestoreDestMode(val as 'new-folder' | 'in-place' | 'replace')
                  setRestorePreview(null)
                }}
                options={[
                  { value: 'new-folder', label: bi(locale, 'Extract into a new xpanel-restored folder (safest)', 'استخراج إلى مجلد جديد xpanel-restored (الأكثر أماناً)') },
                  { value: 'in-place', label: bi(locale, 'Original location (skip existing files)', 'الموقع الأصلي (تخطي الملفات الموجودة)') },
                  { value: 'replace', label: bi(locale, 'Original location (replace existing files)', 'الموقع الأصلي (استبدال الملفات الموجودة)') },
                ]}
              />
            )}
          </Field>

          {wizardError && <ErrorState message={wizardError} />}
        </div>
      ),
    },
    {
      id: 'review',
      title: bi(locale, 'Review plan', 'مراجعة الخطة'),
      description: bi(locale, 'Verify quota fit and planned file actions before restoring.', 'تحقق من ملاءمة المساحة والإجراءات المخططة قبل الاستعادة.'),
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
              {bi(locale, 'Compute restore preview', 'حساب معاينة الاستعادة')}
            </Button>
            {restorePreview && (
              <StatusBadge
                tone={restorePreview.quota.fits && restorePreview.writer === 'available' ? 'ok' : 'bad'}
                label={
                  !restorePreview.quota.fits
                    ? bi(locale, 'Exceeds disk quota', 'يتجاوز حصة القرص')
                    : restorePreview.writer !== 'available'
                      ? bi(locale, 'Writer unavailable', 'أداة الكتابة غير متاحة')
                      : bi(locale, `${formatNumber(restorePreview.counts.restore, locale)} ready to restore`, `${formatNumber(restorePreview.counts.restore, locale)} جاهز للاستعادة`)
                }
              />
            )}
          </div>

          {restorePreview && (
            <>
              <div className="rounded-card border border-line overflow-hidden max-h-64 overflow-y-auto">
                <table className="ds-table">
                  <thead>
                    <tr>
                      <th scope="col">{bi(locale, 'Source', 'المصدر')}</th>
                      <th scope="col">{bi(locale, 'Destination', 'الوجهة')}</th>
                      <th scope="col">{bi(locale, 'Action', 'الإجراء')}</th>
                    </tr>
                  </thead>
                  <tbody>
                    {restorePreview.rows.slice(0, 25).map(row => (
                      <tr key={row.path}>
                        <td><Bdi className="font-mono text-[12px]">{row.path}</Bdi></td>
                        <td><Bdi className="font-mono text-[12px] text-muted">{row.destination}</Bdi></td>
                        <td>
                          <StatusBadge
                            tone={row.action === 'refuse' ? 'bad' : row.exists === 'yes' ? 'warn' : 'ok'}
                            label={row.action === 'refuse' ? (row.reason ?? 'refused') : row.exists === 'yes' ? bi(locale, 'Existing', 'موجود') : bi(locale, 'Restore', 'استعادة')}
                          />
                        </td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>

              {restoreDestMode === 'replace' && (
                <p className="text-[13px] leading-[20px] text-warn">
                  {bi(
                    locale,
                    'The existing files are replaced by the copies in the archive. This cannot be undone.',
                    'تحل النسخ الموجودة في الأرشيف محل الملفات الحالية، ولا يمكن التراجع.',
                  )}
                </p>
              )}
            </>
          )}

          {restoreResult && (
            <div className="rounded-card border border-ok-line bg-ok-soft p-4 space-y-2">
              <div className="flex items-center gap-2 font-semibold text-ok text-[14px]">
                <CheckCircle2 className="size-4" aria-hidden="true" />
                <span>
                  {bi(
                    locale,
                    `${formatNumber(restoreResult.counts.restored, locale)} restored · ${formatNumber(restoreResult.counts['skipped-exists'], locale)} skipped · ${formatNumber(restoreResult.counts.failed, locale)} failed`,
                    `تمت استعادة ${formatNumber(restoreResult.counts.restored, locale)} · تخطي ${formatNumber(restoreResult.counts['skipped-exists'], locale)} · فشل ${formatNumber(restoreResult.counts.failed, locale)}`,
                  )}
                </span>
              </div>
              {restoreResult.counts['not-attempted'] > 0 && (
                <Button variant="primary" size="sm" onClick={() => { void handleExecutePartialRestore() }}>
                  {bi(locale, 'Continue remaining files', 'متابعة الملفات المتبقية')}
                </Button>
              )}
            </div>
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
    restoreDestMode,
    restorePreview,
    restoreResult,
  ])

  const archiveColumns = useMemo<DataTableColumn<AccountBackupArchive>[]>(() => [
    {
      id: 'file',
      header: bi(locale, 'Archive file', 'ملف النسخة'),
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
      header: bi(locale, 'Size', 'الحجم'),
      sortValue: row => row.bytes,
      align: 'end',
      numeric: true,
      mobileRole: 'metric',
      cell: row => <Bdi className="tabular-nums text-[13px]">{formatBytes(row.bytes, locale)}</Bdi>,
    },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: row => (
        <div className="inline-flex items-center justify-end gap-2">
          <a
            href={`/api/account/backups/${encodeURIComponent(row.file)}/download`}
            download={row.file}
            className="ds-btn ds-btn--secondary ds-btn--sm"
          >
            <Download className="size-3.5" aria-hidden="true" />
            <span>{bi(locale, 'Download', 'تنزيل')}</span>
          </a>
          {canRestoreAccount && <Button
            variant="ghost"
            size="sm"
            leadingIcon={<FileDiff className="size-3.5" />}
            onClick={() => {
              void handleOpenArchiveDiff(row.file)
            }}
          >
            {bi(locale, 'Compare & restore', 'مقارنة واستعادة')}
          </Button>}
        </div>
      ),
    },
  ], [locale, t, canRestoreAccount])

  return (
    <div className="space-y-4">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={<LiveReadState state={capabilityState} />}
        primaryAction={{
          label: creatingBackup ? bi(locale, 'Backing up…', 'جارٍ النسخ…') : bi(locale, 'Back up now', 'نسخ احتياطي الآن'),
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
            label: bi(locale, 'Partial restore wizard', 'معالج الاستعادة الجزئية'),
            content: (
              <Wizard
                steps={wizardSteps}
                summaryItems={[
                  {
                    label: bi(locale, 'Selected archive', 'الأرشيف المحدد'),
                    value: openedArchive ? <Bdi className="font-mono text-[12px]">{openedArchive.archive.file}</Bdi> : '—',
                  },
                  {
                    label: bi(locale, 'Selected paths', 'المسارات المحددة'),
                    value: <Bdi className="tabular-nums">{formatNumber(selectedPaths.size, locale)}</Bdi>,
                  },
                  {
                    label: bi(locale, 'Destination mode', 'وجهة الاستعادة'),
                    value: restoreDestMode,
                  },
                  {
                    label: bi(locale, 'Mailbox & settings', 'البريد والإعدادات'),
                    value: <StatusBadge tone="ok" label={bi(locale, 'Preserved separately', 'محفوظة بشكل منفصل')} />,
                  },
                ]}
                dryRunPlan={
                  restorePreview
                    ? [
                        bi(locale, `Files to restore: ${formatNumber(restorePreview.counts.restore, locale)}`, `الملفات للاستعادة: ${formatNumber(restorePreview.counts.restore, locale)}`),
                        bi(locale, `Already present: ${formatNumber(restorePreview.counts.present, locale)}`, `موجودة مسبقاً: ${formatNumber(restorePreview.counts.present, locale)}`),
                        bi(locale, `Planned size: ${formatBytes(restorePreview.quota.plannedBytes, locale)}`, `الحجم المخطط: ${formatBytes(restorePreview.quota.plannedBytes, locale)}`),
                      ]
                    : undefined
                }
                submitLabel={bi(locale, 'Restore selected files', 'استعادة الملفات المحددة')}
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
            label: bi(locale, 'Account archives', 'أرشيف الحساب'),
            content: loadingArchives ? (
              <FilesTableLoading rows={4} columns={3} />
            ) : archivesError ? (
              <FilesLoadError error={archivesError} onRetry={loadAccountArchives} />
            ) : (
              <DataTable
                rows={accountArchives}
                columns={archiveColumns}
                getRowId={row => row.file}
                getRowLabel={row => row.file}
                searchable
                searchPlaceholder={bi(locale, 'Filter archives...', 'تصفية الأرشيف...')}
                searchMatcher={(row, q) => row.file.toLowerCase().includes(q)}
                pageSize={25}
                emptyTitle={bi(locale, 'No account backup archives yet', 'لا توجد نسخ احتياطية للحساب بعد')}
                emptyDescription={bi(locale, 'Create a full home-file archive up to 2 GiB to download or restore.', 'أنشئ أرشيفاً كاملاً لملفات الحساب حتى 2 GiB لتنزيله أو استعادته.')}
                emptyAction={
                  <Button variant="primary" size="sm" loading={creatingBackup} onClick={() => { void handleCreateAccountBackup() }}>
                    {bi(locale, 'Back up now', 'نسخ احتياطي الآن')}
                  </Button>
                }
              />
            ),
          },
          {
            value: 'schedule',
            label: canBackUpSites && canSchedule
              ? bi(locale, 'Website backups & schedule', 'نسخ المواقع والجدولة')
              : canSchedule ? bi(locale, 'Backup schedule', 'جدول النسخ الاحتياطي') : bi(locale, 'Website backups', 'النسخ الاحتياطية للمواقع'),
            content: loadingWebsite ? (
              <FilesCardLoading lines={5} />
            ) : (
              <div className="grid grid-cols-1 lg:grid-cols-12 gap-6 items-start">
                {canSchedule && <Card className={canBackUpSites ? "lg:col-span-6" : "lg:col-span-12"}>
                  <CardHeader
                    title={bi(locale, 'Backup schedule', 'جدول النسخ الاحتياطي')}
                    subtitle={bi(locale, 'Create an account archive on a schedule, as Create backup does.', 'أنشئ أرشيفاً للحساب وفق جدول، كما يفعل زر إنشاء نسخة.')}
                    actions={
                      existingBackupCron ? (
                        <StatusBadge tone="ok" label={bi(locale, 'Scheduled', 'مجدول')} icon={<CalendarClock className="size-3.5" />} />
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
                            {bi(locale, 'Save schedule', 'حفظ الجدول')}
                          </Button>
                        </div>
                      </>
                    )}
                  </CardBody>
                </Card>}

                {canBackUpSites && <Card className={canSchedule ? "lg:col-span-6" : "lg:col-span-12"}>
                  <CardHeader
                    title={bi(locale, 'Per-website snapshots', 'لقطات المواقع الفردية')}
                    subtitle={bi(locale, 'Site-scoped file and database snapshots.', 'نسخ احتياطية مخصصة لكل موقع وقواعد بياناته.')}
                  />
                  <CardBody className="space-y-4">
                    {websiteError && <FilesLoadError error={websiteError} onRetry={loadWebsiteAndSchedule} />}
                    {websiteView && !websiteView.available && (
                      <p className="text-[13px] text-muted">
                        {bi(
                          locale,
                          'Per-site snapshots are not available on this server. Create an account archive instead.',
                          'لقطات المواقع الفردية غير متاحة على هذا الخادم. أنشئ أرشيفاً للحساب بدلاً منها.',
                        )}
                      </p>
                    )}
                    {websiteView && websiteView.domains.length > 0 ? (
                      <>
                        <div className="flex flex-wrap items-end gap-3">
                          <div className="flex-1 min-w-[200px]">
                            <Field label={bi(locale, 'Domain', 'النطاق')}>
                              {({ id }) => (
                                <Select
                                  id={id}
                                  value={websiteDomainId}
                                  onValueChange={setWebsiteDomainId}
                                  options={websiteView.domains.map(d => ({ value: d.id, label: d.name }))}
                                />
                              )}
                            </Field>
                          </div>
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
                            {bi(locale, 'Snapshot site', 'لقطة للموقع')}
                          </Button>
                        </div>

                        <div className="space-y-2">
                          {(websiteView.selected?.backups ?? []).map(snap => (
                            <div
                              key={snap.id}
                              className="rounded-control border border-line px-3 py-2 flex flex-wrap items-center justify-between gap-2"
                            >
                              <div className="space-y-0.5">
                                <Bdi className="text-[13px] font-medium text-text block" data-ds-ts="true">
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
                                  <span>{bi(locale, 'Download', 'تنزيل')}</span>
                                </a>
                                <Button
                                  variant="secondary"
                                  size="sm"
                                  leadingIcon={<RotateCcw className="size-3.5" />}
                                  disabled={!websiteView.available || Boolean(websiteView.job)}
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
                                  {bi(locale, 'Extract', 'استخراج')}
                                </Button>
                                <Button
                                  variant="ghost"
                                  size="sm"
                                  leadingIcon={<Trash2 className="size-3.5" />}
                                  disabled={Boolean(websiteView.job)}
                                  onClick={() => setWebsiteDeleteId(snap.id)}
                                >
                                  {bi(locale, 'Delete', 'حذف')}
                                </Button>
                              </div>
                            </div>
                          ))}
                          {(websiteView.selected?.backups ?? []).length === 0 && (
                            <p className="text-[13px] text-muted">
                              {bi(locale, 'No snapshots recorded for this site yet.', 'لا توجد لقطات مسجلة لهذا الموقع بعد.')}
                            </p>
                          )}
                        </div>
                      </>
                    ) : !websiteError && (
                      <p className="text-[13px] text-muted">
                        {bi(locale, 'No site snapshots available for this account.', 'لا توجد لقطات مواقع متاحة لهذا الحساب.')}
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
        title={bi(locale, 'Delete this website snapshot?', 'حذف لقطة الموقع هذه؟')}
        description={bi(
          locale,
          'The snapshot files and database dumps are deleted from the server. The live site does not change.',
          'تُحذف ملفات اللقطة ونسخ قواعد البيانات من الخادم، ولا يتغير الموقع الحالي.',
        )}
        targetLabel={websiteDeleteId ?? ''}
        confirmLabel={bi(locale, 'Delete snapshot', 'حذف اللقطة')}
        destructive
        onConfirm={async () => {
          if (!websiteDeleteId) return
          try {
            await apiPost('/api/account/website-backups', { op: 'delete', domainId: websiteDomainId, ids: [websiteDeleteId] })
            pushToast({ title: bi(locale, 'Snapshot deleted', 'حُذفت اللقطة'), tone: 'ok' })
            setWebsiteDeleteId(null)
            void loadWebsiteAndSchedule()
          } catch (err) {
            pushToast({ title: formatApiError(err, locale).message, tone: 'bad' })
          }
        }}
      />

      {/* Compare Diff & Full Home Restore Drawer */}
      <Drawer
        open={diffDrawerArchive !== null}
        onOpenChange={(open) => {
          if (!open) setDiffDrawerArchive(null)
        }}
        title={diffDrawerArchive ?? ''}
        description={bi(locale, 'Compare archive contents with your current home directory before restoring.', 'قارن محتويات الأرشيف مع المجلد الحالي قبل الاستعادة.')}
        footer={
          diffPreview ? (
            <>
              <a
                href={`/api/account/backups/${encodeURIComponent(diffPreview.file)}/preview.csv?revision=${diffPreview.revision}`}
                className="ds-btn ds-btn--secondary"
              >
                <Download className="size-4" aria-hidden="true" />
                <span>{bi(locale, 'Download CSV diff', 'تنزيل الفروقات CSV')}</span>
              </a>
              <Button
                variant="danger"
                disabled={diffPreview.counts.add + diffPreview.counts.replace === 0}
                onClick={() => setFullRestoreTarget(diffPreview)}
              >
                {bi(locale, 'Restore home files', 'استعادة ملفات الحساب')}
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
                <div className="text-[12px] text-muted">{bi(locale, 'Added', 'مضاف')}</div>
                <div className="text-[18px] font-bold tabular-nums">{formatNumber(diffPreview.counts.add, locale)}</div>
              </div>
              <div className="rounded-control border border-line bg-subtle p-3">
                <div className="text-[12px] text-muted">{bi(locale, 'Replaced', 'مستبدل')}</div>
                <div className="text-[18px] font-bold tabular-nums">{formatNumber(diffPreview.counts.replace, locale)}</div>
              </div>
            </div>
            <div className="rounded-card border border-line overflow-hidden max-h-80 overflow-y-auto">
              <table className="ds-table">
                <thead>
                  <tr>
                    <th scope="col">{bi(locale, 'Path', 'المسار')}</th>
                    <th scope="col">{bi(locale, 'Change', 'التغيير')}</th>
                  </tr>
                </thead>
                <tbody>
                  {diffPreview.rows.slice(0, 25).map(row => (
                    <tr key={row.path}>
                      <td><Bdi className="font-mono text-[12px]">{row.path}</Bdi></td>
                      <td>
                        <StatusBadge
                          tone={row.state === 'replace' ? 'warn' : row.state === 'add' ? 'info' : 'neutral'}
                          label={stateLabel(locale, row.state)}
                        />
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          </div>
        ) : (
          <div className="flex items-center gap-2 text-muted text-[13px]">
            <Archive className="size-4" aria-hidden="true" />
            <span>{bi(locale, 'Select an archive to compare.', 'اختر أرشيفاً للمقارنة.')}</span>
          </div>
        )}
      </Drawer>

      <ConfirmDialog
        reversible
        open={fullRestoreTarget !== null}
        onOpenChange={(open) => {
          if (!open) setFullRestoreTarget(null)
        }}
        title={bi(locale, 'Restore home files from archive?', 'استعادة ملفات الحساب من الأرشيف؟')}
        description={bi(
          locale,
          'The files in the archive replace your current home files. An archive of the current files is made first, and you can restore it to go back.',
          'تحل ملفات الأرشيف محل ملفات حسابك الحالية. تُحفظ نسخة من الملفات الحالية أولًا، ويمكنك استعادتها للرجوع.',
        )}
        targetLabel={username}
        confirmLabel={bi(locale, 'Restore home files', 'استعادة الملفات')}
        destructive
        onConfirm={handleConfirmFullRestore}
      />
    </div>
  )
}
