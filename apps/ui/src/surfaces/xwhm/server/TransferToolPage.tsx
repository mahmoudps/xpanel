import { ArrowLeftRight, Download, RefreshCw, Square, Trash2, Upload } from 'lucide-react'
import { useMemo, useState, type ReactNode } from 'react'
import { Link } from 'react-router'
import {
  Bdi,
  Button,
  Card,
  CardBody,
  CardHeader,
  Columns,
  ConfirmDialog,
  DataTable,
  DateCell,
  ErrorState,
  Field,
  Input,
  IsolatedText,
  LiveReadState,
  PageHeader,
  Select,
  Skeleton,
  StatusBadge,
  Switch,
  Tabs,
  Wizard,
  useToast,
  type DataTableColumn,
  type RowAction,
  type WizardStep,
} from '../../../components/index.ts'
import { ApiError, apiDelete, apiGet, apiPatch, apiPost, apiPut } from '../../../lib/api-client.ts'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { useJobRun, type JobStarted } from '../../../lib/jobs.ts'
import { isUsername } from '../../../lib/form-rules.ts'
import { JobProgress, ProgressBar, RunningJobs } from '../../../components/ProgressMeter.tsx'
import { formatBytes, formatDateTime } from '../../../lib/formatters.ts'
import type { LocaleCode } from '../../../lib/types.ts'
import {
  extractErrorInfo,
  formatCount,
  formatTimestamp,
  readFileAsBase64Chunk,
  usePageIdentity,
  type WorkspacePageProps,
} from './shared.tsx'
import {
  TRANSFER_SETUP_STATES,
  TransferSessionWizard,
  type TransferSessionEntry,
} from './TransferSessionWizard.tsx'
import { TRANSFER_FINAL_STATES, TransferRunPanel, sessionStateTone } from './TransferRunPanel.tsx'
import { TransferCleanup, cleanupIndices, type CleanupRow } from './TransferCleanup.tsx'
import { TransferMailRouting, type DomainMail } from './TransferMailRouting.tsx'
import { TransferInbox } from './TransferInbox.tsx'
import { ImportSwitch } from './ImportSwitch.tsx'
import { AccountSignInDialog, TransferAccountSource, type AccountFetch, type SignIn } from './TransferAccountSource.tsx'
import { stateLabel } from '../../../lib/state-labels.ts'
import { translate } from '../../../lib/i18n.tsx'
import { downloadReport, manualWork, type ReportNotice, type SourceService } from './transfer-report.ts'
import { TransferApplications, TransferLost, TransferServices, TransferWork, type SourceApplication } from './TransferServices.tsx'
import './messages.ts'

interface ImportConflict {
  readonly kind: 'username' | 'domain' | 'database' | 'database-user'
  readonly value: string
  /** The name waits in another reviewed backup; nothing on this server has it yet. */
  readonly pending?: boolean
  /** The database name of another account that starts with this username. */
  readonly heldBy?: string
}

const CONFLICT_KIND = {
  username: 'xwhmServer.backupDestinations.username',
  domain: 'xwhmServer.inplaceMigrations.kinds.domain',
  database: 'xwhmServer.inplaceMigrations.kinds.database',
  'database-user': 'xwhmServer.inplaceMigrations.kinds.databaseUser',
} as const

interface CpanelImportRecord {
  readonly id: string
  readonly origin: 'upload' | 'ssh' | 'inbox' | 'account'
  readonly filename: string
  readonly source: string | null
  /** The cPanel account an `account` record was fetched from; its sign-in is never kept. */
  readonly account?: {
    readonly host: string
    readonly port: number
    readonly cpanelUser: string
    readonly tlsFingerprint: string
    readonly mode: 'backup' | 'stream'
  }
  /** A backup file the source would not remove after its download. */
  readonly sourceLeftover?: string | null
  readonly state: 'uploading' | 'queued' | 'fetching' | 'inspecting' | 'review' | 'importing' | 'imported' | 'syncing' | 'failed'
  readonly targetUsername: string | null
  /** Set once the account can be synced: it was fetched from its source, not uploaded. */
  readonly sourceFetchedAt?: number | null
  readonly lastSync?: { readonly at: string } | null
  readonly syncError?: string | null
  readonly syncReviewRequired?: boolean
  /** The last sync stopped: it would have replaced what was written here since the copy before it. */
  readonly syncReplaces?: { readonly files: number | null; readonly tables: number | null } | null
  /** The account runs on this server since then, and is not synced any more. */
  readonly switched?: { readonly at: string } | null
  readonly bytes: number | null
  readonly sha256: string | null
  readonly conflicts: readonly ImportConflict[]
  readonly unmapped: readonly ReportNotice[]
  readonly error: string | null
  readonly plan?: {
    readonly format?: string
    readonly services?: readonly SourceService[]
    readonly applications?: readonly SourceApplication[]
    readonly cleanup?: readonly CleanupRow[]
    readonly mail?: readonly DomainMail[]
    readonly mailboxes?: readonly {
      readonly mainInbox?: boolean
      readonly address: string
      readonly messageCount?: number
      readonly passwordResetRequired: boolean
    }[]
  } | null
  readonly result?: {
    readonly cleanupTrashId?: string | null
    /** Files, databases or mailboxes that did not arrive complete, or sites that fail here. */
    readonly notArrived?: number
  } | null
  readonly revision: string
  readonly createdAt: string
}

interface ArchiveReply {
  readonly cpanelImport: Pick<CpanelImportRecord, 'id' | 'state'>
}

/** An import answers its record and the job that restores the archive into the account. */
interface ImportStarted extends ArchiveReply, JobStarted {}

/** What creating a record answers, for an upload and for an inbox file alike. */
interface ArchiveCreated {
  readonly cpanelImport: CpanelImportRecord
  readonly chunkBytes: number
}

interface UploadProgress {
  readonly received: number
  readonly total: number
}

function unconfirmedArchive(): ApiError {
  return new ApiError(0, 'Unconfirmed archive response', { verificationRequired: true })
}

export function checkArchiveReply(
  reply: ArchiveReply, id: string, expected: 'uploading' | 'fetching' | 'inspecting' | 'importing' | 'syncing',
) {
  const validId = typeof id === 'string' && /^[a-f0-9]{8}(?:-[a-f0-9]{4}){3}-[a-f0-9]{12}$/.test(id)
  if (!validId || reply?.cpanelImport?.id !== id || reply.cpanelImport.state !== expected) {
    throw unconfirmedArchive()
  }
}

// Each PUT acknowledges exactly one chunk. The last response starts inspection,
// which has no byte counter and is independent of restoring the account.
export function acknowledgedUpload(
  reply: ArchiveReply & { received: number }, id: string, expected: number, total: number,
): number {
  checkArchiveReply(reply, id, expected === total ? 'inspecting' : 'uploading')
  if (!Number.isSafeInteger(reply.received) || reply.received !== expected || expected <= 0 || expected > total) {
    throw unconfirmedArchive()
  }
  return reply.received
}

