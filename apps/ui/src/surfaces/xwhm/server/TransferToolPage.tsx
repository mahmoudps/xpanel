import { RefreshCw, Square, Trash2, Upload } from 'lucide-react'
import { useMemo, useState } from 'react'
import {
  Bdi,
  Button,
  Card,
  CardBody,
  CardHeader,
  ConfirmDialog,
  DataTable,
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
  type WizardStep,
} from '../../../components/index.ts'
import { ApiError, apiDelete, apiGet, apiPatch, apiPost, apiPut } from '../../../lib/api-client.ts'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { useJobRun, type JobStarted } from '../../../lib/jobs.ts'
import { JobProgress, ProgressBar, RunningJobs } from '../../../components/ProgressMeter.tsx'
import { formatBytes, formatDateTime } from '../../../lib/formatters.ts'
import type { LocaleCode } from '../../../lib/types.ts'
import {
  bi,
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
import { TransferSourcePlan, type SourceInventory } from './TransferSourcePlan.tsx'
import { TransferCleanup, cleanupIndices, type CleanupRow } from './TransferCleanup.tsx'
import { TransferMailRouting, type DomainMail } from './TransferMailRouting.tsx'
import { TransferInbox } from './TransferInbox.tsx'
import { AccountSignInDialog, TransferAccountSource, type AccountFetch, type SignIn } from './TransferAccountSource.tsx'
import { stateLabel } from '../../../lib/state-labels.ts'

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
  /** Set once the account can be synced; another panel only makes whole backups. */
  readonly sourceFetchedAt?: number | null
  readonly lastSync?: { readonly at: string } | null
  readonly syncError?: string | null
  readonly syncReviewRequired?: boolean
  readonly bytes: number | null
  readonly sha256: string | null
  readonly conflicts: readonly { readonly kind: 'username' | 'domain' | 'database' | 'database-user'; readonly value: string }[]
  readonly unmapped: readonly { readonly tag: string; readonly code: string; readonly message: string }[]
  readonly error: string | null
  readonly plan?: {
    readonly format?: string
    readonly cleanup?: readonly CleanupRow[]
    readonly mail?: readonly DomainMail[]
    readonly mailboxes?: readonly {
      readonly mainInbox?: boolean
      readonly address: string
      readonly messageCount?: number
      readonly passwordResetRequired: boolean
    }[]
  } | null
  readonly result?: { readonly cleanupTrashId?: string | null } | null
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
  const label = bi(locale, 'Archive upload', 'رفع الأرشيف')
  if (received === 0) return <p role="status">{bi(locale, 'Preparing archive upload…', 'جارٍ التحضير لرفع الأرشيف…')}</p>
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
const hasImportChoices = (item: CpanelImportRecord) => Boolean(item.plan?.cleanup?.length || item.plan?.mail?.length || mainInbox(item))

// The panel that made the archive, as the agent read it from the archive itself.
const SOURCE_PANELS: Readonly<Record<string, string>> = {
  cpmove: 'cPanel',
  backup: 'cPanel',
  directadmin: 'DirectAdmin',
  hestia: 'HestiaCP',
  plesk: 'Plesk',
  cyberpanel: 'CyberPanel',
}

const sourcePanel = (item: CpanelImportRecord): string | undefined => SOURCE_PANELS[item.plan?.format ?? '']

/** Where the archive of a record came from, in the reader's words. */
export function originLabel(locale: LocaleCode, origin: CpanelImportRecord['origin']): string {
  switch (origin) {
    case 'upload': return bi(locale, 'Browser upload', 'رفع من المتصفح')
    case 'ssh': return 'SSH'
    case 'inbox': return bi(locale, 'Server folder', 'مجلد على الخادم')
    case 'account': return bi(locale, 'cPanel account', 'حساب cPanel')
    default: return origin
  }
}

type SourceLimit = number | 'unlimited'

interface CpanelSourcePackage {
  readonly name: string
  readonly diskQuotaMb?: SourceLimit
  readonly bandwidthMbMonth?: SourceLimit
  readonly caps: Readonly<Record<string, SourceLimit>>
  readonly existsHere: boolean
}

type SettingValue = string | number | boolean | readonly string[] | Readonly<Record<string, string>> | null

interface CpanelSettingItem {
  readonly id: string
  readonly group: 'server' | 'php' | 'tweak' | 'feature-list'
  readonly source: readonly string[]
  readonly sourceValue: SettingValue
  readonly here: SettingValue
  readonly value: SettingValue
  readonly state: 'change' | 'same' | 'blocked' | 'not-mapped'
  readonly reason: string | null
  readonly notMapped?: readonly string[]
}

interface CpanelSettingsReview {
  readonly digest: string
  readonly items: readonly CpanelSettingItem[]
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

function settingLabel(item: CpanelSettingItem, locale: LocaleCode): string {
  switch (item.id) {
    case 'nameservers': return bi(locale, 'Nameservers', 'خوادم الأسماء')
    case 'adminEmail': return bi(locale, 'Server contact email', 'بريد التواصل للخادم')
    case 'defaultTtl': return bi(locale, 'Default DNS TTL', 'مدة TTL الافتراضية لـ DNS')
    case 'defaultPhpVersion': return bi(locale, 'Default PHP version', 'إصدار PHP الافتراضي')
    case 'sql.autotuneLimits': return bi(locale, 'Set open_files_limit and max_allowed_packet', 'ضبط open_files_limit وmax_allowed_packet')
    case 'sql.innodbBufferPoolByRam': return bi(locale, 'Size the InnoDB buffer pool from server memory', 'تحديد حجم InnoDB buffer pool من ذاكرة الخادم')
    default: return item.group === 'feature-list'
      ? bi(locale, `Feature list ${item.source[0] ?? ''}`, `قائمة المزايا ${item.source[0] ?? ''}`)
      : item.source.join(', ')
  }
}

function settingValueText(item: CpanelSettingItem, value: SettingValue, locale: LocaleCode): string {
  if (value === null) return item.group === 'feature-list' ? bi(locale, 'not here yet', 'غير موجودة هنا بعد') : '—'
  if (typeof value === 'boolean') return value ? bi(locale, 'on', 'مفعّل') : bi(locale, 'off', 'متوقف')
  if (Array.isArray(value)) {
    return item.group === 'feature-list'
      ? bi(locale, `${value.length} features off`, `${formatCount(value.length, locale)} من المزايا متوقفة`)
      : value.join(', ')
  }
  if (typeof value === 'object') return Object.entries(value).map(([k, v]) => `${k}=${v}`).join(', ')
  return String(value)
}

function settingStateBadge(item: CpanelSettingItem, locale: LocaleCode) {
  switch (item.state) {
    case 'change': return <StatusBadge tone="info" label={bi(locale, 'Changes here', 'يتغير هنا')} />
    case 'same': return <StatusBadge tone="ok" label={bi(locale, 'Already the same', 'مطابق بالفعل')} />
    case 'blocked': return <StatusBadge tone="warn" label={bi(locale, 'Cannot be taken', 'لا يمكن أخذه')} />
    default: return <StatusBadge tone="neutral" label={bi(locale, 'Not mapped', 'غير مقابل')} />
  }
}

function unmappedTag(tag: string, locale: LocaleCode): string {
  switch (tag) {
    case 'paused': return bi(locale, 'paused', 'متوقف')
    case 'reset': return bi(locale, 'new password', 'كلمة مرور جديدة')
    case 'partial': return bi(locale, 'partial', 'جزئي')
    case 'changed': return bi(locale, 'changed here', 'عُدّل هنا')
    case 'skipped': return bi(locale, 'skipped', 'لم يُنقل')
    default: return tag
  }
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
  const [sshHost, setSshHost] = useState('')
  const [sshPort, setSshPort] = useState('22')
  const [sshFingerprint, setSshFingerprint] = useState('')
  const [sshHostKeys, setSshHostKeys] = useState<readonly { readonly type: string; readonly fingerprint: string }[] | null>(null)
  const [sshInventory, setSshInventory] = useState<SourceInventory | null>(null)
  const [sshPackages, setSshPackages] = useState<readonly CpanelSourcePackage[] | null>(null)
  const [sshSettings, setSshSettings] = useState<CpanelSettingsReview | null>(null)
  const [transferKey, setTransferKey] = useState<{ readonly publicKey: string; readonly fingerprint: string } | null>(null)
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
      ? { title: t('states.unknownOutcomeTitle'), description: t('sourcePlan.unknownResult'), tone: 'warn' as const }
      : { title: bi(locale, 'Archive request failed', 'تعذّر تنفيذ طلب الأرشيف'), description: info.message, tone: 'bad' as const }
  }

  const handleUploadArchive = async () => {
    if (!archiveFile || !archiveFile.size || submitting) return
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
      pushToast({ title: bi(locale, 'Upload complete. Waiting for inspection results.', 'اكتمل الرفع. بانتظار نتيجة فحص الأرشيف.'), tone: 'info' })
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
      pushToast({ title, description: bi(locale, 'Check the archive record for the result.', 'تابع النتيجة في سجل الأرشيف.'), tone: 'info' })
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
    bi(locale, 'Taking the backup from the server folder', 'جارٍ أخذ النسخة الاحتياطية من مجلد الخادم'),
  )

  const handleAccountFetch = (request: AccountFetch) => startFetch(
    () => apiPost<ArchiveReply>('/api/transfers/cpanel-imports/account', request),
    bi(locale, 'Fetching the account from cPanel', 'جارٍ جلب الحساب من cPanel'),
  )

  const port = Number(sshPort)
  const validPort = Number.isInteger(port) && port > 0 && port <= 65535
  const canScan = Boolean(sshHost.trim() && validPort && workspace?.capabilities.cpanelImport)
  const pinnedSource = canScan && Boolean(sshFingerprint.trim())
  const canReadCpanel = pinnedSource && (!sshInventory || sshInventory.source.panel === 'cpanel')

  // Trust on first use: the source's host keys are shown, and root confirms one before any fetch.
  const handleSshScan = async () => {
    if (submitting || !canScan) return
    changeSource()
    setSubmitting(true)
    try {
      const res = await apiPost<{ hostKeys: readonly { type: string; fingerprint: string }[] }>('/api/transfers/cpanel-imports/ssh', {
        host: sshHost.trim(),
        port,
      })
      setSshHostKeys(res.hostKeys)
    } catch (err) {
      const info = extractErrorInfo(err, locale)
      pushToast({ title: t('states.errorDefaultTitle'), description: info.message, tone: 'bad' })
    } finally {
      setSubmitting(false)
    }
  }

  const handleShowTransferKey = async () => {
    try {
      setTransferKey(await apiGet<{ publicKey: string; fingerprint: string }>('/api/transfers/ssh-key'))
    } catch (err) {
      const info = extractErrorInfo(err, locale)
      pushToast({ title: t('states.errorDefaultTitle'), description: info.message, tone: 'bad' })
    }
  }

  const sshSource = () => ({
    host: sshHost.trim(),
    port,
    hostKeyFingerprint: sshFingerprint.trim(),
  })

  const changeSource = (fingerprint = '') => {
    setSshFingerprint(fingerprint)
    setSshInventory(null)
    setSshPackages(null)
    setSshSettings(null)
    if (!fingerprint) setSshHostKeys(null)
  }

  const handleSshAccounts = async () => {
    if (submitting || !pinnedSource) return
    setSubmitting(true)
    setSshInventory(null)
    setSshPackages(null)
    setSshSettings(null)
    try {
      setSshInventory(await apiPost<SourceInventory>('/api/transfers/cpanel-imports/ssh/accounts', sshSource()))
    } catch (err) {
      const info = extractErrorInfo(err, locale)
      pushToast({ title: t('states.errorDefaultTitle'), description: info.message, tone: 'bad' })
    } finally {
      setSubmitting(false)
    }
  }

  const handleSshPackages = async () => {
    if (submitting || !canReadCpanel) return
    setSubmitting(true)
    try {
      const res = await apiPost<{ packages: readonly CpanelSourcePackage[] }>('/api/transfers/cpanel-imports/ssh/packages', sshSource())
      setSshPackages(res.packages)
    } catch (err) {
      const info = extractErrorInfo(err, locale)
      pushToast({ title: t('states.errorDefaultTitle'), description: info.message, tone: 'bad' })
    } finally {
      setSubmitting(false)
    }
  }

  // Limits are read again from the source, so a plan always carries the package's own values.
  const handleImportPackages = async (names: readonly string[]) => {
    if (submitting || !canReadCpanel) return
    setSubmitting(true)
    try {
      const res = await apiPost<{ created: readonly string[]; existing: readonly string[] }>(
        '/api/transfers/cpanel-imports/ssh/packages/import',
        { ...sshSource(), names },
      )
      pushToast({
        title: bi(locale, `${res.created.length} plans made`, `أُنشئت ${formatCount(res.created.length, locale)} خطة`),
        description: res.existing.length > 0
          ? bi(locale, `Already here: ${res.existing.join(', ')}`, `موجودة هنا: ${res.existing.join('، ')}`)
          : undefined,
        tone: 'ok',
      })
      const created = new Set(res.created)
      setSshPackages(prev => prev?.map(p => (created.has(p.name) ? { ...p, existsHere: true } : p)) ?? null)
      loadAll()
    } catch (err) {
      const info = extractErrorInfo(err, locale)
      pushToast({ title: t('states.errorDefaultTitle'), description: info.message, tone: 'bad' })
    } finally {
      setSubmitting(false)
    }
  }

  const handleSshSettings = async () => {
    if (submitting || !canReadCpanel) return
    setSubmitting(true)
    try {
      setSshSettings(await apiPost<CpanelSettingsReview>('/api/transfers/cpanel-imports/ssh/settings', sshSource()))
    } catch (err) {
      const info = extractErrorInfo(err, locale)
      pushToast({ title: t('states.errorDefaultTitle'), description: info.message, tone: 'bad' })
    } finally {
      setSubmitting(false)
    }
  }

  // The source is read again and the review must still match, so nothing changes on stale values.
  const handleApplySettings = async (rows: readonly CpanelSettingItem[]) => {
    if (submitting || !canReadCpanel || !sshSettings) return
    const items = rows.filter(r => r.state === 'change').map(r => r.id)
    if (items.length === 0) {
      pushToast({ title: bi(locale, 'None of the selected settings changes anything here', 'لا يغيّر أي من الإعدادات المحددة شيئاً هنا'), tone: 'warn' })
      return
    }
    setSubmitting(true)
    try {
      const res = await apiPost<{ applied: readonly string[] }>(
        '/api/transfers/cpanel-imports/ssh/settings/apply',
        { ...sshSource(), digest: sshSettings.digest, items },
      )
      pushToast({ title: bi(locale, `${res.applied.length} settings taken`, `أُخذ ${formatCount(res.applied.length, locale)} من الإعدادات`), tone: 'ok' })
      setSshSettings(await apiPost<CpanelSettingsReview>('/api/transfers/cpanel-imports/ssh/settings', sshSource()))
      loadAll()
    } catch (err) {
      const info = extractErrorInfo(err, locale)
      pushToast({ title: t('states.errorDefaultTitle'), description: info.message, tone: 'bad' })
    } finally {
      setSubmitting(false)
    }
  }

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
    if (submitting || activeImport?.state !== 'review' || !selectedPlanId || !mailReviewed(activeImport)) return
    setSubmitting(true)
    let started: ImportStarted | null = null
    try {
      started = await submitImport(activeImport)
      pushToast({
        title: bi(locale, 'Import request accepted', 'قُبل طلب الاستيراد'),
        description: bi(locale, 'Check the archive record for the result.', 'تابع النتيجة في سجل الأرشيف.'),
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
      title: bi(locale, `Import requests accepted: ${accepted}`, `عدد طلبات الاستيراد المقبولة: ${formatCount(accepted, locale)}`),
      description: issues.length ? issues.join('\n') : bi(locale, 'Check the archive records for results.', 'تابع النتائج في سجلات الأرشيفات.'),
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
        ...signIn,
      })
      checkArchiveReply(reply, item.id, 'syncing')
      pushToast({
        title: bi(locale, 'Sync request accepted', 'قُبل طلب المزامنة'),
        description: bi(
          locale,
          'The sync will copy files changed since the last successful transfer and reload the imported databases.',
          'ستُنسخ الملفات التي تغيّرت منذ آخر نقل ناجح ويُعاد تحميل قواعد البيانات المستوردة.',
        ),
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
      pushToast({ title: bi(locale, 'Import discarded', 'تم تجاهل الاستيراد'), tone: 'ok' })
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
      pushToast({ title: bi(locale, 'Source credential saved', 'تم حفظ بيانات اعتماد المصدر'), tone: 'ok' })
      await loadAll()
    } catch (err) {
      const info = extractErrorInfo(err, locale)
      pushToast({ title: t('states.errorDefaultTitle'), description: info.message, tone: 'bad' })
    } finally {
      setSubmitting(false)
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
      pushToast({ title: bi(locale, 'Transfer session discovered', 'تم إنشاء واكتشاف جلسة النقل'), tone: 'ok' })
      await loadAll()
    } catch (err) {
      const info = extractErrorInfo(err, locale)
      pushToast({ title: t('states.errorDefaultTitle'), description: info.message, tone: 'bad' })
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
          ? bi(locale, 'Stop requested', 'طُلب الإيقاف')
          : bi(locale, 'Transfer session cancelled', 'أُلغيت جلسة النقل'),
        tone: 'ok',
      })
      await loadAll()
    } catch (err) {
      const info = extractErrorInfo(err, locale)
      pushToast({ title: t('states.errorDefaultTitle'), description: info.message, tone: info.unknownOutcome ? 'warn' : 'bad' })
    } finally {
      setSubmitting(false)
    }
  }

  const limitText = (value: SourceLimit | undefined, unit: string) =>
    value === undefined ? '—' : value === 'unlimited' ? bi(locale, 'Unlimited', 'غير محدود') : `${formatCount(value, locale)}${unit}`

  const sshPackageColumns: DataTableColumn<CpanelSourcePackage>[] = [
    {
      id: 'name',
      header: bi(locale, 'Package', 'الحزمة'),
      cell: p => (
        <div className="space-y-1">
          <div className="font-mono font-medium"><Bdi>{p.name}</Bdi></div>
          {p.existsHere && <StatusBadge tone="neutral" label={bi(locale, 'A plan here has this name', 'توجد هنا خطة بهذا الاسم')} />}
        </div>
      ),
      sortValue: p => p.name,
      mobileRole: 'primary',
    },
    {
      id: 'disk',
      header: bi(locale, 'Disk', 'المساحة'),
      align: 'end',
      cell: p => <span className="tabular-nums"><Bdi>{limitText(p.diskQuotaMb, ' MB')}</Bdi></span>,
      mobileRole: 'metric',
    },
    {
      id: 'bandwidth',
      header: bi(locale, 'Monthly bandwidth', 'النقل الشهري'),
      align: 'end',
      cell: p => <span className="tabular-nums"><Bdi>{limitText(p.bandwidthMbMonth, ' MB')}</Bdi></span>,
      mobileRole: 'secondary',
    },
    {
      id: 'databases',
      header: bi(locale, 'Databases', 'قواعد البيانات'),
      align: 'end',
      cell: p => <span className="tabular-nums"><Bdi>{limitText(p.caps.databases, '')}</Bdi></span>,
    },
    {
      id: 'mailboxes',
      header: bi(locale, 'Mailboxes', 'صناديق البريد'),
      align: 'end',
      cell: p => <span className="tabular-nums"><Bdi>{limitText(p.caps.mailboxes, '')}</Bdi></span>,
    },
  ]

  const settingColumns: DataTableColumn<CpanelSettingItem>[] = [
    {
      id: 'setting',
      header: bi(locale, 'Setting', 'الإعداد'),
      cell: item => (
        <div className="space-y-1">
          <div className="font-medium">{settingLabel(item, locale)}</div>
          <div className="text-xs text-muted font-mono"><Bdi>{item.source.join(', ')}</Bdi></div>
        </div>
      ),
      sortValue: item => settingLabel(item, locale),
      mobileRole: 'primary',
    },
    {
      id: 'here',
      header: bi(locale, 'Here now', 'هنا الآن'),
      cell: item => <Bdi>{settingValueText(item, item.here, locale)}</Bdi>,
      mobileRole: 'secondary',
    },
    {
      id: 'value',
      header: bi(locale, 'From the source', 'من المصدر'),
      cell: item => (
        <div className="space-y-1">
          <Bdi>{settingValueText(item, item.value, locale)}</Bdi>
          {(item.notMapped?.length ?? 0) > 0 && (
            <div className="text-xs text-muted">
              {bi(locale, 'Off on the source with no equivalent here: ', 'متوقفة على المصدر ولا مقابل لها هنا: ')}
              <Bdi>{item.notMapped?.join(', ')}</Bdi>
            </div>
          )}
        </div>
      ),
      mobileRole: 'metric',
    },
    {
      id: 'state',
      header: bi(locale, 'Status', 'الحالة'),
      cell: item => (
        <div className="space-y-1">
          {settingStateBadge(item, locale)}
          {item.reason && <div className="text-xs text-muted">{item.reason}</div>}
        </div>
      ),
      sortValue: item => item.state,
    },
  ]

  const unmappedSettingColumns: DataTableColumn<CpanelSettingItem>[] = [
    {
      id: 'setting',
      header: bi(locale, 'cPanel setting', 'إعداد cPanel'),
      cell: item => <span className="font-mono"><Bdi>{item.source.join(', ')}</Bdi></span>,
      sortValue: item => item.source.join(','),
      mobileRole: 'primary',
    },
    {
      id: 'value',
      header: bi(locale, 'Value on the source', 'القيمة على المصدر'),
      cell: item => <Bdi>{settingValueText(item, item.sourceValue, locale)}</Bdi>,
      mobileRole: 'secondary',
    },
    {
      id: 'reason',
      header: bi(locale, 'Why it is not taken', 'سبب عدم أخذه'),
      cell: item => item.reason ?? '',
      mobileRole: 'metric',
    },
  ]

  const cpanelSteps = useMemo<WizardStep[]>(() => [
    {
      id: 'acquire',
      title: bi(locale, 'Upload or fetch an account backup', 'رفع نسخة احتياطية لحساب أو جلبها'),
      description: bi(
        locale,
        'Upload an account backup from cPanel, DirectAdmin, HestiaCP, Plesk or CyberPanel, or choose one already copied onto this server; the panel is read from the archive. A cPanel account can also be fetched by signing in to it, or over SSH.',
        'ارفع نسخة احتياطية لحساب من cPanel أو DirectAdmin أو HestiaCP أو Plesk أو CyberPanel، أو اختر نسخة منسوخة مسبقًا إلى هذا الخادم؛ تُعرف اللوحة من الأرشيف نفسه. ويمكن أيضًا جلب حساب cPanel بتسجيل الدخول إليه أو عبر SSH.',
      ),
      content: (
        <div className="space-y-6">
          <div className="ds-form">
            <Field label={<IsolatedText text={bi(locale, 'Archive file (.tar, .tar.gz, .tar.zst)', 'ملف الأرشيف (.tar أو .tar.gz أو .tar.zst)')} tokens={['.tar', '.tar.gz', '.tar.zst']} />}>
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
            <Field label={bi(locale, 'Destination username (optional override)', 'اسم المستخدم المستهدف (اختياري)')}>
              {({ id }) => (
                <Input id={id} technicalLtr disabled={submitting} value={cpanelTargetUser} onChange={(e) => setCpanelTargetUser(e.target.value)} placeholder="account1" />
              )}
            </Field>
            <div>
              <Button
                variant="primary"
                leadingIcon={<Upload className="size-4" />}
                loading={submitting}
                disabled={!archiveFile?.size || !workspace?.capabilities.cpanelImport || submitting}
                onClick={() => void handleUploadArchive()}
              >
                {bi(locale, 'Upload & inspect archive', 'رفع وفحص الأرشيف')}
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

          <div className="border-t border-line pt-4 ds-form">
            <h3 className="text-[15px] font-semibold text-text">
              {bi(locale, 'Or fetch over SSH', 'أو الجلب عبر SSH')}
            </h3>
            <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
              <Field label={bi(locale, 'Remote host', 'المضيف البعيد')}>
                {({ id }) => <Input id={id} technicalLtr disabled={submitting} value={sshHost} onChange={(e) => { setSshHost(e.target.value); changeSource() }} />}
              </Field>
              <Field
                label={bi(locale, 'SSH port', 'منفذ SSH')}
                error={validPort ? null : bi(locale, 'Enter a port from 1 to 65535.', 'أدخل رقم منفذ من 1 إلى 65535.')}
              >
                {({ id, describedBy, invalid }) => (
                  <Input
                    id={id}
                    type="number"
                    technicalLtr
                    aria-describedby={describedBy}
                    aria-invalid={invalid || undefined}
                    min={1}
                    max={65535}
                    disabled={submitting}
                    value={sshPort}
                    onChange={event => {
                      setSshPort(event.target.value)
                      changeSource()
                    }}
                  />
                )}
              </Field>
              <Field label={bi(locale, 'Host key fingerprint', 'بصمة مفتاح المضيف')}>
                {({ id }) => <Input id={id} technicalLtr disabled={submitting} value={sshFingerprint} onChange={(e) => changeSource(e.target.value)} placeholder="SHA256:..." />}
              </Field>
            </div>
            <p className="text-sm text-muted">
              <IsolatedText
                text={bi(
                  locale,
                  'The source accepts this server through its transfer key: add the public key to /root/.ssh/authorized_keys on the source.',
                  'يقبل المصدر هذا الخادم عبر مفتاح النقل: أضف المفتاح العام إلى /root/.ssh/authorized_keys على المصدر.',
                )}
                tokens={['/root/.ssh/authorized_keys']}
              />
            </p>
            {transferKey && (
              <div className="grid gap-2">
                <Bdi className="font-mono text-sm break-all">{transferKey.publicKey}</Bdi>
                <span className="text-sm text-muted">
                  {bi(locale, 'Fingerprint', 'البصمة')}: <Bdi>{transferKey.fingerprint}</Bdi>
                </span>
              </div>
            )}
            {sshHostKeys && (
              <div className="grid gap-2" aria-live="polite">
                <p className="text-sm text-text">
                  {sshHostKeys.length > 0
                    ? bi(locale, 'Compare these host keys with the source before you trust one.', 'قارن مفاتيح المضيف هذه بالمصدر قبل أن تثق بأحدها.')
                    : bi(locale, 'The source offered no host key.', 'لم يعرض المصدر أي مفتاح مضيف.')}
                </p>
                <ul className="grid gap-2 p-0 list-none">
                  {sshHostKeys.map((key) => (
                    <li key={key.fingerprint} className="flex flex-wrap items-center gap-2">
                      <Bdi>{key.type}</Bdi>
                      <Bdi>{key.fingerprint}</Bdi>
                      <Button
                        variant="secondary"
                        size="sm"
                        aria-pressed={sshFingerprint === key.fingerprint}
                        disabled={submitting} onClick={() => changeSource(key.fingerprint)}
                      >
                        {bi(locale, 'Trust this key', 'الثقة بهذا المفتاح')}
                      </Button>
                    </li>
                  ))}
                </ul>
              </div>
            )}
            <div className="flex flex-wrap gap-2">
              <Button variant="secondary" onClick={() => void handleShowTransferKey()}>
                {bi(locale, 'Show transfer key', 'عرض مفتاح النقل')}
              </Button>
              <Button
                variant="secondary"
                loading={submitting}
                disabled={submitting || !canScan}
                onClick={() => void handleSshScan()}
              >
                {bi(locale, 'Scan host keys', 'فحص مفاتيح المضيف')}
              </Button>
              <Button
                variant="secondary"
                loading={submitting}
                disabled={submitting || !pinnedSource}
                onClick={() => void handleSshAccounts()}
              >
                {t('sourcePlan.discover')}
              </Button>
              <Button
                variant="secondary"
                loading={submitting}
                disabled={submitting || !canReadCpanel}
                onClick={() => void handleSshPackages()}
              >
                {bi(locale, 'List the source packages', 'عرض حزم المصدر')}
              </Button>
              <Button
                variant="secondary"
                loading={submitting}
                disabled={submitting || !canReadCpanel}
                onClick={() => void handleSshSettings()}
              >
                {bi(locale, 'Review the source server settings', 'مراجعة إعدادات خادم المصدر')}
              </Button>
            </div>
            {sshInventory && (
              <TransferSourcePlan
                key={JSON.stringify([sshHost, sshPort, sshFingerprint, cpanelTargetUser])}
                endpoint={sshSource()}
                inventory={sshInventory}
                target={cpanelTargetUser}
                busy={submitting}
                enabled={Boolean(workspace?.capabilities.cpanelImport)}
                onBusy={setSubmitting}
                onStarted={id => { setSelectedImportId(id); void loadAll() }}
              />
            )}
            {sshPackages && (
              <DataTable
                rows={sshPackages}
                columns={sshPackageColumns}
                getRowId={p => p.name}
                getRowLabel={p => p.name}
                selectable
                searchable={sshPackages.length > 10}
                bulkActions={[{
                  id: 'make-plans',
                  label: bi(locale, 'Make plans from the selected packages', 'إنشاء خطط من الحزم المحددة'),
                  onAction: rows => void handleImportPackages(rows.map(p => p.name)),
                }]}
                emptyTitle={bi(locale, 'The source has no packages', 'لا توجد حزم على المصدر')}
                emptyDescription={bi(locale, 'A package whose name a plan here has is kept as that plan.', 'الحزمة التي تحمل خطة هنا اسمها تبقى تلك الخطة.')}
              />
            )}
            {sshSettings && (
              <>
                <DataTable
                  rows={sshSettings.items.filter(i => i.state !== 'not-mapped')}
                  columns={settingColumns}
                  getRowId={i => i.id}
                  getRowLabel={i => settingLabel(i, locale)}
                  selectable
                  bulkActions={[{
                    id: 'take-settings',
                    label: bi(locale, 'Take the selected settings', 'أخذ الإعدادات المحددة'),
                    onAction: rows => void handleApplySettings(rows),
                  }]}
                  emptyTitle={bi(locale, 'No source setting has an equivalent here', 'لا مقابل هنا لأي إعداد من إعدادات المصدر')}
                  emptyDescription={bi(locale, 'Packages become plans through the package list above.', 'تصبح الحزم خططاً من قائمة الحزم أعلاه.')}
                />
                <DataTable
                  rows={sshSettings.items.filter(i => i.state === 'not-mapped')}
                  columns={unmappedSettingColumns}
                  getRowId={i => i.id}
                  getRowLabel={i => i.source.join(', ')}
                  searchable
                  scrollRegionLabel={bi(locale, 'Source settings not taken', 'إعدادات المصدر التي لا تُؤخذ')}
                  emptyTitle={bi(locale, 'Every source setting has an equivalent here', 'لكل إعداد على المصدر مقابل هنا')}
                />
              </>
            )}
          </div>
        </div>
      ),
    },
    {
      id: 'review',
      validate: () => Boolean(activeImport && mailReviewed(activeImport)),
      title: bi(locale, 'Review & map plan', 'المراجعة وتعيين الخطة'),
      description: bi(locale, 'Inspect unmapped warnings, name/domain conflicts, and select the local hosting plan.', 'راجع التحذيرات والتعارضات واختر خطة الاستضافة المحلية.'),
      content: (
        <div className="ds-form">
          <Field label={bi(locale, 'Archive import record', 'سجل استيراد الأرشيف')}>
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

          <Field label={bi(locale, 'Target hosting plan', 'خطة الاستضافة المستهدفة')}>
            {({ id }) => (
              <Select
                id={id}
                value={selectedPlanId}
                onValueChange={setSelectedPlanId}
                options={[
                  { value: SOURCE_PLAN, label: bi(locale, 'The plan the archive names (made here if missing)', 'الخطة المذكورة في الأرشيف (تُنشأ هنا إن لم توجد)') },
                  ...plans.map(p => ({ value: p.id, label: p.name })),
                ]}
              />
            )}
          </Field>

          {readyImports.length > 1 && (
            <div className="flex flex-wrap items-center gap-4">
              <Button variant="secondary" loading={submitting} disabled={submitting || !selectedPlanId || !batchReviewed} onClick={() => void handleImportAllReady()}>
                {bi(locale, `Import every ready archive (${readyImports.length})`, `استيراد كل الأرشيفات الجاهزة (${formatCount(readyImports.length, locale)})`)}
              </Button>
              <span className="text-sm text-muted">
                {batchReviewed
                  ? bi(locale, 'Archives with conflicts wait for their own review.', 'تنتظر الأرشيفات ذات التعارضات مراجعتها الخاصة.')
                  : bi(locale, 'Choose the mail routing of every archive before importing the group.', 'اختر توجيه البريد لكل أرشيف قبل استيراد المجموعة.')}
              </span>
            </div>
          )}

          {activeImport && (
            <div className="space-y-3 rounded-control bg-subtle border border-line p-4">
              <div className="flex flex-wrap items-center justify-between gap-2">
                <span className="font-mono text-[13px] font-semibold text-text">
                  <Bdi>{activeImport.filename}</Bdi>
                </span>
                <div className="flex flex-wrap items-center gap-2">
                  {sourcePanel(activeImport) && (
                    <StatusBadge
                      tone="neutral"
                      label={bi(locale, `Source panel: ${sourcePanel(activeImport)}`, `لوحة المصدر: ${sourcePanel(activeImport)}`)}
                    />
                  )}
                  <ArchiveState locale={locale} state={activeImport.state} />
                </div>
              </div>
              {activeImport.conflicts.length > 0 && (
                <div className="space-y-1">
                  <p className="text-[13px] font-semibold text-bad">{bi(locale, 'Conflicts detected', 'تم اكتشاف تعارضات')}</p>
                  {activeImport.conflicts.map((c, idx) => (
                    <p key={idx} className="text-[12px] text-bad font-mono">
                      <Bdi>{c.kind}: {c.value}</Bdi>
                    </p>
                  ))}
                </div>
              )}
              {mailbox && (
                <div className="grid min-w-0 gap-4">
                  <dl className="grid grid-cols-2 gap-4">
                    <div className="grid content-start gap-2 min-w-0">
                      <dt className="text-muted">{bi(locale, 'Main inbox', 'صندوق البريد الرئيسي')}</dt>
                      <dd><Bdi className="font-mono wrap-anywhere">{mailbox.address}</Bdi></dd>
                    </div>
                    <div className="grid content-start gap-2">
                      <dt className="text-muted">{bi(locale, 'Messages', 'الرسائل')}</dt>
                      <dd><Bdi>{formatCount(mailbox.messageCount, locale)}</Bdi></dd>
                    </div>
                  </dl>
                  {mailbox.passwordResetRequired && (
                    <p className="text-sm">{bi(locale,
                      'This mailbox uses the plan’s default quota. Set a new mailbox password after import.',
                      'تسري على هذا الصندوق حصة البريد الافتراضية للخطة. عيّن كلمة مرور جديدة للصندوق بعد الاستيراد.',
                    )}</p>
                  )}
                </div>
              )}
              {activeImport.state === 'review' && hasImportChoices(activeImport) && (
                <div className="grid min-w-0 gap-4">
                  {Boolean(activeImport.plan?.mail?.length) && <TransferMailRouting
                    rows={activeImport.plan?.mail ?? []}
                    selection={mailRouting[activeImport.revision]}
                    disabled={submitting}
                    onChange={choice => {
                      setMailRouting(prev => ({ ...prev, [activeImport.revision]: choice }))
                    }}
                  />}
                  {Boolean(activeImport.plan?.cleanup?.length) && <TransferCleanup
                    rows={activeImport.plan?.cleanup ?? []}
                    selected={cleanup[activeImport.revision]}
                    disabled={submitting}
                    onChange={selection => {
                      setCleanup(prev => ({ ...prev, [activeImport.revision]: selection }))
                    }}
                  />}
                </div>
              )}
              {activeImport.sourceLeftover && (
                <p className="text-sm text-warn">
                  <IsolatedText
                    text={bi(
                      locale,
                      `The source server kept the backup file ${activeImport.sourceLeftover}. Remove it there in cPanel’s File Manager.`,
                      `بقي ملف النسخة الاحتياطية ${activeImport.sourceLeftover} على الخادم المصدر. احذفه من هناك عبر مدير الملفات في cPanel.`,
                    )}
                    tokens={[activeImport.sourceLeftover]}
                  />
                </p>
              )}
              {activeImport.result?.cleanupTrashId && (
                <p className="text-sm">{bi(locale, 'The originals are in the account’s Trash.', 'النسخ الأصلية محفوظة في سلة مهملات الحساب.')}</p>
              )}
              {activeImport.unmapped.length > 0 && (
                <div className="space-y-1">
                  <p className="text-[13px] font-semibold text-warn">{bi(locale, 'Unmapped items', 'عناصر غير منقولة')}</p>
                  <ul className="ps-5 space-y-1 text-[12px] text-text-2">
                    {activeImport.unmapped.map((item, idx) => (
                      <li key={idx}>[{unmappedTag(item.tag, locale)}] {item.message}</li>
                    ))}
                  </ul>
                </div>
              )}
            </div>
          )}
        </div>
      ),
    },
    {
      id: 'import',
      title: bi(locale, 'Execute import', 'تنفيذ الاستيراد'),
      validate: () => Boolean(activeImport && activeImport.state === 'review' && selectedPlanId && mailReviewed(activeImport)),
      content: (
        <div className="space-y-3 text-[14px] text-text-2">
          <p>
            {bi(locale, 'Selected archive:', 'الأرشيف المحدد:')}{' '}
            <strong className="font-mono text-text"><Bdi>{activeImport?.filename ?? '—'}</Bdi></strong>
          </p>
          <p>
            {bi(locale, 'State:', 'الحالة:')}{' '}
            {activeImport ? <ArchiveState locale={locale} state={activeImport.state} /> : '—'}
          </p>
        </div>
      ),
    },
  ], [locale, archiveFile, upload, cpanelTargetUser, submitting, workspace, sshHost, sshPort, sshFingerprint, sshHostKeys, sshInventory, sshPackages, sshSettings, transferKey, activeImport, plans, selectedPlanId, cleanup, mailRouting])

  const sessionColumns = useMemo<DataTableColumn<TransferSessionEntry>[]>(() => [
    {
      id: 'source',
      header: bi(locale, 'Source server', 'الخادم المصدر'),
      cell: row => <span className="font-mono font-medium"><Bdi>{row.summary.source || row.session.id}</Bdi></span>,
      mobileRole: 'primary',
    },
    {
      id: 'counts',
      header: bi(locale, 'Accounts', 'الحسابات'),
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
      header: bi(locale, 'Created', 'تاريخ الإنشاء'),
      cell: row => <span data-ds-ts="true"><Bdi>{formatTimestamp(row.session.createdAt, locale)}</Bdi></span>,
    },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: row => (
        <div className="inline-flex flex-wrap justify-end gap-2">
          <Button variant="ghost" size="sm" onClick={() => setSelectedSessionId(row.session.id)}>
            {bi(locale, 'Open', 'فتح')}
          </Button>
          {TRANSFER_SETUP_STATES.includes(row.session.state) && (
            <Button
              variant="ghost"
              size="sm"
              disabled={submitting}
              onClick={() => void handleSessionAction(row, 'cancel')}
            >
              {t('common.cancel')}
            </Button>
          )}
          {row.session.state === 'applying' && (
            <Button
              variant="secondary"
              size="sm"
              leadingIcon={<Square className="size-4" />}
              disabled={submitting}
              onClick={() => void handleSessionAction(row, 'stop')}
            >
              {bi(locale, 'Stop', 'إيقاف')}
            </Button>
          )}
          {TRANSFER_FINAL_STATES.includes(row.session.state) && (
            <Button
              variant="ghost"
              size="sm"
              leadingIcon={<Trash2 className="size-4" />}
              disabled={submitting}
              onClick={() => setRemoveSession(row)}
            >
              {t('common.delete')}
            </Button>
          )}
        </div>
      ),
    },
  ], [locale, t, submitting, workspace])

  const importColumns = useMemo<DataTableColumn<CpanelImportRecord>[]>(() => [
    {
      id: 'filename',
      header: bi(locale, 'Archive', 'الأرشيف'),
      cell: row => <span className="font-mono font-medium"><Bdi>{row.filename}</Bdi></span>,
      mobileRole: 'primary',
    },
    {
      id: 'origin',
      header: bi(locale, 'Origin', 'المصدر'),
      cell: row => <StatusBadge tone="neutral" label={originLabel(locale, row.origin)} />,
      mobileRole: 'secondary',
    },
    {
      id: 'state',
      header: t('common.status'),
      cell: row => (
        <div className="space-y-1">
          <ArchiveState locale={locale} state={row.state} />
          {row.state === 'imported' && row.syncReviewRequired && (
            <StatusBadge tone="warn" label={bi(locale, 'Sync outcome unconfirmed', 'نتيجة المزامنة غير مؤكدة')} />
          )}
          {row.syncError ? (
            <p className="wrap-anywhere text-[12px] text-bad">{row.syncError}</p>
          ) : row.lastSync ? (
            <p className="text-[12px] text-text-2">
              {bi(locale, 'Last synced', 'آخر مزامنة')} <Bdi>{formatDateTime(row.lastSync.at, locale)}</Bdi>
            </p>
          ) : null}
        </div>
      ),
      mobileRole: 'metric',
    },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: row => (
        <div className="flex flex-wrap justify-end gap-2">
          {row.sourceFetchedAt && row.state === 'imported' && (
            <Button
              variant="secondary"
              size="sm"
              leadingIcon={<RefreshCw className="size-4" />}
              loading={syncPending === row.id}
              disabled={stale || Boolean(syncPending)}
              onClick={() => row.syncReviewRequired ? setReviewRevision(row.revision)
                : row.origin === 'account' ? setSignInFor({ revision: row.revision, reviewed: false })
                  : void handleSyncImport(row)}
            >
              {row.syncReviewRequired
                ? bi(locale, 'Review before retry', 'مراجعة قبل إعادة المحاولة')
                : bi(locale, 'Sync changes', 'مزامنة التغييرات')}
            </Button>
          )}
          <Button
            variant="ghost"
            size="sm"
            leadingIcon={<Trash2 className="size-4" />}
            disabled={row.state === 'syncing' || syncPending === row.id}
            onClick={() => void handleDiscardImport(row)}
          >
            {row.state === 'queued' ? bi(locale, 'Remove from queue', 'إزالة من الطابور') : t('common.delete')}
          </Button>
        </div>
      ),
    },
  ], [locale, t, stale, syncPending])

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
              label: bi(locale, 'cPanel Archive Import', 'استيراد أرشيف cPanel'),
              content: (
                <div className="space-y-6">
                  {stale && <p role="alert" className="text-warn">{bi(locale,
                    'Could not refresh the archive list. Refresh before retrying a request.',
                    'تعذّر تحديث قائمة الأرشيفات. حدّث القائمة قبل إعادة المحاولة.',
                  )}</p>}
                  <Wizard
                    steps={cpanelSteps}
                    dryRunPlan={
                      activeImport
                        ? [
                            `${activeImport.filename} (${stateLabel(locale, activeImport.state)})`,
                            `${bi(locale, 'Conflicts:', 'التعارضات:')} ${formatCount(activeImport.conflicts.length, locale)}`,
                            `${bi(locale, 'Unmapped notices:', 'ملاحظات غير منقولة:')} ${formatCount(activeImport.unmapped.length, locale)}`,
                          ]
                        : []
                    }
                    summaryItems={[
                      { label: bi(locale, 'Adapter', 'المحول'), value: workspace?.capabilities.cpanelImport ? t('states.verified') : t('states.hostGated') },
                      { label: bi(locale, 'Active archive', 'الأرشيف المحدد'), value: activeImport ? <Bdi>{activeImport.filename}</Bdi> : '—' },
                      { label: bi(locale, 'Imports', 'الاستيرادات'), value: formatCount(workspace?.cpanelImports.length ?? 0, locale) },
                    ]}
                    submitting={submitting}
                    submitLabel={bi(locale, 'Start import', 'بدء الاستيراد')}
                    onSubmit={handleExecuteImport}
                  />
                  {importJob.job && <JobProgress job={importJob.job} />}
                  <RunningJobs kindPrefix="restore.cpanel-import" except={importJob.job?.id} />

                  <DataTable
                    rows={workspace?.cpanelImports ?? []}
                    columns={importColumns}
                    getRowId={r => r.id}
                    getRowLabel={r => r.filename}
                    searchable={false}
                    emptyTitle={bi(locale, 'No cPanel imports yet', 'لا توجد عمليات استيراد بعد')}
                  />
                  <ConfirmDialog
                    reversible={false}
                    open={Boolean(syncReview)}
                    onOpenChange={open => { if (!open) setReviewRevision(null) }}
                    title={bi(locale, 'Review the interrupted sync', 'مراجعة المزامنة المتوقفة')}
                    description={bi(locale,
                      'Retrying from the last successful copy can duplicate messages or overwrite files and databases. Continue only after verifying the sync has stopped and reversing any partial changes, including imported mail. A retry cannot be undone.',
                      'قد تتكرر الرسائل أو تُستبدل الملفات وقواعد البيانات عند إعادة المزامنة من آخر نسخة ناجحة. تأكد من توقف المزامنة وتراجع عن أي تغييرات جزئية، بما فيها الرسائل المستوردة، قبل المتابعة. لا يمكن التراجع عن إعادة المزامنة.',
                    )}
                    targetLabel={syncReview?.targetUsername || (syncReview?.filename ?? '')}
                    confirmLabel={bi(locale, 'Retry sync', 'إعادة المزامنة')}
                    destructive
                    onConfirm={() => syncReview && (syncReview.origin === 'account'
                      ? setSignInFor({ revision: syncReview.revision, reviewed: true })
                      : handleSyncImport(syncReview, true))}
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
              label: bi(locale, 'xPanel Server Transfer', 'نقل من خادم xPanel'),
              content: (
                <div className="space-y-6">
                  <div className="grid grid-cols-1 lg:grid-cols-12 gap-6">
                    <Card className="lg:col-span-6">
                      <CardHeader title={bi(locale, 'Source API credentials', 'بيانات اعتماد الخادم المصدر')} />
                      <CardBody className="ds-form">
                        <Field label={bi(locale, 'Label', 'التسمية')}>
                          {({ id }) => <Input id={id} value={credLabel} onChange={(e) => setCredLabel(e.target.value)} placeholder="prod-eu-1" />}
                        </Field>
                        <Field label={bi(locale, 'Source root API token', 'رمز API للمصدر')}>
                          {({ id }) => <Input id={id} type="password" allowPasswordToggle technicalLtr value={credToken} onChange={(e) => setCredToken(e.target.value)} placeholder="xp_..." />}
                        </Field>
                        <div className="flex flex-wrap items-center gap-2">
                          <Button variant="secondary" loading={submitting} disabled={!credLabel.trim() || !credToken.trim()} onClick={() => void handleSaveCredential()}>
                            {bi(locale, 'Save credential', 'حفظ الاعتماد')}
                          </Button>
                          {credentials.items.map(c => (
                            <Button
                              key={c.id}
                              variant="ghost"
                              size="sm"
                              onClick={() => {
                                void apiDelete(`/api/transfers/credentials/${c.id}`, { expectedRevision: credentials.revision }).then(() => loadAll())
                              }}
                            >
                              {c.label} ×
                            </Button>
                          ))}
                        </div>
                      </CardBody>
                    </Card>

                    <Card className="lg:col-span-6">
                      <CardHeader title={bi(locale, 'Start discovery session', 'بدء جلسة اكتشاف')} />
                      <CardBody className="ds-form">
                        <Field label={bi(locale, 'Source URL (https)', 'رابط الخادم المصدر (https)')}>
                          {({ id }) => <Input id={id} technicalLtr value={sourceUrl} onChange={(e) => setSourceUrl(e.target.value)} placeholder="https://source.example.com:2087" />}
                        </Field>
                        <Field label={bi(locale, 'Stored credential', 'الاعتماد المحفوظ')}>
                          {({ id }) => (
                            <Select
                              id={id}
                              value={sourceCredId}
                              onValueChange={setSourceCredId}
                              options={credentials.items.map(c => ({ value: c.id, label: `${c.label} (${c.fingerprint})` }))}
                            />
                          )}
                        </Field>
                        <Field label={bi(locale, 'TLS SHA-256 fingerprint (optional)', 'بصمة TLS SHA-256 (اختياري)')}>
                          {({ id }) => <Input id={id} technicalLtr value={sourceTlsPin} onChange={(e) => setSourceTlsPin(e.target.value)} />}
                        </Field>
                        {workspace?.capabilities.live && (
                          <Switch
                            checked={liveMove}
                            onCheckedChange={setLiveMove}
                            label={bi(locale, 'Live transfer with a short cutover', 'نقل مباشر مع تحويل قصير')}
                            description={bi(
                              locale,
                              'The source must be a linked server. After the first copy each account is suspended there, synced again and cut over to this server.',
                              'يجب أن يكون المصدر خادماً مرتبطاً. بعد النسخة الأولى يُعلَّق كل حساب هناك ويُزامن مرة أخرى ثم يُحوَّل إلى هذا الخادم.',
                            )}
                          />
                        )}
                        <Button
                          variant="primary"
                          loading={submitting}
                          disabled={!workspace?.capabilities.discover || !sourceUrl.trim() || !sourceCredId}
                          aria-describedby={workspace?.capabilities.execute ? undefined : 'transfer-run-unavailable'}
                          onClick={() => void handleCreateSession()}
                        >
                          {bi(locale, 'Connect & discover', 'اتصال واكتشاف')}
                        </Button>
                        {workspace && !workspace.capabilities.execute && (
                          <p id="transfer-run-unavailable" className="text-sm text-muted">
                            {bi(
                              locale,
                              'Discovery and the conflict review run here. Running the copy is not available on this server.',
                              'يعمل الاكتشاف ومراجعة التعارضات هنا. تشغيل النسخ غير متاح على هذا الخادم.',
                            )}
                          </p>
                        )}
                      </CardBody>
                    </Card>
                  </div>

                  <DataTable
                    rows={workspace?.sessions ?? []}
                    columns={sessionColumns}
                    getRowId={r => r.session.id}
                    getRowLabel={r => r.summary.source || r.session.id}
                    emptyTitle={bi(locale, 'No transfer sessions', 'لا توجد جلسات نقل')}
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
                    title={bi(locale, 'Remove transfer session', 'حذف جلسة النقل')}
                    description={bi(locale, 'The session and its results are deleted. Copied accounts stay on this server.', 'تُحذف الجلسة ونتائجها. تبقى الحسابات المنسوخة على هذا الخادم.')}
                    targetLabel={removeSession?.summary.source || (removeSession?.session.id ?? '')}
                    confirmLabel={t('common.delete')}
                    destructive
                    onConfirm={async () => {
                      if (!removeSession) return
                      try {
                        await apiDelete(`/api/transfers/sessions/${removeSession.session.id}`, { expectedRevision: removeSession.revision })
                        pushToast({ title: bi(locale, 'Transfer session removed', 'تم حذف جلسة النقل'), tone: 'ok' })
                        await loadAll()
                      } catch (err) {
                        const info = extractErrorInfo(err, locale)
                        pushToast({ title: t('states.errorDefaultTitle'), description: info.message, tone: info.unknownOutcome ? 'warn' : 'bad' })
                      }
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