export function ArchiveUploadProgress({ locale, received, total }: UploadProgress & { locale: LocaleCode }) {
  if (!Number.isSafeInteger(received) || !Number.isSafeInteger(total) || received < 0 || received >= total) return null
  const label = translate(locale, 'xwhmServer.transferTool.archiveUpload')
  if (received === 0) return <p role="status">{translate(locale, 'xwhmServer.transferTool.preparingArchiveUpload')}</p>
  const percent = Math.floor(received * 100 / total)
  const sent = `${formatBytes(received, locale)} / ${formatBytes(total, locale)} (${percent}%)`
  return (
    <div role="status" className="grid gap-2">
      <span>{label} <Bdi>{sent}</Bdi></span>
      <ProgressBar percent={percent} label={label} valueText={sent} />
    </div>
  )
}

const mainInbox = (item: CpanelImportRecord) => item.plan?.mailboxes?.find(mailbox => mailbox.mainInbox)

const hasChoices = (item: CpanelImportRecord) => Boolean(item.plan?.mail?.length || item.plan?.cleanup?.length)

// The panel that made the archive, as the agent read it from the archive itself.
const SOURCE_PANELS: Readonly<Record<string, string>> = {
  cpmove: 'cPanel',
  backup: 'cPanel',
  directadmin: 'DirectAdmin',
  hestia: 'HestiaCP',
  plesk: 'Plesk',
  cyberpanel: 'CyberPanel',
  aapanel: 'aaPanel',
  virtualmin: 'Virtualmin',
  cloudpanel: 'CloudPanel',
}

const sourcePanel = (item: CpanelImportRecord): string | undefined => SOURCE_PANELS[item.plan?.format ?? '']

/** Where the archive of a record came from, in the reader's words. */
export function originLabel(locale: LocaleCode, origin: CpanelImportRecord['origin']): string {
  switch (origin) {
    case 'upload': return translate(locale, 'xwhmServer.transferTool.browserUpload')
    case 'ssh': return 'SSH'
    case 'inbox': return translate(locale, 'xwhmServer.transferTool.serverFolder')
    case 'account': return translate(locale, 'xwhmServer.transferTool.cpanelAccount')
    default: return origin
  }
}

interface TransferCredential {
  readonly id: string
  readonly label: string
  readonly fingerprint: string
  readonly createdAt: string
}

interface PlanItem {
  readonly id: string
  readonly name: string
}

interface TransferWorkspaceResponse {
  readonly sessions: readonly TransferSessionEntry[]
  readonly cpanelImports: readonly CpanelImportRecord[]
  readonly capabilities: {
    readonly discover: boolean
    readonly execute: boolean
    readonly live: boolean
    readonly cpanelImport: boolean
    readonly cpanelUploadMaxBytes: number
  }
}

const SOURCE_PLAN = 'from-archive'

/** An import that failed after its review kept its archive and can start again from it. */
export const canImport = (item: Pick<CpanelImportRecord, 'state' | 'plan'>) => item.state === 'review' || (item.state === 'failed' && Boolean(item.plan))

function importStateTone(state: CpanelImportRecord['state']): 'ok' | 'warn' | 'bad' | 'info' | 'neutral' {
  if (state === 'imported') return 'ok'
  if (state === 'review') return 'info'
  if (state === 'failed') return 'bad'
  if (state === 'uploading' || state === 'queued' || state === 'fetching' || state === 'inspecting' || state === 'importing' || state === 'syncing') return 'warn'
  return 'neutral'
}

export function ArchiveState({ locale, state }: { locale: LocaleCode; state: CpanelImportRecord['state'] }) {
  return <StatusBadge tone={importStateTone(state)} label={stateLabel(locale, state)} />
}

/** What the next sync of `item` takes the place of, and what a retry can do twice. */
function syncWarning(item: CpanelImportRecord | null | undefined, locale: LocaleCode): string {
  const { files, tables } = item?.syncReplaces ?? {}
  return [
    item?.syncReplaces && (typeof files === 'number' && typeof tables === 'number'
      ? translate(locale, 'xwhmServer.transferTool.replaceWrittenHereHelp', {
        files: formatCount(files, locale),
        tables: formatCount(tables, locale),
      })
      : translate(locale, 'xwhmServer.transferTool.replaceUnknownHelp')),
    item?.syncReviewRequired && translate(locale, 'xwhmServer.transferTool.retryingLastSuccessfulCopyDuplicate'),
  ].filter(Boolean).join(' ')
}

export default function TransferToolPage(props: WorkspacePageProps) {
  const { locale, t, pageTitle, breadcrumbs, capabilityState } = usePageIdentity(props)
  const { pushToast } = useToast()

  const { data, loading, stale, error: loadError, reload: loadAll } = useLiveResource(async (signal) => {
    const [ws, plansRes, credsRes] = await Promise.all([
      apiGet<TransferWorkspaceResponse>('/api/transfers/sessions', { signal }),
      apiGet<{ plans: readonly PlanItem[] }>('/api/plans', { signal }),
      apiGet<{ revision: string; credentials: readonly TransferCredential[] }>('/api/transfers/credentials', { signal }),
    ])
    return { workspace: ws, plans: plansRes.plans, credentials: { revision: credsRes.revision, items: credsRes.credentials } }
  })
  const workspace = data?.workspace ?? null
  const plans = useMemo(() => data?.plans ?? [], [data])
  const credentials = data?.credentials ?? { revision: '', items: [] }
  const error = loadError ? extractErrorInfo(loadError, locale) : null

  // cPanel archive wizard state
  const [archiveFile, setArchiveFile] = useState<File | null>(null)
  const [cpanelTargetUser, setCpanelTargetUser] = useState('')
  const [selectedImportId, setSelectedImportId] = useState('')
  const [planChoice, setSelectedPlanId] = useState('')
  const selectedPlanId = planChoice || plans[0]?.id || ''
  const [cleanup, setCleanup] = useState<Readonly<Record<string, readonly number[]>>>({})
  const [mailRouting, setMailRouting] = useState<Readonly<Record<string, boolean>>>({})
  const mailReviewed = (item: CpanelImportRecord) => !item.plan?.mail?.length || mailRouting[item.revision] !== undefined
  // The plan the archive names, made here from its limits when no plan has that name.
  const planBody = (item: CpanelImportRecord) => ({
    ...(selectedPlanId === SOURCE_PLAN ? { planFromSource: true } : { planId: selectedPlanId }),
    cleanup: cleanupIndices(item.plan?.cleanup ?? [], cleanup[item.revision]),
    importMailRouting: mailRouting[item.revision] ?? false,
  })
  const [upload, setUpload] = useState<UploadProgress | null>(null)
  const [syncPending, setSyncPending] = useState('')
  const [switching, setSwitching] = useState<string | null>(null)
  const [reviewRevision, setReviewRevision] = useState<string | null>(null)
  const syncReview = !stale && reviewRevision ? workspace?.cpanelImports.find(
    item => item.revision === reviewRevision && item.state === 'imported'
      && (item.origin === 'ssh' || item.origin === 'account') && item.syncReviewRequired,
  ) : undefined
  // An account record is synced with its sign-in, asked for again; `reviewed` carries an interrupted sync's review.
  const [signInFor, setSignInFor] = useState<{ readonly revision: string; readonly reviewed: boolean } | null>(null)
  const syncAccount = !stale && signInFor ? workspace?.cpanelImports.find(
    item => item.revision === signInFor.revision && item.state === 'imported' && item.origin === 'account',
  ) : undefined

  // Remote xPanel transfer state
  const [credLabel, setCredLabel] = useState('')
  const [credToken, setCredToken] = useState('')
  const [sourceUrl, setSourceUrl] = useState('')
  const [credChoice, setSourceCredId] = useState('')
  const sourceCredId = credChoice || credentials.items[0]?.id || ''
  const [sourceTlsPin, setSourceTlsPin] = useState('')
  const [liveMove, setLiveMove] = useState(false)
  const [submitting, setSubmitting] = useState(false)
  const [sessionChoice, setSelectedSessionId] = useState('')
  const [removeSession, setRemoveSession] = useState<TransferSessionEntry | null>(null)
  const activeSession = useMemo(
    () => workspace?.sessions.find(entry => entry.session.id === sessionChoice) ?? workspace?.sessions[0] ?? null,
    [workspace, sessionChoice],
  )

  const activeImport = useMemo(
    () => selectedImportId
      ? workspace?.cpanelImports.find(item => item.id === selectedImportId) ?? null
      : workspace?.cpanelImports[0] ?? null,
    [workspace, selectedImportId],
  )

  const archiveError = (err: unknown) => {
    const info = extractErrorInfo(err, locale)
    return info.unknownOutcome || err instanceof SyntaxError || err instanceof TypeError
      ? { title: t('states.unknownOutcomeTitle'), description: t('xwhmServer.transferTool.unknownResult'), tone: 'warn' as const }
      : { title: translate(locale, 'xwhmServer.transferTool.archiveRequestFailed'), description: info.message, tone: 'bad' as const }
  }

  const handleUploadArchive = async () => {
    if (!archiveFile || !archiveFile.size || submitting) return
    if (cpanelTargetUser.trim() && !isUsername(cpanelTargetUser.trim())) return
    setSubmitting(true)
    setUpload({ received: 0, total: archiveFile.size })
    try {
      const init = await apiPost<ArchiveCreated>(
        '/api/transfers/cpanel-imports',
        {
          filename: archiveFile.name,
          bytes: archiveFile.size,
          ...(cpanelTargetUser.trim() ? { targetUsername: cpanelTargetUser.trim() } : {}),
        },
      )
      const id = init?.cpanelImport?.id
      checkArchiveReply(init, id, 'uploading')
      const chunkBytes = init.chunkBytes
      if (!Number.isSafeInteger(chunkBytes) || chunkBytes <= 0) throw unconfirmedArchive()
      let offset = 0
      while (offset < archiveFile.size) {
        const slice = archiveFile.slice(offset, Math.min(archiveFile.size, offset + chunkBytes))
        const data = await readFileAsBase64Chunk(slice)
        const res = await apiPut<ArchiveReply & { received: number }>(
          `/api/transfers/cpanel-imports/${id}`,
          { offset, data },
        )
        offset = acknowledgedUpload(res, id, offset + slice.size, archiveFile.size)
        if (offset < archiveFile.size) setUpload({ received: offset, total: archiveFile.size })
      }
      setSelectedImportId(id)
      pushToast({ title: translate(locale, 'xwhmServer.transferTool.uploadCompleteWaitingInspectionResults'), tone: 'info' })
    } catch (err) {
      pushToast(archiveError(err))
    } finally {
      setUpload(null)
      await loadAll()
      setSubmitting(false)
    }
  }

  // An archive this server takes itself, from its inbox folder or a cPanel account, starts as `fetching`.
  const startFetch = async (send: () => Promise<ArchiveReply>, title: string): Promise<boolean> => {
    if (submitting) return false
    setSubmitting(true)
    try {
      const reply = await send()
      const id = reply?.cpanelImport?.id
      checkArchiveReply(reply, id, 'fetching')
      setSelectedImportId(id)
      pushToast({ title, description: translate(locale, 'xwhmServer.transferTool.checkArchiveRecordResult'), tone: 'info' })
      return true
    } catch (err) {
      pushToast(archiveError(err))
      return false
    } finally {
      await loadAll()
      setSubmitting(false)
    }
  }

  const handleInboxInspect = (filename: string) => void startFetch(
    () => apiPost<ArchiveCreated>('/api/transfers/cpanel-imports', {
      filename,
      inbox: true,
      ...(cpanelTargetUser.trim() ? { targetUsername: cpanelTargetUser.trim() } : {}),
    }),
    translate(locale, 'xwhmServer.transferTool.takingBackupServerFolder'),
  )

  const handleAccountFetch = (request: AccountFetch) => startFetch(
    () => apiPost<ArchiveReply>('/api/transfers/cpanel-imports/account', request),
    translate(locale, 'xwhmServer.transferTool.fetchingAccountCpanel'),
  )

  // The account is saved at once; the host restores the archive into it as a job.
  const submitImport = async (item: CpanelImportRecord) => {
    const reply = await apiPatch<ImportStarted>(`/api/transfers/cpanel-imports/${item.id}`, {
      expectedRevision: item.revision,
      action: 'import',
      ...planBody(item),
    })
    checkArchiveReply(reply, item.id, 'importing')
    return reply
  }

  const importJob = useJobRun()
  const handleExecuteImport = async () => {
    if (submitting || !activeImport || !canImport(activeImport) || !selectedPlanId || !mailReviewed(activeImport)) return
    setSubmitting(true)
    let started: ImportStarted | null = null
    try {
      started = await submitImport(activeImport)
      pushToast({
        title: translate(locale, 'xwhmServer.transferTool.importRequestAccepted'),
        description: translate(locale, 'xwhmServer.transferTool.checkArchiveRecordResult'),
        tone: 'info',
      })
    } catch (err) {
      pushToast(archiveError(err))
    } finally {
      await loadAll()
      setSubmitting(false)
    }
    // The record settles once the restore job ends; its meter shows the restore until then, and
    // the wizard is free again at once.
    if (started) void importJob.follow(Promise.resolve(started)).catch(err => pushToast(archiveError(err)))
  }

  // Each ready archive is imported on its own with the chosen plan; one refusal does not stop the rest.
  const readyImports = (workspace?.cpanelImports ?? []).filter(i => i.state === 'review' && i.conflicts.length === 0)
  const mailbox = activeImport ? mainInbox(activeImport) : undefined
  const batchReviewed = readyImports.every(mailReviewed)
  const handleImportAllReady = async () => {
    if (!selectedPlanId || readyImports.length === 0 || !batchReviewed) return
    setSubmitting(true)
    let accepted = 0
    const issues: string[] = []
    for (const item of readyImports) {
      try {
        await submitImport(item)
        accepted += 1
      } catch (err) {
        issues.push(`${item.filename}: ${archiveError(err).description}`)
      }
    }
    pushToast({
      title: translate(locale, 'xwhmServer.transferTool.importRequestsAcceptedAccepted', { accepted: formatCount(accepted, locale) }),
      description: issues.length ? issues.join('\n') : translate(locale, 'xwhmServer.transferTool.checkArchiveRecordsResults'),
      tone: issues.length ? 'warn' : 'info',
    })
    await loadAll()
    setSubmitting(false)
  }

  const handleSyncImport = async (item: CpanelImportRecord, reviewedPartial = false, signIn?: SignIn) => {
    if (stale || syncPending || Boolean(item.syncReviewRequired) !== reviewedPartial) return
    setSyncPending(item.id)
    try {
      const reply = await apiPatch<ArchiveReply>(`/api/transfers/cpanel-imports/${item.id}`, {
        expectedRevision: item.revision,
        action: 'sync',
        ...(reviewedPartial ? { reviewedPartial: true } : {}),
        // A dialog named what goes before this is sent.
        ...(item.syncReplaces ? { replaceChanges: true } : {}),
        ...signIn,
      })
      checkArchiveReply(reply, item.id, 'syncing')
      pushToast({
        title: translate(locale, 'xwhmServer.transferTool.syncRequestAccepted'),
        description: translate(locale, 'xwhmServer.transferTool.syncCopyFilesChangedSince'),
        tone: 'info',
      })
    } catch (err) {
      pushToast(archiveError(err))
    } finally {
      await loadAll()
      setSyncPending('')
    }
  }

  const handleDiscardImport = async (item: CpanelImportRecord) => {
    try {
      const reply = await apiPatch<{ readonly discarded: boolean }>(`/api/transfers/cpanel-imports/${item.id}`, {
        expectedRevision: item.revision,
        action: 'discard',
      })
      if (reply?.discarded !== true) throw unconfirmedArchive()
      pushToast({ title: translate(locale, 'xwhmServer.transferTool.importDiscarded'), tone: 'ok' })
      setSelectedImportId(current => current === item.id ? '' : current)
      await loadAll()
    } catch (err) {
      pushToast(archiveError(err))
    }
  }

  const handleSaveCredential = async () => {
    setSubmitting(true)
    try {
      await apiPost('/api/transfers/credentials', {
        label: credLabel.trim(),
        token: credToken.trim(),
        expectedRevision: credentials.revision,
      })
      setCredLabel('')
      setCredToken('')
      pushToast({ title: translate(locale, 'xwhmServer.transferTool.sourceCredentialSaved'), tone: 'ok' })
      await loadAll()
    } catch (err) {
      const info = extractErrorInfo(err, locale)
      pushToast({ title: t('states.actionFailed', { action: t('xwhmServer.transferTool.saveCredential') }), description: info.message, tone: 'bad' })
    } finally {
      setSubmitting(false)
    }
  }

  const [deletingCredential, setDeletingCredential] = useState<(typeof credentials.items)[number] | null>(null)
  const handleDeleteCredential = async (credential: (typeof credentials.items)[number]) => {
    try {
      await apiDelete(`/api/transfers/credentials/${credential.id}`, { expectedRevision: credentials.revision })
      await loadAll()
    } catch (err) {
      const info = extractErrorInfo(err, locale)
      pushToast({ title: t('states.actionFailed', { action: `${t('common.delete')}: ${credential.label}` }), description: info.message, tone: info.unknownOutcome ? 'warn' : 'bad' })
    }
  }

  const handleCreateSession = async () => {
    setSubmitting(true)
    try {
      const res = await apiPost<{ session: { id: string }; revision: string }>('/api/transfers/sessions', {
        auth: {
          kind: 'api-token',
          url: sourceUrl.trim(),
          tokenId: sourceCredId,
          tlsFingerprint: sourceTlsPin.trim() || null,
        },
        live: liveMove,
      })
      setSelectedSessionId(res.session.id)
      await apiPatch(`/api/transfers/sessions/${res.session.id}`, {
        expectedRevision: res.revision,
        action: 'discover',
      })
      pushToast({ title: translate(locale, 'xwhmServer.transferTool.transferSessionDiscovered'), tone: 'ok' })
      await loadAll()
    } catch (err) {
      const info = extractErrorInfo(err, locale)
      pushToast({ title: t('states.actionFailed', { action: t('xwhmServer.transferTool.connectDiscover') }), description: info.message, tone: 'bad' })
      await loadAll()
    } finally {
      setSubmitting(false)
    }
  }

  // Each action carries the revision of the row the operator acted on.
  const handleSessionAction = async (entry: TransferSessionEntry, action: 'stop' | 'cancel') => {
    setSubmitting(true)
    try {
      await apiPatch(`/api/transfers/sessions/${entry.session.id}`, { action, expectedRevision: entry.revision })
      pushToast({
        title: action === 'stop'
          ? translate(locale, 'xwhmServer.common.stopRequested')
          : translate(locale, 'xwhmServer.transferTool.transferSessionCancelled'),
        tone: 'ok',
      })
      await loadAll()
    } catch (err) {
      const info = extractErrorInfo(err, locale)
      pushToast({ title: t('states.actionFailed', { action: t(action === 'stop' ? 'xwhmServer.common.stop' : 'common.cancel') }), description: info.message, tone: info.unknownOutcome ? 'warn' : 'bad' })
    } finally {
      setSubmitting(false)
    }
  }

  const cpanelSteps = useMemo<WizardStep[]>(() => [
    {
      id: 'acquire',
      title: translate(locale, 'xwhmServer.transferTool.uploadFetchAccountBackup'),
      description: translate(locale, 'xwhmServer.transferTool.uploadAccountBackupCpanelDirectadmin'),
      blockedReason: activeImport ? undefined : translate(locale, 'xwhmServer.transferTool.uploadChooseArchiveFirst'),
      content: (
        <div className="space-y-6">
          <div className="ds-form">
            <div className="grid grid-cols-1 gap-4 @min-[32rem]/wizard:grid-cols-2">
              <Field label={<IsolatedText text={translate(locale, 'xwhmServer.transferTool.archiveFileTarTarGz')} tokens={['.tar', '.tar.gz', '.tar.zst']} />}>
                {({ id }) => (
                  <input
                    id={id}
                    type="file"
                    disabled={submitting}
                    accept=".tar,.tar.gz,.tgz,.tar.zst,.tzst,application/x-tar,application/gzip,application/zstd"
                    onChange={(e) => setArchiveFile(e.target.files?.[0] ?? null)}
                    className="ds-input"
                  />
                )}
              </Field>
              <Field
                label={translate(locale, 'xwhmServer.transferTool.destinationUsernameOptionalOverride')}
                problem={isUsername(cpanelTargetUser.trim()) ? null : t('forms.username')}
              >
                {({ id }) => (
                  <Input id={id} technicalLtr disabled={submitting} value={cpanelTargetUser} onChange={(e) => setCpanelTargetUser(e.target.value)} placeholder="account1" />
                )}
              </Field>
            </div>
            <div>
              <Button
                variant="primary"
                leadingIcon={<Upload className="size-4" />}
                loading={submitting}
                disabled={!archiveFile?.size || !workspace?.capabilities.cpanelImport || submitting}
                onClick={() => void handleUploadArchive()}
              >
                {translate(locale, 'xwhmServer.transferTool.uploadInspectArchive')}
              </Button>
            </div>
            {upload && <ArchiveUploadProgress locale={locale} {...upload} />}
          </div>

          <TransferInbox
            uploadLimit={workspace?.capabilities.cpanelUploadMaxBytes ?? 0}
            busy={submitting}
            enabled={Boolean(workspace?.capabilities.cpanelImport)}
            onInspect={handleInboxInspect}
          />

          <TransferAccountSource
            target={cpanelTargetUser}
            busy={submitting}
            enabled={Boolean(workspace?.capabilities.cpanelImport)}
            onBusy={setSubmitting}
            onFetch={handleAccountFetch}
          />

          <p className="border-t border-line pt-4 text-[14px] leading-(--ds-lh-14)">
            {t('xwhmServer.transferTool.wholeServer')}{' '}
            <Link to="/whm/move-server" className="text-accent underline underline-offset-2">{t('nav.pages.xwhm.move-server')}</Link>
          </p>
        </div>
      ),
    },
    {
      id: 'review',
      blockedReason: activeImport && !mailReviewed(activeImport) ? translate(locale, 'xwhmServer.transferTool.chooseMailRoutingFirst') : undefined,
      title: translate(locale, 'xwhmServer.transferTool.reviewMapPlan'),
      description: translate(locale, 'xwhmServer.transferTool.inspectUnmappedWarningsNameDomain'),
      content: (
        <div className="ds-form">
          <div className="grid gap-4 @min-[40rem]/wizard:grid-cols-2">
            <Field
              label={translate(locale, 'xwhmServer.transferTool.archiveImportRecord')}
              hint={activeImport && sourcePanel(activeImport) ? translate(locale, 'xwhmServer.transferTool.sourcePanelSourcepanel', { sourcePanel: sourcePanel(activeImport) ?? '' }) : undefined}
            >
              {({ id }) => (
                <Select
                  id={id}
                  value={activeImport?.id ?? ''}
                  onValueChange={setSelectedImportId}
                  disabled={(workspace?.cpanelImports.length ?? 0) === 0}
                  options={(workspace?.cpanelImports ?? []).map(item => ({
                    value: item.id,
                    label: `${item.filename} (${stateLabel(locale, item.state)})`,
                  }))}
                />
              )}
            </Field>
            <Field label={translate(locale, 'xwhmServer.common.targetHostingPlan')} required>
              {({ id }) => (
                <Select
                  id={id}
                  value={selectedPlanId}
                  onValueChange={setSelectedPlanId}
                  options={[
                    { value: SOURCE_PLAN, label: translate(locale, 'xwhmServer.transferTool.planArchiveNamesMadeHere') },
                    ...plans.map(p => ({ value: p.id, label: p.name })),
                  ]}
                />
              )}
            </Field>
          </div>

          {readyImports.length > 1 && (
            <div className="flex flex-wrap items-center gap-4">
              <Button variant="secondary" loading={submitting} disabled={submitting || !selectedPlanId || !batchReviewed} onClick={() => void handleImportAllReady()}>
                {translate(locale, 'xwhmServer.transferTool.importEveryReadyArchiveReadyimportscount', { readyImportsCount: formatCount(readyImports.length, locale) })}
              </Button>
              <span className="text-sm text-muted">
                {batchReviewed
                  ? translate(locale, 'xwhmServer.transferTool.archivesConflictsWaitTheirOwn')
                  : translate(locale, 'xwhmServer.transferTool.chooseMailRoutingEveryArchive')}
              </span>
            </div>
          )}

          {activeImport && (
            <div className="mt-2 grid min-w-0 gap-8 border-t border-line pt-6">
              {(activeImport.error || activeImport.conflicts.length > 0) && (
                <div className="grid min-w-0 gap-2 rounded-control border border-bad-line bg-bad-soft p-4 text-[13px] leading-(--ds-lh-13) text-bad wrap-anywhere">
                  {activeImport.error && <p>{activeImport.error}</p>}
                  {activeImport.conflicts.length > 0 && <p className="font-semibold">{translate(locale, 'xwhmServer.transferTool.conflictsDetected')}</p>}
                  {activeImport.conflicts.map((c, idx) => (
                    <p key={idx}>
                      {translate(locale, CONFLICT_KIND[c.kind])}: <Bdi className="font-mono">{c.value}</Bdi>
                      {c.pending && <> ({translate(locale, 'xwhmServer.transferTool.conflictPending')})</>}
                      {c.heldBy && <> ({translate(locale, 'xwhmServer.transferTool.conflictHeldBy', { name: c.heldBy })})</>}
                    </p>
                  ))}
                </div>
              )}
              {Boolean(activeImport.plan?.services?.length) && (
                <TransferServices services={activeImport.plan?.services ?? []} notices={activeImport.unmapped} />
              )}
              <TransferLost notices={activeImport.unmapped} />
              {Boolean(activeImport.plan?.applications?.length) && (
                <TransferApplications applications={activeImport.plan?.applications ?? []} />
              )}
              {mailbox && (
                <div className="grid min-w-0 gap-4">
                  <dl className="grid grid-cols-2 gap-4">
                    <div className="grid content-start gap-2 min-w-0">
                      <dt className="text-muted">{translate(locale, 'xwhmServer.transferTool.mainInbox')}</dt>
                      <dd><Bdi className="font-mono wrap-anywhere">{mailbox.address}</Bdi></dd>
                    </div>
                    <div className="grid content-start gap-2">
                      <dt className="text-muted">{translate(locale, 'xwhmServer.common.messages')}</dt>
                      <dd><Bdi>{formatCount(mailbox.messageCount, locale)}</Bdi></dd>
                    </div>
                  </dl>
                  {mailbox.passwordResetRequired && (
                    <p className="text-sm">{translate(locale, 'xwhmServer.transferTool.mailboxUsesPlansDefaultQuota')}</p>
                  )}
                </div>
              )}
              {canImport(activeImport) && hasChoices(activeImport) && (
                <Columns>
                  {Boolean(activeImport.plan?.mail?.length) && (
                    <TransferMailRouting
                      rows={activeImport.plan?.mail ?? []}
                      selection={mailRouting[activeImport.revision]}
                      disabled={submitting}
                      onChange={choice => {
                        setMailRouting(prev => ({ ...prev, [activeImport.revision]: choice }))
                      }}
                    />
                  )}
                  {Boolean(activeImport.plan?.cleanup?.length) && (
                    <TransferCleanup
                      rows={activeImport.plan?.cleanup ?? []}
                      selected={cleanup[activeImport.revision]}
                      disabled={submitting}
                      onChange={selection => {
                        setCleanup(prev => ({ ...prev, [activeImport.revision]: selection }))
                      }}
                    />
                  )}
                </Columns>
              )}
              {activeImport.sourceLeftover && (
                <p className="text-sm text-warn">
                  <IsolatedText
                    text={translate(locale, 'xwhmServer.transferTool.sourceServerKeptBackupFile', { sourceLeftover: activeImport.sourceLeftover })}
                    tokens={[activeImport.sourceLeftover]}
                  />
                </p>
              )}
              {activeImport.result?.cleanupTrashId && (
                <p className="text-sm">{translate(locale, 'xwhmServer.transferTool.originalsAccountsTrash')}</p>
              )}
              {activeImport.unmapped.length > 0 && <TransferWork key={activeImport.id} notices={activeImport.unmapped} />}
            </div>
          )}
        </div>
      ),
    },
    {
      id: 'import',
      title: translate(locale, 'xwhmServer.transferTool.executeImport'),
      description: translate(locale, 'xwhmServer.transferTool.checkChoicesThenStart'),
      blockedReason: activeImport && canImport(activeImport) ? undefined : translate(locale, 'xwhmServer.transferTool.onlyArchiveUnderReviewImports'),
      content: activeImport && (
        <dl className="grid grid-cols-1 gap-x-6 gap-y-4 @min-[32rem]/wizard:grid-cols-2 @min-[48rem]/wizard:grid-cols-3">
          {([
            ['xwhmServer.transferTool.selectedArchive', <span className="inline-flex flex-wrap items-center gap-2"><Bdi className="font-mono wrap-anywhere">{activeImport.filename}</Bdi><ArchiveState locale={locale} state={activeImport.state} /></span>],
            ['xwhmServer.transferTool.accountHere', <Bdi className="font-mono wrap-anywhere">{activeImport.targetUsername ?? '—'}</Bdi>],
            ['xwhmServer.transferTool.plan', selectedPlanId === SOURCE_PLAN ? translate(locale, 'xwhmServer.transferTool.planArchiveNamesMadeHere') : <Bdi>{plans.find(plan => plan.id === selectedPlanId)?.name ?? '—'}</Bdi>],
            ['xwhmServer.transferTool.mailRules', translate(locale, !activeImport.plan?.mail?.length ? 'xwhmServer.transferTool.mailRulesNone'
              : mailRouting[activeImport.revision] ? 'xwhmServer.transferMailRouting.applyMailRules' : 'xwhmServer.transferMailRouting.skipRulesRejectUnknownRecipients')],
            ['xwhmServer.transferTool.conflicts', formatCount(activeImport.conflicts.length, locale)],
            ['xwhmServer.transferTool.leftByHand', formatCount(manualWork({ state: 'review', notices: activeImport.unmapped, checks: [] }).length, locale)],
          ] satisfies [string, ReactNode][]).map(([label, value]) => (
            <div key={label} className="grid min-w-0 content-start gap-2">
              <dt className="text-[13px] leading-(--ds-lh-13) text-muted">{translate(locale, label)}</dt>
              <dd className="text-[14px] leading-(--ds-lh-14) font-medium text-text">{value}</dd>
            </div>
          ))}
        </dl>
      ),
    },
  ], [locale, archiveFile, upload, cpanelTargetUser, submitting, workspace, activeImport, plans, selectedPlanId, cleanup, mailRouting])

  const sessionColumns = useMemo<DataTableColumn<TransferSessionEntry>[]>(() => [
    {
      id: 'source',
      header: translate(locale, 'xwhmServer.transferTool.sourceServer'),
      cell: row => <span className="font-mono font-medium"><Bdi>{row.summary.source || row.session.id}</Bdi></span>,
      mobileRole: 'primary',
    },
    {
      id: 'counts',
      header: translate(locale, 'xwhmServer.common.accounts'),
      cell: row => (
        <span className="tabular-nums text-text-2">
          {formatCount(row.summary.selectedCount, locale)} / {formatCount(row.summary.foundCount, locale)}
        </span>
      ),
      mobileRole: 'metric',
    },
    {
      id: 'state',
      header: t('common.status'),
      cell: row => <StatusBadge tone={sessionStateTone(row.session.state)} label={stateLabel(locale, row.session.state)} />,
      mobileRole: 'secondary',
    },
    {
      id: 'createdAt',
      header: translate(locale, 'xwhmServer.common.created'),
      cell: row => <DateCell>{formatTimestamp(row.session.createdAt, locale)}</DateCell>,
    },
  ], [locale, t])

  const sessionActions: readonly RowAction<TransferSessionEntry>[] = [
    {
      id: 'open',
      action: row => (
        <Button variant="ghost" size="sm" onClick={() => setSelectedSessionId(row.session.id)}>
          {translate(locale, 'xwhmServer.common.open')}
        </Button>
      ),
    },
    {
      id: 'end',
      action: row => TRANSFER_SETUP_STATES.includes(row.session.state) ? (
        <Button variant="ghost" size="sm" disabled={submitting} onClick={() => void handleSessionAction(row, 'cancel')}>
          {t('common.cancel')}
        </Button>
      ) : row.session.state === 'applying' && (
        <Button
          variant="secondary"
          size="sm"
          leadingIcon={<Square className="size-4" />}
          disabled={submitting}
          onClick={() => void handleSessionAction(row, 'stop')}
        >
          {translate(locale, 'xwhmServer.common.stop')}
        </Button>
      ),
    },
    {
      id: 'delete',
      action: row => TRANSFER_FINAL_STATES.includes(row.session.state) && (
        <Button variant="ghost" size="sm" leadingIcon={<Trash2 className="size-4" />} disabled={submitting} onClick={() => setRemoveSession(row)}>
          {t('common.delete')}
        </Button>
      ),
    },
  ]

  const importColumns = useMemo<DataTableColumn<CpanelImportRecord>[]>(() => [
    {
      id: 'filename',
      header: translate(locale, 'xwhmServer.common.archive'),
      cell: row => <span className="font-mono font-medium"><Bdi>{row.filename}</Bdi></span>,
      mobileRole: 'primary',
    },
    {
      id: 'origin',
      header: translate(locale, 'xwhmServer.transferTool.origin'),
      cell: row => <StatusBadge tone="neutral" label={originLabel(locale, row.origin)} />,
      mobileRole: 'secondary',
    },
    {
      id: 'state',
      header: t('common.status'),
      cell: row => (
        <div className="space-y-1">
          <ArchiveState locale={locale} state={row.state} />
          {row.state === 'imported' && Boolean(row.result?.notArrived) && (
            <StatusBadge tone="bad" label={translate(locale, 'xwhmServer.transferReport.notComplete')} />
          )}
          {row.state === 'imported' && row.syncReviewRequired && (
            <StatusBadge tone="warn" label={translate(locale, 'xwhmServer.transferTool.syncOutcomeUnconfirmed')} />
          )}
          {row.switched && <StatusBadge tone="ok" label={translate(locale, 'xwhmServer.importSwitch.runsHere')} />}
          {row.syncError ? (
            <p className="wrap-anywhere text-[12px] text-bad">{row.syncError}</p>
          ) : row.lastSync ? (
            <p className="text-[12px] text-text-2">
              {translate(locale, 'xwhmServer.transferTool.lastSynced')} <Bdi>{formatDateTime(row.lastSync.at, locale)}</Bdi>
            </p>
          ) : null}
        </div>
      ),
      mobileRole: 'metric',
    },
  ], [locale, t])

  async function handleReport(row?: CpanelImportRecord) {
    try {
      await downloadReport(locale, row?.id ?? null)
    } catch (e) {
      pushToast({ title: translate(locale, 'xwhmServer.transferReport.downloadFailed'), description: e instanceof Error ? e.message : undefined, tone: 'bad' })
    }
  }

  const importActions: readonly RowAction<CpanelImportRecord>[] = [
    {
      id: 'report',
      action: row => (row.state === 'imported' || row.state === 'failed') && (
        <Button variant="ghost" size="sm" leadingIcon={<Download className="size-4" />} onClick={() => void handleReport(row)}>
          {translate(locale, 'xwhmServer.transferReport.download')}
        </Button>
      ),
    },
    {
      id: 'switch',
      action: row => row.sourceFetchedAt && row.state === 'imported' && (
        <Button variant="ghost" size="sm" leadingIcon={<ArrowLeftRight className="size-4" />} onClick={() => setSwitching(row.id)}>
          {translate(locale, 'xwhmServer.importSwitch.open')}
        </Button>
      ),
    },
    {
      id: 'sync',
      action: row => row.sourceFetchedAt && row.state === 'imported' && !row.switched && (
        <Button
          variant="secondary"
          size="sm"
          leadingIcon={<RefreshCw className="size-4" />}
          loading={syncPending === row.id}
          disabled={stale || Boolean(syncPending)}
          onClick={() => row.syncReviewRequired || row.syncReplaces ? setReviewRevision(row.revision)
            : row.origin === 'account' ? setSignInFor({ revision: row.revision, reviewed: false })
              : void handleSyncImport(row)}
        >
          {row.syncReviewRequired
            ? translate(locale, 'xwhmServer.transferTool.reviewBeforeRetry')
            : translate(locale, 'xwhmServer.common.syncChanges')}
        </Button>
      ),
    },
    {
      id: 'delete',
      action: row => (
        <Button
          variant="ghost"
          size="sm"
          leadingIcon={<Trash2 className="size-4" />}
          disabled={row.state === 'syncing' || syncPending === row.id}
          onClick={() => void handleDiscardImport(row)}
        >
          {row.state === 'queued' ? translate(locale, 'xwhmServer.transferTool.removeQueue') : t('common.delete')}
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
        secondaryActions={[
          {
            id: 'refresh',
            label: t('common.refresh'),
            icon: <RefreshCw className="size-4" />,
            onSelect: () => {
              void loadAll()
            },
          },
        ]}
      />

      {error ? (
        <ErrorState message={error.message} unknownOutcome={error.unknownOutcome} onRetry={() => void loadAll()} />
      ) : loading ? (
        <Skeleton heightClass="h-72" />
      ) : (
        <Tabs
          defaultValue="cpanel"
          items={[
            {
              value: 'cpanel',
              label: translate(locale, 'xwhmServer.transferTool.accountBackupImport'),
              content: (
                <div className="space-y-6">
                  {stale && <p role="alert" className="text-warn">{translate(locale, 'xwhmServer.transferTool.couldNotRefreshArchiveList')}</p>}
                  <Wizard
                    steps={cpanelSteps}
                    submitting={submitting}
                    submitLabel={translate(locale, 'xwhmServer.transferTool.startImport')}
                    onSubmit={handleExecuteImport}
                  />
                  {importJob.job && <JobProgress job={importJob.job} />}
                  <RunningJobs kindPrefix="restore.cpanel-import" except={importJob.job?.id} />

                  <DataTable
                    rows={workspace?.cpanelImports ?? []}
                    columns={importColumns}
                    rowActions={importActions}
                    getRowId={r => r.id}
                    getRowLabel={r => r.filename}
                    searchable={(workspace?.cpanelImports.length ?? 0) > 10}
                    toolbarExtra={workspace?.cpanelImports.some(r => r.state === 'imported' || r.state === 'failed') && (
                      <Button variant="secondary" size="sm" leadingIcon={<Download className="size-4" />} onClick={() => void handleReport()}>
                        {translate(locale, 'xwhmServer.transferReport.downloadAll')}
                      </Button>
                    )}
                    emptyTitle={translate(locale, 'xwhmServer.transferTool.noCpanelImportsYet')}
                  />
                  <ConfirmDialog
                    reversible={false}
                    open={Boolean(syncReview)}
                    onOpenChange={open => { if (!open) setReviewRevision(null) }}
                    title={translate(locale, syncReview?.syncReviewRequired
                      ? 'xwhmServer.transferTool.reviewInterruptedSync'
                      : 'xwhmServer.transferTool.replaceWrittenHere')}
                    description={syncWarning(syncReview, locale)}
                    targetLabel={syncReview?.targetUsername || (syncReview?.filename ?? '')}
                    confirmLabel={translate(locale, syncReview?.syncReviewRequired
                      ? 'xwhmServer.transferTool.retrySync'
                      : 'xwhmServer.transferTool.syncAndReplace')}
                    destructive
                    onConfirm={() => syncReview && (syncReview.origin === 'account'
                      ? setSignInFor({ revision: syncReview.revision, reviewed: Boolean(syncReview.syncReviewRequired) })
                      : handleSyncImport(syncReview, Boolean(syncReview.syncReviewRequired)))}
                  />
                  <ImportSwitch
                    item={workspace?.cpanelImports.find(row => row.id === switching) ?? null}
                    onClose={() => setSwitching(null)}
                    onChanged={loadAll}
                  />
                  <AccountSignInDialog
                    account={syncAccount?.account ?? null}
                    onClose={() => setSignInFor(null)}
                    onSubmit={signIn => {
                      setSignInFor(null)
                      if (syncAccount && signInFor) void handleSyncImport(syncAccount, signInFor.reviewed, signIn)
                    }}
                  />
                </div>
              ),
            },
            {
              value: 'remote',
              label: translate(locale, 'xwhmServer.transferTool.xpanelServerTransfer'),
              content: (
                <div className="space-y-6">
                  <Columns split="5:7">
                    <Card>
                      <CardHeader title={translate(locale, 'xwhmServer.transferTool.sourceApiCredentials')} />
                      <CardBody className="ds-form">
                        <Field label={translate(locale, 'xwhmServer.common.label')}>
                          {({ id }) => <Input id={id} value={credLabel} onChange={(e) => setCredLabel(e.target.value)} placeholder="prod-eu-1" />}
                        </Field>
                        <Field label={translate(locale, 'xwhmServer.transferTool.sourceRootApiToken')}>
                          {({ id }) => <Input id={id} type="password" allowPasswordToggle technicalLtr value={credToken} onChange={(e) => setCredToken(e.target.value)} placeholder="xp_..." />}
                        </Field>
                        <div className="flex flex-wrap items-center gap-2">
                          <Button variant="secondary" loading={submitting} disabled={!credLabel.trim() || !credToken.trim()} onClick={() => void handleSaveCredential()}>
                            {translate(locale, 'xwhmServer.transferTool.saveCredential')}
                          </Button>
                          {credentials.items.map(c => (
                            <Button
                              key={c.id}
                              variant="ghost"
                              size="sm"
                              aria-label={`${t('common.delete')}: ${c.label}`}
                              onClick={() => setDeletingCredential(c)}
                            >
                              {c.label} ×
                            </Button>
                          ))}
                        </div>
                      </CardBody>
                    </Card>

                    <Card>
                      <CardHeader title={translate(locale, 'xwhmServer.transferTool.startDiscoverySession')} />
                      <CardBody className="grid grid-cols-1 items-start gap-4 sm:grid-cols-2">
                        <Field label={translate(locale, 'xwhmServer.transferTool.sourceUrlHttps')}>
                          {({ id }) => <Input id={id} technicalLtr value={sourceUrl} onChange={(e) => setSourceUrl(e.target.value)} placeholder="https://source.example.com:2087" />}
                        </Field>
                        <Field label={translate(locale, 'xwhmServer.transferTool.storedCredential')}>
                          {({ id }) => (
                            <Select
                              id={id}
                              value={sourceCredId}
                              onValueChange={setSourceCredId}
                              options={credentials.items.map(c => ({ value: c.id, label: `${c.label} (${c.fingerprint})` }))}
                            />
                          )}
                        </Field>
                        <Field className="sm:col-span-2" label={translate(locale, 'xwhmServer.transferTool.tlsSha256FingerprintOptional')}>
                          {({ id }) => <Input id={id} technicalLtr value={sourceTlsPin} onChange={(e) => setSourceTlsPin(e.target.value)} />}
                        </Field>
                        {workspace?.capabilities.live && (
                          <Switch
                            className="sm:col-span-2"
                            checked={liveMove}
                            onCheckedChange={setLiveMove}
                            label={translate(locale, 'xwhmServer.transferTool.liveTransferShortCutover')}
                            description={translate(locale, 'xwhmServer.transferTool.sourceMustLinkedServerAfter')}
                          />
                        )}
                        <Button
                          variant="primary"
                          className="sm:col-span-2"
                          loading={submitting}
                          disabled={!workspace?.capabilities.discover || !sourceUrl.trim() || !sourceCredId}
                          aria-describedby={workspace?.capabilities.execute ? undefined : 'transfer-run-unavailable'}
                          onClick={() => void handleCreateSession()}
                        >
                          {translate(locale, 'xwhmServer.transferTool.connectDiscover')}
                        </Button>
                        {workspace && !workspace.capabilities.execute && (
                          <p id="transfer-run-unavailable" className="text-sm text-muted sm:col-span-2">
                            {translate(locale, 'xwhmServer.transferTool.discoveryConflictReviewRunHere')}
                          </p>
                        )}
                      </CardBody>
                    </Card>
                  </Columns>

                  <ConfirmDialog
                    reversible={false}
                    open={deletingCredential !== null}
                    onOpenChange={open => { if (!open) setDeletingCredential(null) }}
                    title={translate(locale, 'xwhmServer.transferTool.deleteCredential')}
                    description={translate(locale, 'xwhmServer.transferTool.credentialDeletedEnterAgain')}
                    targetLabel={deletingCredential?.label ?? ''}
                    confirmLabel={t('common.delete')}
                    destructive
                    onConfirm={async () => { if (deletingCredential) await handleDeleteCredential(deletingCredential) }}
                  />
                  <DataTable
                    rows={workspace?.sessions ?? []}
                    columns={sessionColumns}
                    rowActions={sessionActions}
                    getRowId={r => r.session.id}
                    getRowLabel={r => r.summary.source || r.session.id}
                    emptyTitle={translate(locale, 'xwhmServer.transferTool.noTransferSessions')}
                  />

                  {activeSession && TRANSFER_SETUP_STATES.includes(activeSession.session.state) && (
                    <TransferSessionWizard
                      key={activeSession.session.id}
                      entry={activeSession}
                      locale={locale}
                      canDiscover={workspace?.capabilities.discover ?? false}
                      canRun={workspace?.capabilities.execute ?? false}
                      localPlans={plans.map(p => p.name)}
                      onChanged={loadAll}
                    />
                  )}

                  {activeSession && !TRANSFER_SETUP_STATES.includes(activeSession.session.state) && (
                    <TransferRunPanel key={activeSession.session.id} entry={activeSession} locale={locale} onChanged={loadAll} />
                  )}

                  <ConfirmDialog
                    reversible={false}
                    open={removeSession !== null}
                    onOpenChange={(open) => { if (!open) setRemoveSession(null) }}
                    title={translate(locale, 'xwhmServer.transferTool.removeTransferSession')}
                    description={translate(locale, 'xwhmServer.transferTool.sessionResultsDeletedCopiedAccounts')}
                    targetLabel={removeSession?.summary.source || (removeSession?.session.id ?? '')}
                    confirmLabel={t('common.delete')}
                    destructive
                    onConfirm={async () => {
                      if (!removeSession) return
                      await apiDelete(`/api/transfers/sessions/${removeSession.session.id}`, { expectedRevision: removeSession.revision })
                      pushToast({ title: translate(locale, 'xwhmServer.transferTool.transferSessionRemoved'), tone: 'ok' })
                      await loadAll()
                    }}
                  />
                </div>
              ),
            },
          ]}
        />
      )}
    </div>
  )
}
